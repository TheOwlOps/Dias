//! ReAct execution loop: think → act → observe.
//!
//! Ports:
//! - `agent/src/loop/react.py` — `ReActLoop` (tool-call loop, token budget,
//!   parallel tool execution, session transcript)
//! - `agent/src/loop/tool_selector.py` — keyword-based tool pruning so the
//!   model only sees a relevant subset of schemas each turn
//! - `agent/src/loop/smart_turns.py` — [`TurnController`] smart early exit
//!
//! Deliberately *not* ported (environment integrations, not loop logic):
//! streaming callbacks, `StateDB` transcript persistence, `prompt_builder`,
//! the compressor, checkpoint snapshots and the approval Telegram bridge.
//! Those belong to the app layer that wires the harness up.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::FutureExt;
use serde_json::Value;
use tokio::task::JoinSet;

use super::council;
use super::loop_guard;
use super::subagent;
use super::trajectory::{TokenLedger, Trajectory};
use super::watchdog::{CutReason, TurnWatchdog};
use super::types::{
    AgentError, LlmClient, LlmResponse, Message, ParsedToolCall, ReactStep, ToolCall,
    ToolExecutor, ToolSchema, TurnPhase, TurnResult,
};
use super::HarnessConfig;

// ---------------------------------------------------------------------------
// Turn progress phases (Thoughts timeline)
// ---------------------------------------------------------------------------

/// Tool names whose execution reads as `searching` in the UI rather than a
/// generic `tool_call` — they are all web-research tools.
const SEARCH_TOOLS: &[&str] = &["web_search", "web_fetch", "deep_research", "github_trending", "web_scrape", "web_map", "web_crawl"];

mod policy;
pub use policy::{AllowAllPolicy, ToolGroup, ToolSelector, select_or_all};
use policy::{call_signature, is_blank};

mod deck;
use deck::ToolDeck;
fn is_search_tool(name: &str) -> bool {
    SEARCH_TOOLS.contains(&name)
}

/// A one-line summary of a tool call's most informative argument
/// (the search query, the URL, the file path...), for the live
/// activity feed. `None` when there is nothing worth showing.
pub(crate) fn summarize_tool_args(args: &Value) -> Option<String> {
    const KEYS: &[&str] = &[
        "query", "url", "path", "command", "pattern", "name", "title", "prompt", "text",
        "to_bot_name", "task",
    ];
    let obj = args.as_object()?;
    let pick = |v: &Value| -> Option<String> {
        let raw = v.as_str()?.trim();
        if raw.is_empty() {
            return None;
        }
        let mut out: String = raw.chars().take(64).collect();
        if raw.chars().count() > 64 {
            out.push('\u{2026}');
        }
        Some(out.replace('\n', " "))
    };
    for key in KEYS {
        if let Some(v) = obj.get(*key) {
            if let Some(summary) = pick(v) {
                return Some(summary);
            }
        }
    }
    // Fall back to the first string value of any argument.
    obj.values().find_map(pick)
}

/// Best-effort progress report for the Thoughts timeline: a closed or
/// disconnected receiver just drops the phase — the turn itself is
/// unaffected.
fn emit_phase(
    progress: &Option<tokio::sync::mpsc::UnboundedSender<TurnPhase>>,
    phase: TurnPhase,
) {
    if let Some(tx) = progress {
        let _ = tx.send(phase);
    }
}

/// The watchdog tap's flush handle: the seal the turn sends when
/// it is done emitting, plus the forwarder task that drains the
/// tap on seal (see the tap setup in `run_turn`).
type TapFlush = (
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
);

/// Seal the tap and wait until the forwarder has delivered every
/// queued phase to the caller's sink. Post-seal the forwarder only
/// drains a finite queue through unbounded (never-blocking) sends,
/// so this await is bounded by the queue length, never by another
/// task's lifetime. A forwarder that already exited (sink gone /
/// tap closed) makes the await a no-op.
async fn flush_tap(tap: Option<TapFlush>) {
    if let Some((seal, handle)) = tap {
        let _ = seal.send(());
        let _ = handle.await;
    }
}

// ---------------------------------------------------------------------------
// Tool policy (guardrail + approval gate seam)
// ---------------------------------------------------------------------------

/// Pre-execution verdict for a tool call. Mirrors `ReActLoop._refusal`:
/// the Python version screens shell-bound tools through a guardrail and
/// everything outside `SAFE_TOOLS` through an approval gate. `Ok(())`
/// means "may proceed"; `Err(reason)` becomes an error observation.
#[async_trait]
pub trait ToolPolicy: Send + Sync {
    async fn check(&self, call: &ToolCall) -> Result<(), String>;

    /// Post-execution seam: runs on the observation of a call that
    /// actually executed, after the secret-shield redaction and
    /// before the observation is recorded anywhere (trace,
    /// trajectory, model message). A policy that released the call
    /// in `check` may annotate what the model is about to see —
    /// e.g. the approval gate flags an approved payment whose
    /// result carries no confirmation signal. Annotation only:
    /// implementations must not block, fail, or rewrite the tool's
    /// own result. Default: identity.
    async fn after_execution(&self, _call: &ToolCall, observation: String) -> String {
        observation
    }

    /// The bot this policy attributes its turns to, when the policy
    /// knows one (the approval gate does — it is built per bot
    /// turn). Keys per-bot budgets (the subagent fan-out cap) to
    /// the same identity the broker enforces. Default: unknown.
    fn bot_id(&self) -> Option<String> {
        None
    }
}

/// Default policy: allow everything (the app layer installs the real one).
pub struct TurnController {
    pub max_turns: usize,
    patience: u32,
    signatures: Vec<Vec<(String, String)>>,
    observations: Vec<String>,
    /// Per-step digest of that step's observations, parallel to
    /// `signatures`. Rule 1 (repeated calls) only fires when the
    /// observation digest also repeats: identical calls whose
    /// results changed (a click chain landing on a new page, say)
    /// are progress, not a loop.
    observation_hashes: Vec<u64>,
    error_tool: String,
    error_streak: u32,
}

impl TurnController {
    pub fn new(max_turns: usize) -> Self {
        Self {
            max_turns,
            patience: 2,
            signatures: Vec::new(),
            observations: Vec::new(),
            observation_hashes: Vec::new(),
            error_tool: String::new(),
            error_streak: 0,
        }
    }

    /// How many turns have been recorded so far.
    pub fn turns_used(&self) -> usize {
        self.signatures.len()
    }

    /// Forget all history; reuse the controller for a fresh prompt.
    pub fn reset(&mut self) {
        self.signatures.clear();
        self.observations.clear();
        self.observation_hashes.clear();
        self.error_tool.clear();
        self.error_streak = 0;
    }

    /// Store this turn's calls and observations for future comparisons.
    pub fn record_turn(&mut self, tool_calls: &[(String, Value)], observations: &[String]) {
        self.signatures.push(call_signature(tool_calls));
        let mut joined = String::new();
        for observation in observations {
            joined.push_str(observation);
            joined.push('\u{1}');
        }
        self.observation_hashes.push(loop_guard::digest(&joined));
        self.observations.extend(observations.iter().cloned());
    }

    /// Return `(continue?, reason)` with reason one of
    /// `"repeated_tool_calls"`, `"empty_observations"`, `"repeated_errors"`
    /// or `"ok"`.
    ///
    /// The caller records the turn first, so the current turn is already the
    /// last history entry. The turn bound itself is enforced by the loop's
    /// own `max_turns`, not here.
    pub fn should_continue(
        &mut self,
        tool_calls: &[(String, Value)],
        observations: &[String],
    ) -> (bool, &'static str) {
        let sig = call_signature(tool_calls);

        // 1) The model issued the exact same calls (names + arguments) as the
        //    previous turn AND got the exact same observations back: stuck
        //    in a loop, more turns will not help. Same calls with changed
        //    observations are progress (e.g. clicking the same "next" link
        //    ref on each new page of a chain), not a repeat.
        if !sig.is_empty()
            && self.signatures.len() >= 2
            && self.signatures[self.signatures.len() - 1]
                == self.signatures[self.signatures.len() - 2]
            && self.observation_hashes.len() >= 2
            && self.observation_hashes[self.observation_hashes.len() - 1]
                == self.observation_hashes[self.observation_hashes.len() - 2]
        {
            return (false, "repeated_tool_calls");
        }

        // 2) Two observations in a row carry no information: the tools are
        //    returning nothing, the model has nothing new to work with.
        if self.observations.len() >= 2 {
            let n = self.observations.len();
            if is_blank(&self.observations[n - 1]) && is_blank(&self.observations[n - 2]) {
                return (false, "empty_observations");
            }
        }

        // 3) The same single tool errored `patience + 1` turns in a row.
        //    Also catches several erroring observations for one tool inside
        //    the current turn.
        let single_tool = if sig.len() == 1 { Some(sig[0].0.as_str()) } else { None };
        if let Some(tool) = single_tool {
            if !observations.is_empty() && observations.iter().all(|o| o.contains("Error")) {
                if tool == self.error_tool {
                    self.error_streak += 1;
                } else {
                    self.error_tool = tool.to_string();
                    self.error_streak = 1;
                }
            } else {
                self.error_tool.clear();
                self.error_streak = 0;
            }
        } else {
            self.error_tool.clear();
            self.error_streak = 0;
        }
        if self.error_streak > self.patience {
            return (false, "repeated_errors");
        }

        (true, "ok")
    }
}

// ---------------------------------------------------------------------------
// ReActLoop
// ---------------------------------------------------------------------------

/// Parts of the loop shared across concurrently-executed tool calls
/// (cloned `Arc`s, so `tokio::spawn` gets `'static` futures).
#[derive(Clone)]
struct Shared {
    llm: Arc<dyn LlmClient>,
    tools: Arc<dyn ToolExecutor>,
    config: HarnessConfig,
    selector: Option<ToolSelector>,
    policy: Option<Arc<dyn ToolPolicy>>,
    tool_schemas: Vec<ToolSchema>,
    /// Subagent nesting depth of this turn: 0 = normal turn, 1 = subagent,
    /// 2 = sub-subagent. Caps how deep `spawn_subagent` may recurse.
    subagent_depth: u8,
    /// Park oracle for the turn watchdog (BITE 1): `true` while this
    /// turn is parked on a broker approval — parked time is frozen
    /// out of the watchdog's clocks, never counted as a stall.
    /// Installed by the wiring layer via
    /// [`ReActLoop::with_park_check`]; `None` = the turn can never
    /// park (bare harness use, tests without a broker policy).
    park_check: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// Deferred tool presentation (ToolDeck): built from this loop's
    /// scoped schemas at construction; the deck itself decides (by
    /// list size) whether deferred presentation is active. Subagent
    /// children build their own deck over their inherited (filtered)
    /// list, so search scope always matches call scope.
    deck: Arc<ToolDeck>,
    /// Anti-loop guard state for this turn (DESIGN §9.2): dispatch
    /// runs in parallel tasks that cannot reach the `ReActLoop`, so
    /// the guard lives here, behind a `Mutex`, and every dispatch
    /// does its check-and-record atomically under the lock. One
    /// guard per turn (per `Shared`); subagent children get their
    /// own instance under the subagent surface. The lock is never
    /// held across an await — every guard call is a short sync
    /// section.
    loop_guard: Arc<Mutex<loop_guard::LoopGuard>>,
}

/// Lock the turn's loop guard, recovering a poisoned lock the way
/// the other stores do (a panicked holder must not wedge every
/// later dispatch in the turn).
fn lock_guard(shared: &Shared) -> std::sync::MutexGuard<'_, loop_guard::LoopGuard> {
    shared
        .loop_guard
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

/// The bot identity shadow events are attributed to: the policy's
/// own id when the turn has one, else the main-turn key (DESIGN
/// §Lớp 3 — stats and logs are keyed per bot, never shared).
fn guard_bot_id(shared: &Shared) -> String {
    shared
        .policy
        .as_ref()
        .and_then(|p| p.bot_id())
        .unwrap_or_else(|| "__main__".to_string())
}

/// Write the guard's shadow events (best-effort; see
/// [`loop_guard::emit_shadow_events`]).
fn emit_guard_events(events: Vec<loop_guard::ShadowEvent>) {
    if !events.is_empty() {
        loop_guard::emit_shadow_events(&events);
    }
}

/// Label a call the dispatch layer itself is refusing
/// (DESIGN §9.1, source 1: malformed args, unknown tool, policy
/// refusal — all Deterministic, labelled at the source).
fn guard_mark_dispatch_error(shared: &Shared, call_id: &str) {
    if shared.config.loop_guard_mode.is_on() {
        lock_guard(shared)
            .mark_dispatch_error(call_id, loop_guard::ErrorClass::Deterministic);
    }
}

/// The nudge sent (once per turn) when the model's "final answer" is
/// just the last tool result repeated back.
const TOOL_ECHO_NUDGE: &str = "[System] That reply only repeats a tool result verbatim. Tool results are raw data for you, not an answer to show the user. Either try another approach (different search keywords, or open the source page directly with a fetch/extract tool) or write a real reply for the user from what you found, in the user's language. If the tools genuinely cannot get the data, say so honestly instead of pasting raw output.";

/// File extensions that mark a deliverable when a prompt names one
/// ("write the findings to `report.md`"). Deliberately the document /
/// data shapes a user asks a bot to produce — not source files the
/// bot edits as a means to an end.
const DELIVERABLE_EXTENSIONS: &[&str] = &[
    ".md", ".markdown", ".txt", ".json", ".csv", ".html", ".htm", ".yaml", ".yml", ".toml",
];

/// Creation cues (English + Vietnamese) that turn a named file into
/// a deliverable the turn must actually produce.
const DELIVERABLE_CUES: &[&str] = &[
    "write", "create", "save", "generate", "produce", "draft", "tạo", "ghi", "lưu", "viết",
    "soạn", "xuất",
];

/// The deliverable file a prompt explicitly asks the turn to
/// produce: a file name with a document extension, named alongside a
/// creation cue. `None` for questions merely MENTIONING a file, for
/// URLs, and for prompts naming no file. Live evidence (capability
/// exam Part B, B1): a research turn spent its whole step budget on
/// search retries and ended with the named report file never
/// written — the loop's deliverable guard exists so that cannot
/// happen silently again.
fn deliverable_file_named_in(prompt: &str) -> Option<String> {
    let lower = prompt.to_lowercase();
    if !DELIVERABLE_CUES.iter().any(|cue| lower.contains(cue)) {
        return None;
    }
    for raw in prompt.split(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | ')' | '[' | ']' | ',' | '<' | '>')
    }) {
        let token = raw.trim_end_matches(['.', ';', ':', '!', '?']);
        if token.contains("://") {
            continue;
        }
        let token_lower = token.to_lowercase();
        for ext in DELIVERABLE_EXTENSIONS {
            if token_lower.ends_with(ext) && token.len() > ext.len() + 1 {
                return Some(token.to_string());
            }
        }
    }
    None
}

/// Last path segment of `p` (both separators).
fn path_base_name(p: &str) -> &str {
    p.rsplit(['/', '\\']).next().unwrap_or(p)
}

/// Whether a `file_write` call targets the named deliverable
/// (exact path as named, or the same file name at another path).
fn write_targets_file(args: &Value, file: &str) -> bool {
    let Some(path) = args.get("path").and_then(Value::as_str) else {
        return false;
    };
    path == file || path_base_name(path) == path_base_name(file)
}

/// The nudge sent (once per turn) when most of the step budget is
/// spent and the named deliverable file still has not been written:
/// draft it NOW from whatever the turn has, then keep improving it.
fn deliverable_draft_nudge(file: &str) -> String {
    format!(
        "[System] This task names a deliverable file (`{file}`) that you have not written \
         yet, and most of this turn's step budget is already spent. Write a first draft to \
         `{file}` NOW with what you have gathered so far — you can update it after further \
         work. Do not let the turn end with the deliverable existing only in chat."
    )
}

/// The bounce sent (once per turn) when the model tries to finish
/// while the named deliverable file was never written this turn.
fn deliverable_final_nudge(file: &str) -> String {
    format!(
        "[System] You are about to finish, but the deliverable file (`{file}`) named in \
         the request has not been written in this turn. Write it now with file_write, from \
         what you have gathered, then give your final answer. Any fact in it that you \
         could not verify must be marked as unverified — never attach a citation you did \
         not actually read."
    )
}

/// Placeholder markers: phrases that mark file content as a stub
/// the author meant to replace, in either of the turn's working
/// languages. Kept to multi-word phrases so real content mentioning
/// e.g. a progress report is not misread as a stub.
const PLACEHOLDER_MARKERS: &[&str] = &[
    "drafting in progress",
    "in progress...",
    "work in progress",
    "placeholder",
    "coming soon",
    "to be completed",
    "under construction",
    "đang soạn",
    "đang viết",
    "bản nháp",
    "sẽ bổ sung",
    "chưa hoàn thành",
];

/// Whether file content is only a DRAFT / placeholder rather than
/// the final deliverable: an explicit stub marker, a short stub
/// ending in an ellipsis, or a heading-only skeleton. Mere shortness
/// is NOT a stub (a one-line file can be the real deliverable).
/// Live evidence (Part B re-run, finding N1): the model wrote an
/// 82-byte "Drafting in progress..." stub, the old guard latched
/// "written", and the real report ended up existing only in chat.
fn content_looks_like_placeholder(content: &str) -> bool {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_lowercase();
    if PLACEHOLDER_MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }
    if trimmed.chars().count() <= 300 {
        if trimmed.ends_with("...") || trimmed.ends_with('…') {
            return true;
        }
        // Heading-only skeleton: nothing but title lines.
        let body_lines: Vec<&str> =
            trimmed.lines().filter(|l| !l.trim().is_empty()).collect();
        if !body_lines.is_empty()
            && body_lines.iter().all(|l| l.trim_start().starts_with('#'))
        {
            return true;
        }
    }
    false
}

/// Whether the turn's writes to the deliverable amount to the
/// FINAL content: at least one write happened and the latest one's
/// content is not a draft/placeholder.
fn deliverable_is_final(last_write: &Option<(String, String)>) -> bool {
    matches!(last_write, Some((_, content)) if !content_looks_like_placeholder(content))
}

/// The bounce sent (once per turn) when the model tries to finish
/// while the deliverable file holds only a draft/placeholder: the
/// guard guarantees the report IN the file, not just a file.
fn deliverable_finalize_nudge(file: &str) -> String {
    format!(
        "[System] The deliverable file (`{file}`) currently holds only a draft / \
         placeholder, not the final content. Write the FINAL version to `{file}` now — \
         the complete report from what you have gathered — then give your final answer. \
         Do not leave the real content existing only in chat."
    )
}

/// Whether a tool call polls a background subagent job.
fn is_subagent_poll(name: &str) -> bool {
    matches!(name, "subagent_status" | "subagent_result")
}

/// The `status` field of a JSON-shaped observation, when present.
fn observation_job_status(observation: &str) -> Option<String> {
    serde_json::from_str::<Value>(observation)
        .ok()?
        .get("status")?
        .as_str()
        .map(str::to_string)
}

/// The compact replacement observation for a parent polling the
/// SAME still-running job back-to-back (Part B re-run, finding N2):
/// the full status payload was already shown by the first poll and
/// has not changed, so re-feeding it only buys another full
/// reasoning step over identical state. This keeps the fact (still
/// running) and the instruction (stop polling), nothing else.
fn still_running_compact_observation(id: &str) -> String {
    let id_json = serde_json::to_string(id).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        "{{\"subagent_id\": {id_json}, \"status\": \"running\", \"note\": \"still running — \
         unchanged since your last check; no new information. Stop polling: do other work \
         or end the turn, then fetch the outcome with subagent_result once the job is \
         done — it stays in the job store.\"}}"
    )
}

/// Whether a `youtube_transcript` observation actually returned
/// caption cues — the only grounding segment timestamps can have.
fn observation_has_cues(observation: &str) -> bool {
    serde_json::from_str::<Value>(observation)
        .ok()
        .and_then(|v| v.get("cues").and_then(Value::as_array).cloned())
        .is_some_and(|cues| !cues.is_empty())
}

/// Count timestamp tokens (`M:SS` or `H:MM:SS`, minutes/seconds
/// under 60) in an answer. Segment lists carry several; ordinary
/// prose mentioning one clock time or one duration carries one —
/// the gate below therefore requires at least two.
fn count_timestamp_tokens(text: &str) -> usize {
    let ch: Vec<char> = text.chars().collect();
    let digits = |from: usize, max: usize| -> usize {
        let mut n = 0;
        while from + n < ch.len() && n < max && ch[from + n].is_ascii_digit() {
            n += 1;
        }
        n
    };
    let value = |from: usize, len: usize| -> u32 {
        ch[from..from + len]
            .iter()
            .collect::<String>()
            .parse()
            .unwrap_or(u32::MAX)
    };
    let mut count = 0;
    let mut i = 0;
    while i < ch.len() {
        let starts_number = ch[i].is_ascii_digit()
            && (i == 0 || (!ch[i - 1].is_ascii_digit() && ch[i - 1] != ':'));
        if !starts_number {
            i += 1;
            continue;
        }
        let n1 = digits(i, 3);
        let mut end = None;
        if n1 >= 1 && i + n1 < ch.len() && ch[i + n1] == ':' {
            let j = i + n1 + 1;
            if digits(j, 2) == 2 && value(j, 2) < 60 {
                let mut e = j + 2;
                // Optional :SS group.
                if e < ch.len() && ch[e] == ':' {
                    let k = e + 1;
                    if digits(k, 2) == 2 && value(k, 2) < 60 {
                        e = k + 2;
                    }
                }
                // Trailing boundary: not a digit or a colon.
                if e >= ch.len() || (!ch[e].is_ascii_digit() && ch[e] != ':') {
                    end = Some(e);
                }
            }
        }
        match end {
            Some(e) => {
                count += 1;
                i = e;
            }
            None => {
                i += n1.max(1);
            }
        }
    }
    count
}

/// Whether an answer carries a segment-style timestamp list (two
/// or more timestamp tokens) rather than a passing time mention.
fn answer_has_segment_timestamps(text: &str) -> bool {
    count_timestamp_tokens(text) >= 2
}

/// The bounce sent (once per turn) when the model finishes an
/// answer carrying segment timestamps although EVERY
/// `youtube_transcript` call this turn failed or returned no cues
/// (Part B re-run, finding N3): the timestamps can only come from
/// parametric memory, which the tool description and the video
/// skill already forbid — and two of nine re-run turns did it
/// anyway, one publishing a grid that contradicted the transcript.
/// The next answer after the bounce stands whatever it says.
const TRANSCRIPT_GROUNDING_NUDGE: &str = "[System] Every youtube_transcript call in this turn failed or returned no caption cues, so no timestamp in your answer is grounded in this video's captions — timestamps from memory are fabrication, however famous the video is. Remove the segment timestamps from your answer, or state plainly that the transcript could not be obtained and that no verified timestamps exist, then give your final answer.";

/// The synthesis-path form of the same rule (no bounce is possible
/// once tool turns run out, so the instruction rides along with
/// the forced-synthesis call).
const TRANSCRIPT_SYNTHESIS_NOTE: &str = "[System] Note for the final answer: every youtube_transcript call in this turn failed or returned no caption cues. The answer must NOT contain segment timestamps — none are grounded — and must state plainly that the transcript could not be obtained.";

// ---------------------------------------------------------------------------
// Research integrity (finding F2): cited means opened
// ---------------------------------------------------------------------------

/// Tools whose call marks the turn as web-research-active for the
/// research-integrity gate: a search, or a page read of any kind.
const SOURCE_SEARCH_TOOLS: &[&str] = &["web_search", "deep_research"];

/// Tools that actually OPEN a page (or a batch of pages) and return
/// its content. A `web_search` hit is deliberately NOT in this set:
/// seeing a URL in search results is not reading the page — the
/// exact gap behind Part B finding F2, where the B1 report cited
/// the canonical caching page (surfaced by search / a deep-research
/// bibliography) while the turn's fetched-URL list stayed empty and
/// the caching section described a mechanism the page never states.
const SOURCE_READ_TOOLS: &[&str] = &[
    "web_fetch",
    "web_scrape",
    "web_map",
    "web_crawl",
    "web_crawl_result",
    "http_get",
    "http_post",
    "browser_open",
    "browser_snapshot",
    "deep_research",
];

fn is_source_search_tool(name: &str) -> bool {
    SOURCE_SEARCH_TOOLS.contains(&name)
}

pub(crate) fn is_source_read_tool(name: &str) -> bool {
    SOURCE_READ_TOOLS.contains(&name)
}

/// Canonical form for comparing a cited URL against an opened one:
/// lowercased, fragment dropped, trailing slashes dropped. Two
/// URLs that differ only in those cosmetics are the same source;
/// different paths or queries stay different sources.
fn normalize_source_url(raw: &str) -> String {
    let mut u = raw.trim().to_string();
    if let Some(i) = u.find('#') {
        u.truncate(i);
    }
    while u.len() > "https://".len() && u.ends_with('/') {
        u.pop();
    }
    u.to_lowercase()
}

/// Every `http(s)://` URL appearing in `text`, in first-seen order
/// (raw, unnormalized). Stops each URL at whitespace or a delimiter
/// that cannot be part of a bare URL in prose/markdown, and trims
/// trailing sentence punctuation.
fn extract_urls_from_text(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &text[i..];
        let scheme_len = if rest.starts_with("https://") {
            8
        } else if rest.starts_with("http://") {
            7
        } else {
            i += rest.chars().next().map(char::len_utf8).unwrap_or(1);
            continue;
        };
        let mut end = i + scheme_len;
        while end < bytes.len() {
            let c = text[end..].chars().next().unwrap();
            if c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ')' | ']' | '}' | '|' | '`') {
                break;
            }
            end += c.len_utf8();
        }
        let raw = text[i..end].trim_end_matches(['.', ',', ';', ':', '!', '?']);
        if raw.len() > scheme_len && !out.iter().any(|u| u == raw) {
            out.push(raw.to_string());
        }
        i = end.max(i + scheme_len);
    }
    out
}

/// Collect the URLs a successful read-tool observation proves were
/// opened: `url` / `final_url` values anywhere in a JSON-shaped
/// observation (a scrape batch's per-page results, a crawl
/// manifest's pages, a browser snapshot's current URL all nest
/// them differently — the recursion keeps this shape-agnostic).
fn collect_opened_urls_from_value(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, v) in map {
                if key == "url" || key == "final_url" {
                    if let Some(u) = v.as_str() {
                        let u = u.trim();
                        if u.starts_with("http://") || u.starts_with("https://") {
                            out.push(u.to_string());
                        }
                    }
                }
                collect_opened_urls_from_value(v, out);
            }
        }
        Value::Array(items) => {
            for v in items {
                collect_opened_urls_from_value(v, out);
            }
        }
        _ => {}
    }
}

/// A claim verdict the research-QA layer flags as not-safe-to-state
/// plainly: independent groups disagree (CONTESTED) or only one
/// independent group stands behind it (SINGLE_SOURCE). Mirrors the
/// labels `tools::research_qa` renders into the verdict pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlaggedVerdict {
    Contested,
    SingleSource,
}

impl FlaggedVerdict {
    fn label(self) -> &'static str {
        match self {
            FlaggedVerdict::Contested => "CONTESTED",
            FlaggedVerdict::SingleSource => "SINGLE_SOURCE",
        }
    }
}

/// One flagged claim harvested from a `deep_research` verdict pack
/// at the moment the tool result is recorded (see
/// `SourceLedger::record_qa_claims`): the claim text, its salient
/// figures (normalized, bare years excluded — the same salience
/// rule as `tools::research_qa`), and the pack sources behind it.
#[derive(Debug, Clone, PartialEq)]
struct FlaggedClaim {
    verdict: FlaggedVerdict,
    text: String,
    numbers: Vec<String>,
    /// Pack source markers ("[n]") the claim cites.
    markers: Vec<usize>,
    /// URLs of those pack sources, when the pack lists them.
    urls: Vec<String>,
}

/// Figure/date tokens in `text`, normalized for comparison:
/// digit-led runs (digits plus `,.`/`-`/`/` separators), lowercased,
/// thousands separators dropped — "1,200" and "1200" are one figure.
fn extract_number_tokens(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() || (!cur.is_empty() && matches!(c, ',' | '.' | '-' | '/')) {
            cur.push(c);
        } else {
            if !cur.is_empty() {
                push_number_token(&mut out, &cur);
                cur.clear();
            }
        }
    }
    if !cur.is_empty() {
        push_number_token(&mut out, &cur);
    }
    out
}

fn push_number_token(out: &mut Vec<String>, raw: &str) {
    let norm = raw
        .trim_matches(|c: char| !c.is_ascii_digit())
        .to_lowercase()
        .replace(',', "");
    if !norm.is_empty() && norm.chars().any(|c| c.is_ascii_digit()) && !out.contains(&norm) {
        out.push(norm);
    }
}

fn is_year_like_number(n: &str) -> bool {
    n.len() == 4
        && n.chars().all(|c| c.is_ascii_digit())
        && (1900..=2099).contains(&n.parse::<i32>().unwrap_or(0))
}

/// Salient figures of a claim: its number tokens minus bare years
/// (a year anchors a topic; agreeing on it is not the fact itself).
fn salient_numbers(text: &str) -> Vec<String> {
    extract_number_tokens(text)
        .into_iter()
        .filter(|n| !is_year_like_number(n))
        .collect()
}

/// Content words of a text for the conservative claim-overlap
/// match: lowercase alphanumeric words of 4+ characters, deduped.
fn content_words(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in text
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 4)
    {
        if !out.iter().any(|x| x == w) {
            out.push(w.to_string());
        }
    }
    out
}

/// The per-turn source ledger: which external sources this turn
/// actually OPENED (fetched / scraped / browsed / read), as opposed
/// to merely saw named in search results. Fed from the same outcome
/// recording point as the transcript tracking above — every tool
/// result passes through it — and read by the research-integrity
/// gate at finalize time. The post-turn counterpart is the turn
/// digest's `urls_fetched` (trajectory.rs), which is computed from
/// the recorded steps and carries the same meaning.
#[derive(Default)]
struct SourceLedger {
    /// Normalized URLs proved opened this turn, first-open order.
    opened: Vec<String>,
    /// Any web tool ran at all (search or read).
    web_active: bool,
    /// Any tool ran at all (distinguishes a local-only turn — file /
    /// shell / code work — from a no-tool turn).
    any_tool: bool,
    /// Claims a `deep_research` verdict pack flagged CONTESTED or
    /// SINGLE_SOURCE this turn, harvested from the pack text at
    /// record time. Read by the research-QA gate at finalize time.
    flagged_claims: Vec<FlaggedClaim>,
}

impl SourceLedger {
    fn record(&mut self, call: &ToolCall, observation: &str, is_error: bool) {
        self.any_tool = true;
        if is_source_search_tool(&call.name) {
            self.web_active = true;
        }
        if is_source_read_tool(&call.name) {
            self.web_active = true;
        }
        if is_error || !is_source_read_tool(&call.name) {
            return;
        }
        let mut candidates: Vec<String> = Vec::new();
        if let Some(u) = call.arguments.get("url").and_then(Value::as_str) {
            candidates.push(u.to_string());
        }
        if let Some(urls) = call.arguments.get("urls").and_then(Value::as_array) {
            for u in urls.iter().filter_map(Value::as_str) {
                candidates.push(u.to_string());
            }
        }
        if call.name == "deep_research" {
            // The evidence pack's report text names exactly the
            // sources the tool fetched and digested internally —
            // those count as opened; a URL the pack never read
            // cannot appear here.
            candidates.extend(extract_urls_from_text(observation));
            // Research-QA: harvest the pack's flagged claims into
            // structured form NOW, while the tool result is being
            // recorded — the finalize gate then judges the answer
            // against structures, not re-parsed prose.
            self.record_qa_claims(observation);
        } else if let Ok(v) = serde_json::from_str::<Value>(observation) {
            collect_opened_urls_from_value(&v, &mut candidates);
        }
        for raw in candidates {
            let norm = normalize_source_url(&raw);
            if (norm.starts_with("http://") || norm.starts_with("https://"))
                && !self.opened.contains(&norm)
            {
                self.opened.push(norm);
            }
        }
    }

    /// Parse the "KIỂM CHỨNG (QA)" section of a `deep_research`
    /// evidence pack (rendered by `tools::research_qa`) into
    /// structured flagged claims. Line shape, fixed by the
    /// renderer: `- [VERDICT] <claim text> — [<n>] (nhóm độc lập
    /// #<g>, lớp nguồn <c>, <k> nhóm độc lập trong chủ đề)`. Only
    /// CONTESTED and SINGLE_SOURCE lines are harvested — the two
    /// verdicts an answer must not state plainly. Pack source lines
    /// (`[<n>] <title> — <url>`, before the QA section) resolve each
    /// claim's marker to its URL.
    fn record_qa_claims(&mut self, pack: &str) {
        let mut source_urls: Vec<(usize, String)> = Vec::new();
        let mut in_qa = false;
        for line in pack.lines() {
            let line = line.trim();
            if line.starts_with("KIỂM CHỨNG (QA)") {
                in_qa = true;
                continue;
            }
            if !in_qa {
                // Pack source line: "[<n>] <title> — <url>".
                if let Some(rest) = line.strip_prefix('[') {
                    if let Some((num, tail)) = rest.split_once(']') {
                        if let Ok(n) = num.trim().parse::<usize>() {
                            if let Some(u) = extract_urls_from_text(tail).into_iter().next() {
                                source_urls.push((n, u));
                            }
                        }
                    }
                }
                continue;
            }
            let verdict = if line.starts_with("- [CONTESTED] ") {
                FlaggedVerdict::Contested
            } else if line.starts_with("- [SINGLE_SOURCE] ") {
                FlaggedVerdict::SingleSource
            } else {
                continue;
            };
            // Strip "- [LABEL] ", then split claim text from the
            // trailing " — [<n>] (...)" evidence tail.
            let body = line.splitn(2, "] ").nth(1).unwrap_or("");
            let (text, tail) = match body.split_once(" — [") {
                Some((t, tail)) => (t.trim().to_string(), tail),
                None => (body.trim().to_string(), ""),
            };
            if text.is_empty() {
                continue;
            }
            let mut markers: Vec<usize> = Vec::new();
            if let Some(n) = tail
                .split(']')
                .next()
                .and_then(|s| s.trim().parse::<usize>().ok())
            {
                markers.push(n);
            }
            let urls: Vec<String> = markers
                .iter()
                .filter_map(|n| {
                    source_urls
                        .iter()
                        .find(|(sn, _)| sn == n)
                        .map(|(_, u)| u.clone())
                })
                .collect();
            let claim = FlaggedClaim {
                verdict,
                numbers: salient_numbers(&text),
                text,
                markers,
                urls,
            };
            if !self.flagged_claims.contains(&claim) {
                self.flagged_claims.push(claim);
            }
        }
    }

    fn has_opened(&self, normalized: &str) -> bool {
        self.opened.contains(&normalized.to_string())
    }

    fn opened_is_empty(&self) -> bool {
        self.opened.is_empty()
    }

    /// A turn that used tools but never touched the web (file /
    /// shell / code work): its prose may legitimately quote URLs
    /// from the local material it read, and the gate must not
    /// bounce it — the no-bounce list in the F2 spec.
    fn local_only(&self) -> bool {
        self.any_tool && !self.web_active
    }
}

/// Why the goal-evidence gate (P4) is bouncing an answer: steps
/// this turn claimed complete whose completion is not backed by an
/// evidence pointer produced by this turn's own work.
#[derive(Debug, Default, PartialEq)]
struct GoalEvidenceViolation {
    /// 1-based step numbers marked done this turn with NO evidence
    /// pointer on the step at all.
    missing: Vec<usize>,
    /// (step, pointer) pairs where a pointer was attached but
    /// nothing this turn produced matches it — the pointer names
    /// work this turn never did.
    unproduced: Vec<(usize, String)>,
}

/// The per-turn goal-evidence tracker (P4): watches `goal_progress`
/// calls and the pointers this turn's OTHER tools produced, so the
/// finalize gate can judge completion claims the way the research
/// gate judges citations. Goal-tool calls themselves never count
/// as production — otherwise the claim would be its own evidence.
///
/// Production is matched pragmatically: a pointer counts as
/// produced when it appears verbatim in a non-goal tool call's
/// arguments (a written file's path, a fetched URL), equals a tool
/// call's id, appears inside a longer produced string (a directory
/// the file lives under, an opened page's URL with a fragment), or
/// appears in a non-goal tool's result text (a created file's path
/// echoed back by the tool).
#[derive(Default)]
struct GoalEvidenceTracker {
    /// Step numbers any successful goal_progress call this turn
    /// listed in `done_steps` (first-claim order, deduped).
    claimed_done: Vec<usize>,
    /// A successful goal_progress call this turn closed the goal
    /// with status "done" — a whole-goal completion claim, so every
    /// done step is judged for missing evidence.
    closed_goal: bool,
    /// The goal snapshot from the most recent successful
    /// goal_progress result this turn.
    last_goal: Option<Value>,
    /// Strings harvested from non-goal tool calls: call ids and
    /// every string in their arguments.
    produced_args: Vec<String>,
    /// Non-goal tool results (truncated), for verbatim containment.
    observations: Vec<String>,
}

const GOAL_EVIDENCE_MAX_PRODUCED: usize = 512;
const GOAL_EVIDENCE_MAX_OBSERVATIONS: usize = 64;
const GOAL_EVIDENCE_OBSERVATION_CHARS: usize = 4096;

fn collect_arg_strings(value: &Value, out: &mut Vec<String>) {
    if out.len() >= GOAL_EVIDENCE_MAX_PRODUCED {
        return;
    }
    match value {
        Value::String(s) => out.push(s.clone()),
        Value::Array(items) => {
            for item in items {
                collect_arg_strings(item, out);
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                collect_arg_strings(item, out);
            }
        }
        _ => {}
    }
}

impl GoalEvidenceTracker {
    fn record(&mut self, call: &ToolCall, observation: &str, is_error: bool) {
        if call.name.starts_with("goal_") {
            // Bookkeeping, never production. Only goal_progress
            // carries claims; goal_get snapshots are reads of state
            // other turns produced, so they judge nothing here.
            if call.name == "goal_progress" && !is_error {
                if let Some(done) = call
                    .arguments
                    .get("done_steps")
                    .and_then(Value::as_array)
                {
                    for v in done {
                        if let Some(n) = v.as_u64().map(|n| n as usize) {
                            if !self.claimed_done.contains(&n) {
                                self.claimed_done.push(n);
                            }
                        }
                    }
                }
                if call.arguments.get("status").and_then(Value::as_str) == Some("done") {
                    self.closed_goal = true;
                }
                if let Ok(v) = serde_json::from_str::<Value>(observation) {
                    if let Some(goal) = v.get("goal") {
                        self.last_goal = Some(goal.clone());
                    }
                }
            }
            return;
        }
        if self.produced_args.len() < GOAL_EVIDENCE_MAX_PRODUCED {
            self.produced_args.push(call.id.clone());
            collect_arg_strings(&call.arguments, &mut self.produced_args);
        }
        if !is_error {
            if self.observations.len() >= GOAL_EVIDENCE_MAX_OBSERVATIONS {
                self.observations.remove(0);
            }
            self.observations.push(
                observation
                    .chars()
                    .take(GOAL_EVIDENCE_OBSERVATION_CHARS)
                    .collect(),
            );
        }
    }

    fn produced(&self, pointer: &str) -> bool {
        let pointer = pointer.trim();
        if pointer.is_empty() {
            return false;
        }
        self.produced_args
            .iter()
            .any(|s| s == pointer || s.contains(pointer))
            || self.observations.iter().any(|o| o.contains(pointer))
    }

    /// Judge the turn's completion claims against its final goal
    /// snapshot. `None` = every step claimed this turn is backed
    /// (or nothing was claimed). Steps completed in EARLIER turns
    /// are not judged for production — their pointers predate the
    /// tracker — only for presence, and only when this turn closed
    /// the whole goal.
    fn violation(&self) -> Option<GoalEvidenceViolation> {
        let goal = self.last_goal.as_ref()?;
        let steps = goal.get("steps").and_then(Value::as_array)?;
        let mut violation = GoalEvidenceViolation::default();
        for step in steps {
            let Some(n) = step.get("n").and_then(Value::as_u64).map(|n| n as usize)
            else {
                continue;
            };
            if step.get("done").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let claimed = self.claimed_done.contains(&n);
            let evidence = step
                .get("evidence")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|e| !e.is_empty());
            match evidence {
                None => {
                    if claimed || self.closed_goal {
                        violation.missing.push(n);
                    }
                }
                Some(pointer) => {
                    if claimed && !self.produced(pointer) {
                        violation.unproduced.push((n, pointer.to_string()));
                    }
                }
            }
        }
        if violation.missing.is_empty() && violation.unproduced.is_empty() {
            None
        } else {
            Some(violation)
        }
    }
}

/// The one-bounce nudge for the goal-evidence gate (P4): name the
/// unbacked steps and the two honest ways out — attach real
/// pointers from this turn's work, or stop claiming completion.
fn goal_evidence_nudge(violation: &GoalEvidenceViolation) -> String {
    let mut out = String::from(
        "Goal-evidence check: before this answer stands, back the goal steps you \
         marked done in this turn with evidence — a step may only be reported \
         complete when the work that proves it actually happened in this run.\n",
    );
    if !violation.missing.is_empty() {
        out.push_str(&format!(
            "Steps {:?} are marked done with no evidence pointer at all.\n",
            violation.missing
        ));
    }
    for (n, pointer) in &violation.unproduced {
        out.push_str(&format!(
            "Step {n}'s evidence \"{pointer}\" matches nothing this turn produced \
             (no tool call used it and no tool result contains it).\n"
        ));
    }
    out.push_str(
        "Fix it now: call goal_progress again with `evidence` for those steps — \
         each pointer must be a file path you wrote, a URL you opened, or a tool \
         result from THIS turn. If a step is not actually complete, say so plainly \
         in your answer (and leave a goal_progress note recording that) instead of \
         claiming it done.",
    );
    out
}

/// Remove fenced code blocks and inline code spans: URLs inside
/// code are data (endpoints, examples), not citations.
fn strip_code_spans(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_fence = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence {
            out.push_str(line);
            out.push('\n');
        }
    }
    // Inline `code` spans.
    let mut cleaned = String::with_capacity(out.len());
    let mut in_span = false;
    for c in out.chars() {
        if c == '`' {
            in_span = !in_span;
            continue;
        }
        if !in_span {
            cleaned.push(c);
        }
    }
    cleaned
}

/// Normalized URLs cited in an answer's prose (code excluded).
fn cited_urls_in_answer(answer: &str) -> Vec<String> {
    let prose = strip_code_spans(answer);
    let mut out: Vec<String> = Vec::new();
    for raw in extract_urls_from_text(&prose) {
        let norm = normalize_source_url(&raw);
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

/// Count bracket citation markers (`[1]`, `[23]`) in prose.
fn count_bracket_citations(text: &str) -> usize {
    let ch: Vec<char> = text.chars().collect();
    let mut count = 0;
    let mut i = 0;
    while i < ch.len() {
        if ch[i] == '[' {
            let mut j = i + 1;
            while j < ch.len() && ch[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 && j < ch.len() && ch[j] == ']' {
                count += 1;
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    count
}

/// Whether the prose carries a sources / references section header
/// (a heading line, or a short label line ending in a colon).
fn answer_has_sources_section(text: &str) -> bool {
    const KEYS: &[&str] = &[
        "sources",
        "references",
        "bibliography",
        "nguồn tham khảo",
        "tài liệu tham khảo",
        "nguồn:",
    ];
    text.lines().any(|line| {
        let l = line.trim().to_lowercase();
        let heading = l.starts_with('#');
        let label = l.ends_with(':') && l.chars().count() <= 60;
        (heading || label) && KEYS.iter().any(|k| l.contains(k))
    })
}

/// Phrases that label a claim as not verified — an answer carrying
/// one has already taken the honest path the gate exists to force,
/// for claims it does not attach a citation to.
const UNVERIFIED_MARKERS: &[&str] = &[
    "unverified",
    "not verified",
    "could not verify",
    "couldn't verify",
    "never opened",
    "not opened",
    "did not open",
    "chưa kiểm chứng",
    "chưa được kiểm chứng",
    "chưa xác minh",
    "chưa được xác minh",
    "không thể kiểm chứng",
    "chưa mở nguồn",
];

pub(crate) fn answer_labels_unverified(text: &str) -> bool {
    let lower = text.to_lowercase();
    UNVERIFIED_MARKERS.iter().any(|m| lower.contains(m))
}

/// Narrow phrases that attribute a factual claim to a specific
/// external source (a spec / changelog / official page) without
/// linking it. Kept deliberately specific — generic prose must
/// never trip this.
const SOURCE_ATTRIBUTION_PHRASES: &[&str] = &[
    "according to the official",
    "the official documentation",
    "official docs state",
    "the documentation states",
    "the documentation says",
    "the changelog states",
    "the changelog shows",
    "the specification defines",
    "the spec defines",
    "per the official documentation",
    "as documented in the",
    "theo tài liệu chính thức",
    "trang chính thức cho biết",
];

fn answer_attributes_to_external_source(text: &str) -> bool {
    let lower = text.to_lowercase();
    SOURCE_ATTRIBUTION_PHRASES.iter().any(|p| lower.contains(p))
}

/// Why the research-integrity gate is bouncing an answer.
struct ResearchViolation {
    /// Cited URLs (normalized) that were never opened this turn.
    unopened: Vec<String>,
    /// Citations exist (`[n]` markers / a sources section) but no
    /// URL can be checked because none was opened at all.
    bracket_only: bool,
    /// The answer attributes claims to a specific external source
    /// although nothing was opened this turn.
    attributed: bool,
}

/// Judge one text (a final answer, or a deliverable file's content)
/// against the turn's source ledger. `Some` = the text cites
/// sources this turn never opened. Tight activation, mirroring
/// the gate's spec: the text must carry citation form (a prose
/// URL, bracket citations, a sources section) or — on a turn that
/// did web research and opened nothing — attribute claims to a
/// specific external source. Silent for local-only turns
/// (file/shell/code work), for answers without citation form, for
/// answers whose citations were all opened, and for un-cited
/// claims the answer already labels unverified.
fn research_violation_for_text(text: &str, ledger: &SourceLedger) -> Option<ResearchViolation> {
    if ledger.local_only() {
        return None;
    }
    let prose = strip_code_spans(text);
    let cited = cited_urls_in_answer(text);
    let unopened: Vec<String> = cited
        .iter()
        .filter(|u| !ledger.has_opened(u))
        .cloned()
        .collect();
    if !unopened.is_empty() {
        return Some(ResearchViolation { unopened, bracket_only: false, attributed: false });
    }
    if !cited.is_empty() {
        return None; // every cited source was opened this turn
    }
    if ledger.opened_is_empty() && !answer_labels_unverified(&prose) {
        let brackets = count_bracket_citations(&prose);
        let section = answer_has_sources_section(&prose);
        if brackets >= 2 || (brackets >= 1 && section) || section {
            return Some(ResearchViolation {
                unopened: Vec::new(),
                bracket_only: true,
                attributed: false,
            });
        }
        if ledger.web_active && answer_attributes_to_external_source(&prose) {
            return Some(ResearchViolation {
                unopened: Vec::new(),
                bracket_only: false,
                attributed: true,
            });
        }
    }
    None
}

/// The bounce sent (once per turn) when the research-integrity
/// gate fires: open the cited sources and revise, or drop the
/// citations and label the claims unverified. The next answer
/// after the bounce stands whatever it says.
fn research_grounding_nudge(violation: &ResearchViolation) -> String {
    if violation.bracket_only {
        return "[System] Research-integrity check: your answer carries citations (bracket references or a sources list), but no source was opened in this turn — nothing was fetched or read, so those citations point at pages you never saw. Open the sources you cite now (web_fetch / web_scrape / browser_open) and revise any claim they do not support, or remove the citations and label the claims unverified (chưa kiểm chứng). The same rule applies to any deliverable file you wrote this turn. Then give your final answer."
            .to_string();
    }
    if violation.attributed {
        return "[System] Research-integrity check: your answer attributes factual claims to a specific external source, but no source was opened in this turn — nothing was fetched or read, so those claims come from memory, not from that source. Open the source now (web_fetch / web_scrape / browser_open) and revise any claim it does not support, or label the claims unverified (chưa kiểm chứng) and remove the attribution. The same rule applies to any deliverable file you wrote this turn. Then give your final answer."
            .to_string();
    }
    let list = violation
        .unopened
        .iter()
        .take(3)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let more = if violation.unopened.len() > 3 {
        format!(" (and {} more)", violation.unopened.len() - 3)
    } else {
        String::new()
    };
    format!(
        "[System] Research-integrity check: your answer cites source(s) you never opened in this turn: {list}{more}. Cited means opened: a link may only be cited for a page you actually fetched or read this turn — a search result, a snippet, or a bibliography entry you never opened is not a read source. Open each cited source now (web_fetch / web_scrape / browser_open) and revise any claim it does not support, or remove the citation and label the claim unverified (chưa kiểm chứng). The same rule applies to any deliverable file you wrote this turn. Then give your final answer."
    )
}

/// Flag phrases that discharge a CONTESTED claim: the answer
/// itself signals that sources disagree. Bilingual rule table,
/// audited like `UNVERIFIED_MARKERS` above — an answer carrying
/// any one of these has taken the honest path for contested
/// claims, whatever else it says.
const CONTESTED_FLAG_MARKERS: &[&str] = &[
    "mâu thuẫn",
    "tranh cãi",
    "khác nhau giữa các nguồn",
    "các nguồn khác nhau",
    "không thống nhất",
    "chưa thống nhất",
    "hai phía",
    "cả hai phía",
    "contested",
    "conflicting",
    "conflict between sources",
    "sources disagree",
    "sources differ",
    "differ between sources",
    "disputed",
];

/// Flag phrases that discharge a SINGLE_SOURCE claim: the answer
/// itself signals the claim rests on one source / is unverified.
const SINGLE_SOURCE_FLAG_MARKERS: &[&str] = &[
    "đơn nguồn",
    "chỉ một nguồn",
    "chỉ có một nguồn",
    "một nguồn duy nhất",
    "theo một nguồn",
    "chưa kiểm chứng",
    "chưa được kiểm chứng",
    "chưa xác minh",
    "chưa được xác nhận",
    "chưa đối chiếu",
    "single source",
    "single-source",
    "only one source",
    "only a single source",
    "unverified",
    "not verified",
    "could not verify",
];

fn answer_flags_claim(text: &str, verdict: FlaggedVerdict) -> bool {
    let lower = text.to_lowercase();
    let markers: &[&str] = match verdict {
        FlaggedVerdict::Contested => CONTESTED_FLAG_MARKERS,
        FlaggedVerdict::SingleSource => SINGLE_SOURCE_FLAG_MARKERS,
    };
    markers.iter().any(|m| lower.contains(m))
}

/// True when `answer` ASSERTS `claim` (conservative match): the
/// answer carries one of the claim's salient figures, or at least
/// 60% of the claim's content words (4+ chars) appear in it.
fn answer_asserts_claim(answer: &str, claim: &FlaggedClaim) -> bool {
    if !claim.numbers.is_empty() {
        let answer_numbers = extract_number_tokens(answer);
        if claim.numbers.iter().any(|n| answer_numbers.contains(n)) {
            return true;
        }
    }
    let words = content_words(&claim.text);
    if words.is_empty() {
        return false;
    }
    let answer_words = content_words(answer);
    let hits = words.iter().filter(|w| answer_words.contains(w)).count();
    hits * 5 >= words.len() * 3 // >= 60%
}

/// Why the research-QA gate is bouncing an answer: flagged claims
/// (CONTESTED / SINGLE_SOURCE in a `deep_research` verdict pack)
/// the answer asserts plainly, without the flag its verdict needs.
struct QaFlagViolation {
    unflagged: Vec<FlaggedClaim>,
}

/// Judge one final answer against the turn's flagged QA claims.
/// `Some` = the answer plainly asserts at least one flagged claim:
/// it matches the claim (salient figure, or ≥60% content-word
/// overlap) and carries NO flag phrase for that claim's verdict
/// anywhere in the answer. Silent when the turn ran no
/// `deep_research` (no flagged claims recorded), when the answer
/// does not assert a flagged claim, or when it flags it.
fn qa_flag_violation_for_text(text: &str, ledger: &SourceLedger) -> Option<QaFlagViolation> {
    if ledger.flagged_claims.is_empty() {
        return None;
    }
    let unflagged: Vec<FlaggedClaim> = ledger
        .flagged_claims
        .iter()
        .filter(|c| answer_asserts_claim(text, c) && !answer_flags_claim(text, c.verdict))
        .cloned()
        .collect();
    if unflagged.is_empty() {
        None
    } else {
        Some(QaFlagViolation { unflagged })
    }
}

/// The bounce sent (once per turn, through the same
/// `research_gate_fired` latch as F2) when the research-QA gate
/// fires: flag the claims, or present both sides. The next answer
/// after the bounce stands whatever it says.
fn qa_flag_nudge(violation: &QaFlagViolation) -> String {
    let mut lines = String::new();
    for c in violation.unflagged.iter().take(3) {
        lines.push_str(&format!("\n- [{}] {}", c.verdict.label(), c.text));
    }
    format!(
        "[System] Research-QA check: this turn's deep_research verdict pack flagged the claim(s) below, but your answer states them plainly, with no flag:{lines}\nFor a CONTESTED claim, present both sides and say the sources conflict (mâu thuẫn / khác nhau giữa các nguồn). For a SINGLE_SOURCE claim, flag it as single-source / unverified (đơn nguồn / chưa kiểm chứng). Revise the answer accordingly, then give your final answer."
    )
}

/// The synthesis-path form of the research-integrity rule (no
/// bounce is possible once tool turns run out).
const RESEARCH_SYNTHESIS_NOTE: &str = "[System] Note for the final answer: research integrity — cite only sources actually opened in this turn (fetched, scraped, browsed or read). A claim whose source was never opened must be labelled unverified (chưa kiểm chứng) and must not carry that source's link as a citation.";

/// The closing instruction for the forced final-synthesis call made
/// when a turn runs out of tool turns.
const FINAL_SYNTHESIS_NUDGE: &str = "[System] You have run out of tool turns. Write the final answer NOW from the tool results above — synthesize them into a real reply in the user's language. Never paste raw tool output (such as JSON) as your answer. If the results do not contain what was asked for, say honestly what you could and could not find.";

/// The plan-completion gate: the note to bounce a premature final
/// answer with, or `None` when the gate stays silent.
///
/// The plan is read through the SAME task-local the `update_plan`
/// tool writes through ([`crate::tools::plan::PLAN_CONTEXT`]), so
/// the gate judges exactly the plan the model has been updating —
/// and it is re-read from the store at answer time, so steps the
/// model finished earlier in this same turn already count. Silent
/// when the turn runs outside a plan context (drivers that never
/// install one), when the session has no plan, or when no steps are
/// still open.
///
/// Subagent turns are EXEMPT: a subagent shares its parent's plan
/// context (its `update_plan` calls sign with the parent's session)
/// but owns only a bounded subtask — the parent's other open steps,
/// including steps that depend on the subagent's own report, are
/// the parent's to confront, and the parent's gate re-checks the
/// shared plan state when the subagent returns. Gating the child
/// would bounce it over work it cannot and should not do.
fn plan_gate_note_for_turn(shared: &Shared) -> Option<String> {
    if shared.subagent_depth > 0 {
        return None;
    }
    let session_id = crate::tools::plan::PLAN_CONTEXT
        .try_with(|c| c.session_id.clone())
        .ok()?;
    crate::tools::plan::plan_gate_note(&session_id)
}

/// The turn continues with the published plan as-is.
const PLAN_GATE_APPROVED_NOTE: &str = "[System] The owner approved your plan. Execute it now, step by step, keeping update_plan current as steps complete.";

/// The turn continues with the owner's edited plan.
const PLAN_GATE_EDITED_NOTE: &str = "[System] The owner edited your plan before approving it. The saved plan now holds the owner's steps — execute THAT plan, keeping update_plan current as steps complete.";

/// The plan must not execute (owner declined).
const PLAN_GATE_DECLINE_NOTE: &str = "[System] The owner declined the plan you published. Do NOT execute any of its steps and do NOT call any more tools. In your final answer, briefly confirm that nothing was executed and ask how the owner wants to proceed.";

/// The plan must not execute (nobody decided in time — the wait
/// resolving to the safe side, like a broker park timing out).
const PLAN_GATE_EXPIRED_NOTE: &str = "[System] The plan-approval wait timed out without an owner decision, so the plan counts as declined. Do NOT execute any of its steps and do NOT call any more tools. In your final answer, briefly say the plan was not approved in time and nothing was executed.";

/// The deterministic final answer when the post-decline
/// tool-less call yields nothing.
const PLAN_GATE_DECLINED_FALLBACK: &str =
    "Plan not approved — nothing was executed. (Kế hoạch chưa được duyệt — em chưa thực hiện bước nào.)";

/// What the plan-approval park resolved to (P3).
enum PlanGateOutcome {
    Proceed,
    ProceedEdited,
    /// End the turn without executing; the payload is the note
    /// the model sees before its tool-less confirmation call.
    Declined(String),
    /// The owner's Stop landed during the park.
    Cancelled,
}

/// The plan-approval park (P3): when this bot's owner enabled the
/// gate and the turn just published a multi-step plan, register
/// the pending and wait for the owner's decision. `None` = the
/// gate does not apply and the turn must proceed untouched —
/// gate off (the default), no bot identity on the turn, or the
/// published plan has fewer than two steps.
///
/// The wait is watchdog-supervised with the park oracle extended
/// to plan pendings (see wiring), so owner-waiting time freezes
/// the watchdog clocks exactly like a broker park.
async fn plan_gate_decision(
    shared: &Shared,
    watchdog: &TurnWatchdog,
    park_check: &(dyn Fn() -> bool + Send + Sync),
) -> Option<PlanGateOutcome> {
    use crate::server::plan_gate::PlanDecision;
    let bot_id = crate::groups::bot_factory::BOT_FACTORY_CONTEXT
        .try_with(|ctx| ctx.requester_bot_id.clone())
        .ok()?;
    if !crate::server::plan_gate::enabled_for(&bot_id) {
        return None;
    }
    let session_id = crate::tools::plan::PLAN_CONTEXT
        .try_with(|c| c.session_id.clone())
        .ok()?;
    let plan = crate::tools::plan::load_plan(&session_id)?;
    if plan.steps.len() < 2 {
        return None;
    }
    let steps: Vec<String> = plan.steps.iter().map(|s| s.text.clone()).collect();
    let (id, rx) = crate::server::plan_gate::create_pending(&bot_id, &session_id, steps);
    emit_phase(
        &shared.config.progress,
        TurnPhase::with_detail("plan_gate_waiting", &id),
    );
    let decision = match await_supervised(
        crate::server::plan_gate::wait_decision_owned(id, rx),
        watchdog,
        park_check,
    )
    .await
    {
        StepOutcome::Done(decision) => decision,
        // The clocks freeze while a plan pending is live, so a
        // cut here means the wait ended some other way — resolve
        // to the safe side.
        StepOutcome::WatchdogCut(_) => PlanDecision::Expired,
    };
    match decision {
        PlanDecision::Approve => Some(PlanGateOutcome::Proceed),
        PlanDecision::Edit(new_steps) => {
            let steps: Vec<crate::tools::plan::PlanStep> = new_steps
                .iter()
                .map(|text| crate::tools::plan::PlanStep {
                    text: text.clone(),
                    status: "pending".to_string(),
                    error: None,
                    turn_id: None,
                })
                .collect();
            if let Ok(saved) = crate::tools::plan::save_plan(&session_id, steps) {
                // Re-stream so the PlanCard shows the owner's plan.
                if let Some(tx) = &shared.config.progress {
                    let detail = serde_json::to_string(&saved.steps).unwrap_or_default();
                    let _ = tx.send(TurnPhase::with_detail("plan", &detail));
                }
            }
            Some(PlanGateOutcome::ProceedEdited)
        }
        PlanDecision::Decline => Some(PlanGateOutcome::Declined(
            PLAN_GATE_DECLINE_NOTE.to_string(),
        )),
        PlanDecision::Expired => Some(PlanGateOutcome::Declined(
            PLAN_GATE_EXPIRED_NOTE.to_string(),
        )),
        PlanDecision::Cancelled => Some(PlanGateOutcome::Cancelled),
    }
}

/// Plain-language reason a turn stopped early, in the user's
/// language. These strings are user-facing: no stop-reason jargon
/// (`early_exit:…`), just what actually happened.
fn abort_reason_plain(stop_reason: &str, vietnamese: bool) -> &'static str {
    match (stop_reason, vietnamese) {
        ("early_exit:repeated_tool_calls", true) => {
            "bot lặp lại cùng một thao tác nhiều lần mà không có tiến triển mới, nên lượt đã bị dừng sớm"
        }
        ("early_exit:repeated_tool_calls", false) => {
            "the turn kept repeating the same tool calls without making new progress, so it was stopped early"
        }
        ("early_exit:empty_observations", true) => {
            "các công cụ liên tục trả về kết quả trống, nên lượt đã bị dừng sớm"
        }
        ("early_exit:empty_observations", false) => {
            "the tools kept returning empty results, so the turn was stopped early"
        }
        ("early_exit:repeated_errors", true) => {
            "cùng một công cụ liên tục báo lỗi, nên lượt đã bị dừng sớm"
        }
        ("early_exit:repeated_errors", false) => {
            "the same tool kept failing, so the turn was stopped early"
        }
        // Loop guard stop reasons (DESIGN §9.3): produced when
        // the guard enforces a STOP in active mode (P3); the
        // plain-language arms live here so the reason format and
        // its wording are one settled contract.
        ("early_exit:loop_guard:dead_call", true) => {
            "bot lặp lại một thao tác cứ báo cùng một lỗi không tự khỏi được, nên lượt đã bị dừng sớm"
        }
        ("early_exit:loop_guard:dead_call", false) => {
            "the turn kept retrying a call that fails the same unrecoverable way, so it was stopped early"
        }
        ("early_exit:loop_guard:same_answer", true) => {
            "bot lặp lại một thao tác luôn trả về cùng một kết quả, nên lượt đã bị dừng sớm"
        }
        ("early_exit:loop_guard:same_answer", false) => {
            "the turn kept repeating a call that always returns the same result, so it was stopped early"
        }
        ("early_exit:loop_guard:no_progress", true) => {
            "bot đã thử nhiều bước mà không có thêm được gì mới, nên lượt đã bị dừng sớm"
        }
        ("early_exit:loop_guard:no_progress", false) => {
            "the turn took several steps without producing anything new, so it was stopped early"
        }
        ("budget_exhausted", true) => {
            "lượt đã hết ngân sách token trước khi công việc hoàn thành"
        }
        ("budget_exhausted", false) => {
            "the turn's token budget was exhausted before the task finished"
        }
        (_, true) => "lượt đã hết số bước cho phép trước khi công việc hoàn thành",
        (_, false) => "the turn ran out of steps before the task finished",
    }
}

/// Outcome of a watchdog-supervised await (BITE 1).
enum StepOutcome<T> {
    Done(T),
    WatchdogCut(CutReason),
}

/// Await `fut` under the turn watchdog: `Done` with the future's
/// output, or `WatchdogCut` when the watchdog fires first — the
/// future is then dropped (for the LLM stream that closes the
/// provider connection, exactly like a user Stop; for a tool batch
/// it aborts the in-flight calls, which is the point: the batch is
/// presumed wedged). Deliberately NOT raced against the user Stop
/// signal for tool batches — Stop keeps its documented semantics
/// (polite, lands at the next step boundary); the watchdog is the
/// hard bound for a turn that can no longer be trusted to finish.
async fn await_supervised<T>(
    fut: impl std::future::Future<Output = T>,
    watchdog: &TurnWatchdog,
    parked: &(dyn Fn() -> bool + Send + Sync),
) -> StepOutcome<T> {
    tokio::pin!(fut);
    tokio::select! {
        biased;
        cut = watchdog.wait(parked) => StepOutcome::WatchdogCut(cut),
        out = &mut fut => StepOutcome::Done(out),
    }
}

/// The visible outcome of a watchdog-cut turn (BITE 1): the cut is
/// stated plainly, with the activity/tool the turn died in, how
/// many tool steps it completed, the last completed step, and the
/// plan steps still open. Composed locally — a wedged turn gets no
/// synthesis LLM call — in the abort notices' bilingual style.
fn watchdog_cut_reply(
    cut: &CutReason,
    trace: &[ReactStep],
    prompt: &str,
    shared: &Shared,
) -> String {
    let vi = prompt_looks_vietnamese(prompt);
    let reason = cut.describe();
    // Only genuinely completed steps count: the trace also holds
    // the cut batch's own synthetic observations (they say the call
    // "was cut by the turn watchdog"), which are not completions.
    let completed: Vec<&ReactStep> = trace
        .iter()
        .filter(|s| {
            !s.observation
                .as_deref()
                .unwrap_or("")
                .contains("was cut by the turn watchdog")
        })
        .collect();
    let steps = completed.len();
    let last_block = match completed.last() {
        Some(s) => {
            let tool = s
                .action
                .as_ref()
                .map(|a| a.name.as_str())
                .unwrap_or("?");
            let obs = s.observation.as_deref().unwrap_or("");
            let excerpt: String = obs.chars().take(200).collect();
            if vi {
                format!("\nBước hoàn thành cuối: {tool} → {excerpt}")
            } else {
                format!("\nLast completed step: {tool} → {excerpt}")
            }
        }
        None => String::new(),
    };
    // Open plan steps, from the same source the abort notices use.
    let open_steps: Vec<String> = plan_gate_note_for_turn(shared)
        .map(|note| {
            note.lines()
                .filter(|l| l.starts_with("- ["))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let open_block = if open_steps.is_empty() {
        String::new()
    } else if vi {
        format!("\nCác bước chưa xong:\n{}", open_steps.join("\n"))
    } else {
        format!("\nUnfinished steps:\n{}", open_steps.join("\n"))
    };
    if vi {
        format!(
            "Lượt này đã bị cắt bởi watchdog của Dias: {reason}. Việc CHƯA hoàn thành — chưa có kết quả cuối nào được xác nhận.\nTiến độ trước khi cắt: {steps} bước công cụ đã hoàn thành.{last_block}{open_block}\nBạn nhắn mình làm tiếp hoặc thử cách khác nhé."
        )
    } else {
        format!(
            "This turn was cut by Dias's turn watchdog: {reason}. The task is NOT complete — no final result was confirmed.\nProgress before the cut: {steps} tool step(s) completed.{last_block}{open_block}\nPlease ask me to continue or try a different approach."
        )
    }
}

/// Does this conversation read as Vietnamese? Checks the prompt
/// for Vietnamese-specific letters (precomposed tone vowels and
/// ă/â/đ/ê/ô/ơ/ư). Used ONLY to pick the language of the fixed
/// abort notice below — never for routing or content decisions.
fn prompt_looks_vietnamese(prompt: &str) -> bool {
    prompt.chars().any(|c| {
        ('\u{1ea0}'..='\u{1ef9}').contains(&c)
            || matches!(
                c,
                'ă' | 'â' | 'đ' | 'ê' | 'ô' | 'ơ' | 'ư' | 'Ă' | 'Â' | 'Đ' | 'Ê' | 'Ô' | 'Ơ'
                    | 'Ư' | 'à' | 'á' | 'ả' | 'ã' | 'ạ' | 'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ' | 'ì'
                    | 'í' | 'ỉ' | 'ĩ' | 'ị' | 'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ' | 'ù' | 'ú'
                    | 'ủ' | 'ũ' | 'ụ' | 'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ'
            )
    })
}

/// The truthful user-facing reply for a turn that was aborted
/// (smart early-exit, token budget, or step budget without a
/// synthesized answer): the task is INCOMPLETE, here is the
/// plain-language reason, and — when the session's plan still has
/// open steps — those steps are named. Before this existed, an
/// aborted turn kept its last raw tool observation as the "answer"
/// (a JSON snapshot dump, which the reply cleaner then replaced
/// with a generic success placeholder) and recorded
/// `success: true` in the turn digest — a silent failure dressed
/// as completion (food-order rig, Phase 1A turn A2).
fn truthful_abort_reply(stop_reason: &str, prompt: &str, shared: &Shared) -> String {
    let vi = prompt_looks_vietnamese(prompt);
    let reason = abort_reason_plain(stop_reason, vi);
    // Reuse the plan gate's open-step list (same source of truth,
    // same subagent exemption) and keep only its step lines.
    let open_steps: Vec<String> = plan_gate_note_for_turn(shared)
        .map(|note| {
            note.lines()
                .filter(|l| l.starts_with("- ["))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let steps_block = if open_steps.is_empty() {
        String::new()
    } else if vi {
        format!("\nCác bước chưa xong:\n{}", open_steps.join("\n"))
    } else {
        format!("\nUnfinished steps:\n{}", open_steps.join("\n"))
    };
    if vi {
        format!(
            "Việc này CHƯA hoàn thành: {reason}. Chưa có kết quả cuối nào được xác nhận — bạn nhắn mình làm tiếp hoặc thử cách khác nhé.{steps_block}"
        )
    } else {
        format!(
            "This task is NOT complete: {reason}. No final result was confirmed — please ask me to continue or try a different approach.{steps_block}"
        )
    }
}

/// True when `candidate` merely echoes the last tool observation:
/// verbatim/contained, or a bare JSON dump sharing its head with the
/// observation. Short replies are exempt (a tool that returns "ok"
/// and a model that answers "ok" is not an echo dump).
fn is_tool_echo(candidate: &str, last_observation: &str) -> bool {
    let cand = candidate.trim();
    if cand.chars().count() < 24 {
        return false;
    }
    let obs = last_observation.trim();
    if obs.is_empty() {
        return false;
    }
    if obs == cand || obs.contains(cand) {
        return true;
    }
    // Same JSON, re-serialized (sorted keys, different spacing):
    // compare structurally when both sides parse.
    if cand.starts_with('{') || cand.starts_with('[') {
        if let (Ok(a), Ok(b)) = (
            serde_json::from_str::<serde_json::Value>(cand),
            serde_json::from_str::<serde_json::Value>(obs),
        ) {
            if a == b {
                return true;
            }
        }
    }
    if (cand.starts_with('{') || cand.starts_with('['))
        && serde_json::from_str::<serde_json::Value>(cand).is_ok()
    {
        let head: String = cand.chars().take(48).collect();
        if obs.contains(&head) {
            return true;
        }
    }
    false
}

/// The ReAct loop: drives model → tool → observation turns until the model
/// answers without requesting a tool, the turn budget is hit, the smart
/// controller bails out, or `max_turns` is exhausted.
///
/// `run_turn` borrows `&mut self` because the live context (messages,
/// trajectory, token ledger) is per-turn mutable state — exactly like the
/// Python loop's `self.messages` / `self.history`.
pub struct ReActLoop {
    shared: Shared,
    messages: Vec<Message>,
    trajectory: Trajectory,
    controller: TurnController,
    ledger: TokenLedger,
    budget_exceeded: bool,
    /// Spend counted against `config.token_budget` — NOT the billed
    /// ledger above. The budget counts the turn's fixed presentation
    /// (system prompt + tool deck) once, with the first model
    /// response; every later response is charged only for what it
    /// carries beyond that fixed prefix, plus all of its output.
    /// Rationale (capability exam Part B, defect 1): the raw sum of
    /// per-step inputs charges the same ~10k-token presentation at
    /// every step, so a subagent child's 60k ceiling was exhausted
    /// by re-sent presentation alone before trivial work finished —
    /// the ceiling was sized before ToolDeck existed. Counted this
    /// way the ceiling still bounds real work (retained history is
    /// charged in full at every step it rides along, output always
    /// counts), it just stops taxing the room rent per step.
    budget_spend: u64,
    /// Estimated tokens of this turn's fixed presentation, measured
    /// at turn start from the actual system prompt + presented
    /// schemas (the codebase's chars/4 estimator).
    budget_static_tokens: u64,
    /// Model responses charged so far this turn (the first one is
    /// charged its full input; see `budget_spend`).
    budget_charges: u64,
}

impl ReActLoop {
    pub fn new(
        llm: Arc<dyn LlmClient>,
        tools: Arc<dyn ToolExecutor>,
        config: HarnessConfig,
        tool_schemas: Vec<ToolSchema>,
    ) -> Self {
        let controller = TurnController::new(config.max_turns);
        let session_id = config.session_id.clone();
        let deck = Arc::new(ToolDeck::build(&tool_schemas));
        let guard = Arc::new(Mutex::new(loop_guard::LoopGuard::new(
            config.loop_guard_mode,
            config.max_turns,
            &config.session_id,
            loop_guard::GuardSurface::Chat,
        )));
        // Loop guard learning (P4): attach the stats store home
        // when the config carries one (the wiring layer sets
        // `$DIAS_HOME`; tests leave it unset and stay hermetic).
        // Subagent loops clone the config, so the store home
        // propagates to them with their own surface (§9.6).
        if let Some(store) = &config.loop_guard_store {
            guard
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .set_store_home(Some(store.clone()));
        }
        Self {
            shared: Shared { llm, tools, config, selector: None, policy: None, tool_schemas, subagent_depth: 0, park_check: None, deck, loop_guard: guard },
            messages: Vec::new(),
            trajectory: Trajectory::new(session_id),
            controller,
            ledger: TokenLedger::default(),
            budget_exceeded: false,
            budget_spend: 0,
            budget_static_tokens: 0,
            budget_charges: 0,
        }
    }

    /// Set the subagent nesting depth (crate-internal: used when a parent
    /// turn spawns this loop as a subagent).
    pub(crate) fn with_subagent_depth(mut self, depth: u8) -> Self {
        self.shared.subagent_depth = depth;
        // Loop guard (DESIGN §9.6): subagent turns run the guard
        // under their own surface, so their evidence never mixes
        // with the chat surface's.
        if depth > 0 {
            lock_guard(&self.shared).set_surface(loop_guard::GuardSurface::Subagent);
        }
        self
    }

    pub fn with_selector(mut self, selector: ToolSelector) -> Self {
        self.shared.selector = Some(selector);
        self
    }

    pub fn with_policy(mut self, policy: Arc<dyn ToolPolicy>) -> Self {
        self.shared.policy = Some(policy);
        self
    }

    /// Install the turn watchdog's park oracle (BITE 1): a probe
    /// reporting whether this turn is currently parked on a broker
    /// approval. While it reports true, the watchdog freezes both
    /// of its clocks — a parked turn is waiting on a human by
    /// design, not stalling.
    pub fn with_park_check(mut self, check: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.shared.park_check = Some(check);
        self
    }

    /// Seed the tool deck with names discovered by earlier turns of
    /// this conversation (session retention, installed by the wiring
    /// layer). Names outside this loop's scoped list are ignored by
    /// the deck — seeding can never widen a bot's reach.
    pub fn seed_discovered_tools(&self, names: &[String]) {
        self.shared.deck.seed(names);
    }

    /// Tool names this turn's deck has loaded beyond the core set:
    /// discoveries from `search_tools` plus seeded names that belong
    /// to this loop's list. The wiring layer persists these per
    /// session at turn end.
    pub fn discovered_tool_names(&self) -> Vec<String> {
        self.shared.deck.discovered_names()
    }

    pub fn trajectory(&self) -> &Trajectory {
        &self.trajectory
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    pub fn budget_exceeded(&self) -> bool {
        self.budget_exceeded
    }

    /// Start a fresh conversation without rebuilding the loop.
    pub fn reset(&mut self) {
        self.messages.clear();
        self.trajectory = Trajectory::new(self.shared.config.session_id.clone());
        self.controller.reset();
        self.ledger = TokenLedger::default();
        self.budget_exceeded = false;
        self.budget_spend = 0;
        self.budget_static_tokens = 0;
        self.budget_charges = 0;
    }

    /// Charge one model response against the turn's token budget
    /// (see `budget_spend` on the struct): the first response counts
    /// its full input — that is where the fixed presentation is paid
    /// for, once — and every later response counts only the input it
    /// carries beyond that fixed prefix, plus all of its output.
    /// The billed ledger is deliberately untouched: usage records
    /// keep the provider-reported totals exactly as before.
    fn charge_budget(&mut self, input_tokens: u64, output_tokens: u64) {
        let counted_input = if self.budget_charges == 0 {
            input_tokens
        } else {
            input_tokens.saturating_sub(self.budget_static_tokens)
        };
        self.budget_charges += 1;
        self.budget_spend = self
            .budget_spend
            .saturating_add(counted_input)
            .saturating_add(output_tokens);
    }

    /// Token totals accumulated during the last [`ReActLoop::run_turn`].
    /// The wiring layer reads this after the turn to persist usage/cost.
    pub fn token_ledger(&self) -> &TokenLedger {
        &self.ledger
    }

    /// Drive the model/tool loop until the model answers without requesting
    /// a tool. Mirrors `ReActLoop._run_live_turn`.
    pub async fn run_turn(&mut self, prompt: &str) -> Result<TurnResult, AgentError> {
        if let Some(system) = &self.shared.config.system_prompt {
            if !system.trim().is_empty() {
                self.messages.push(Message::system(system.clone()));
            }
        }
        // Deferred tool loading (ToolDeck): when the deck serves this
        // turn (no legacy selector installed — the production shape),
        // the system prompt carries the compact tool index (names +
        // one-line descriptions), so the model knows its full reach
        // while only core schemas are presented. The block is static
        // for the whole turn (later discoveries do not rewrite it).
        //
        // `sys_boundary` tracks where the system message's
        // byte-stable region ends AFTER seating, for the prompt-cache
        // boundary mark below.
        let mut sys_boundary: Option<usize> = self.shared.config.tool_index_at;
        if self.shared.selector.is_none() {
            if let Some(index) = self.shared.deck.index_block(&self.shared.tool_schemas) {
                match self.messages.last_mut() {
                    Some(last) if last.role == "system" => {
                        // Seat the index at the end of the system
                        // prompt's stable region when the composer
                        // marked one (`tool_index_at`): the index is
                        // byte-identical across a bot's turns, so
                        // inside the stable region it joins the
                        // prefix provider caches can reuse on later
                        // turns. Appended after the volatile tail
                        // (the fallback below, and the only option
                        // for prompts whose layout the composer did
                        // not mark) it could never be part of that
                        // shared prefix. An offset that does not
                        // land on a char boundary of THIS message
                        // (a caller paired it with a different
                        // prompt) falls back to appending — the
                        // index is never lost, only seated late.
                        let at = self.shared.config.tool_index_at.filter(|&at| {
                            at <= last.content.len() && last.content.is_char_boundary(at)
                        });
                        match at {
                            Some(at) => {
                                let mut seated =
                                    String::with_capacity(last.content.len() + index.len() + 2);
                                seated.push_str(&last.content[..at]);
                                seated.push_str("\n\n");
                                seated.push_str(&index);
                                seated.push_str(&last.content[at..]);
                                last.content = seated;
                                // The seated index is part of the
                                // stable region: the boundary moves
                                // past it ("\n\n" + index bytes).
                                sys_boundary = Some(at + 2 + index.len());
                            }
                            None => {
                                last.content.push_str("\n\n");
                                last.content.push_str(&index);
                            }
                        }
                    }
                    _ => self.messages.insert(0, Message::system(index)),
                }
            }
        }
        // Mark the prompt-cache boundary on the leading system
        // message: everything before it is byte-identical across
        // this bot's turns, everything after it is per-turn volatile
        // content. The wiring adapter lifts the mark into the
        // provider request; the Anthropic client splits its cache
        // breakpoints there so the stable head survives the volatile
        // tail's churn (a memory save, a goal step, the clock
        // rolling over) instead of missing the whole system block.
        // Only applied when the leading message is the composed
        // system prompt this config describes (an index-only system
        // inserted above keeps no mark) and the offset lands on a
        // char boundary of its final content.
        if let Some(first) = self.messages.first_mut() {
            if first.role == "system" && first.cache_boundary.is_none() {
                if let Some(b) = sys_boundary.filter(|&b| {
                    b <= first.content.len() && first.content.is_char_boundary(b)
                }) {
                    first.cache_boundary = Some(b);
                }
            }
        }
        let mut opening = Message::user(prompt);
        opening.images = self.shared.config.initial_images.clone();
        self.messages.push(opening);

        self.controller.reset();
        self.controller.max_turns = self.shared.config.max_turns;
        // Loop guard: fresh evidence for the new prompt (the loop
        // object is reused across prompts in some embeddings).
        lock_guard(&self.shared).reset(self.shared.config.max_turns);
        self.ledger = TokenLedger::default();
        self.budget_exceeded = false;
        self.budget_spend = 0;
        self.budget_charges = 0;
        // Fixed presentation of THIS turn, for budget counting (see
        // `charge_budget`): the leading system messages (prompt +
        // deck index) plus the schemas presented at the first step,
        // estimated with the codebase's chars/4 rule. Measured from
        // the turn's actual composition, so it tracks catalog growth
        // instead of baking in a constant sized for a smaller deck.
        self.budget_static_tokens = {
            let sys_chars: usize = self
                .messages
                .iter()
                .take_while(|m| m.role == "system")
                .map(|m| m.content.chars().count())
                .sum();
            let presented = if self.shared.selector.is_some() {
                select_or_all(self.shared.selector.as_ref(), prompt, &self.shared.tool_schemas)
            } else if self.shared.deck.enabled() {
                self.shared.deck.presented(&self.shared.tool_schemas)
            } else {
                self.shared.tool_schemas.clone()
            };
            (sys_chars / 4 + ToolSelector::estimate_tokens(&presented)) as u64
        };

        // Turn watchdog (BITE 1, `harness::watchdog`): supervises
        // the loop's two long awaits below (the LLM stream and each
        // tool batch). Progress = the events the harness already
        // emits. When a progress sink exists, tap it: every phase
        // (streamed tokens included) feeds the clock on its way to
        // the real sink. The loop additionally notes its own step
        // boundaries directly, so silent turns (progress = None —
        // cron, channels) are supervised identically. The original
        // sender is restored before every return out of this fn.
        let watchdog = TurnWatchdog::new(self.shared.config.watchdog);
        let park_check: Arc<dyn Fn() -> bool + Send + Sync> =
            self.shared.park_check.clone().unwrap_or_else(|| Arc::new(|| false));
        let saved_progress = self.shared.config.progress.take();
        // Delivery guarantee (bug hunt 2026-11-05): the tap's
        // forwarder is SEALED and AWAITED before every return out
        // of this fn (see `flush_tap`), so when `run_turn` returns,
        // every phase the turn emitted has been delivered to the
        // caller's sink (or the sink is gone) — consumers that
        // drain the sink synchronously at turn end (the DM SSE
        // path's `try_recv` drain before its terminal events) rely
        // on exactly that. The seal — not tap-channel close — is
        // the drain trigger: a detached background subagent holds
        // a `Shared` clone whose config still carries a tap sender
        // clone (`spawn_subagent_background`), so waiting for all
        // senders to drop could stall the turn for the subagent's
        // whole budget. A phase emitted into the tap after the
        // seal (only possible from such a detached holder) is
        // dropped with the tap — it was never ordered against the
        // turn's own phases.
        let mut tap_flush: Option<TapFlush> = None;
        if let Some(orig) = saved_progress.clone() {
            let (tap_tx, mut tap_rx) =
                tokio::sync::mpsc::unbounded_channel::<TurnPhase>();
            let (seal_tx, mut seal_rx) = tokio::sync::oneshot::channel::<()>();
            let tap_wd = watchdog.clone();
            let handle = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        biased;
                        _ = &mut seal_rx => {
                            // Sealed: every send the turn itself
                            // made happened-before the seal, so the
                            // remainder is already queued — drain it
                            // and finish.
                            while let Ok(p) = tap_rx.try_recv() {
                                tap_wd.note_phase(&p);
                                if orig.send(p).is_err() {
                                    return;
                                }
                            }
                            break;
                        }
                        p = tap_rx.recv() => match p {
                            Some(p) => {
                                tap_wd.note_phase(&p);
                                if orig.send(p).is_err() {
                                    break;
                                }
                            }
                            None => break,
                        },
                    }
                }
            });
            tap_flush = Some((seal_tx, handle));
            self.shared.config.progress = Some(tap_tx);
        }
        let mut wd_cut: Option<CutReason> = None;

        let max_turns = self.shared.config.max_turns;
        let mut echo_nudged = false;
        // Context-overflow recovery is a ONE-SHOT: compact + retry
        // once; a second overflow surfaces the structured error.
        let mut overflow_recovered = false;
        let mut plan_gate_fired = false;
        // Deliverable guard (Part B defect B1): when the prompt names
        // an output file, the turn tracks whether it was actually
        // written — a draft nudge at two-thirds of the step budget,
        // and a one-time bounce if the model tries to finish without
        // ever writing it. Since the Part B re-run (finding N1) the
        // tracked state is the LAST write (path + content), not a
        // boolean: a first write holding only a draft/placeholder no
        // longer counts as the deliverable being done.
        let deliverable = deliverable_file_named_in(prompt);
        let mut deliverable_last_write: Option<(String, String)> = None;
        let mut draft_nudged = false;
        let mut deliverable_gate_fired = false;
        let mut deliverable_finalize_fired = false;
        // Poll damping (finding N2): the (job id, streak) of
        // consecutive polls of one still-running background job —
        // the streak's second and later polls get a compact
        // observation instead of the full status payload again.
        let mut last_poll: Option<(String, u32)> = None;
        // Transcript grounding (finding N3): how many
        // youtube_transcript calls this turn made, whether any of
        // them returned caption cues, and whether the grounding
        // gate has already bounced once.
        let mut transcript_calls: usize = 0;
        let mut transcript_got_cues = false;
        let mut transcript_gate_fired = false;
        // Research integrity (finding F2): the per-turn source
        // ledger — which external sources this turn actually
        // opened — and whether the integrity gate has already
        // bounced once.
        let mut source_ledger = SourceLedger::default();
        let mut research_gate_fired = false;
        // Goal evidence (P4): steps this turn claimed done via
        // goal_progress, judged at finalize against the pointers
        // this turn's own tools produced — one bounce, same
        // discipline as the gates above.
        let mut goal_evidence = GoalEvidenceTracker::default();
        let mut goal_evidence_gate_fired = false;
        // Plan-approval gate (P3): whether this turn already
        // parked on its first published plan. The gate itself is
        // opt-in per bot and OFF by default — see
        // `plan_gate_decision`.
        let mut plan_gate_parked = false;
        let mut tool_steps: usize = 0;
        let draft_threshold = (max_turns * 2 / 3).max(1);
        let mut trace: Vec<ReactStep> = Vec::new();
        let mut final_text = String::new();
        let mut error: Option<String> = None;
        let mut stop_reason = "ok".to_string();
        let mut broke = false;

        for _ in 0..max_turns {
            // User stop (desktop Stop button): end the turn at the
            // step boundary — a running tool is never killed
            // mid-flight, but no further step starts. Whatever the
            // trace already holds is the answer.
            if crate::harness::cancel::is_cancelled() {
                final_text = trace
                    .last()
                    .and_then(|s| s.observation.clone())
                    .unwrap_or_default();
                stop_reason = "cancelled".to_string();
                broke = true;
                break;
            }

            // Spend ceiling: stop spending, keep the last observation.
            // Counted spend (see `charge_budget`), not the raw billed
            // sum: the fixed presentation is counted once per turn.
            if let Some(budget) = self.shared.config.token_budget {
                if self.budget_spend >= budget {
                    error = Some(format!(
                        "Token budget of {budget} exhausted after {} counted tokens.",
                        self.budget_spend
                    ));
                    self.budget_exceeded = true;
                    final_text = trace.last().and_then(|s| s.observation.clone()).unwrap_or_default();
                    stop_reason = "budget_exhausted".to_string();
                    broke = true;
                    break;
                }
            }

            // Presentation precedence: an explicitly installed
            // selector keeps the legacy prompt-keyed pruning; with
            // no selector (production), the ToolDeck presents
            // core ∪ discovered when the scoped list is large, and
            // the full list otherwise. Reachability never depends
            // on this choice — execution validates against the full
            // `tool_schemas` either way.
            let schemas = if self.shared.selector.is_some() {
                select_or_all(self.shared.selector.as_ref(), prompt, &self.shared.tool_schemas)
            } else if self.shared.deck.enabled() {
                self.shared.deck.presented(&self.shared.tool_schemas)
            } else {
                self.shared.tool_schemas.clone()
            };
            // Microcompaction: stale tool outputs are truncated before the
            // model sees them again, so long turns don't drown in old logs.
            compact_stale_tool_outputs(&mut self.messages);
            // Real phase: the model is now reasoning / deciding the next step.
            emit_phase(&self.shared.config.progress, TurnPhase::new("reasoning"));
            watchdog.set_activity("reasoning");
            let resp: LlmResponse = match await_supervised(
                crate::harness::cancel::await_cancellable(
                    self.shared.llm.stream_with_tools(
                        &self.messages,
                        &schemas,
                        self.shared.config.progress.as_ref(),
                    ),
                ),
                &watchdog,
                &*park_check,
            )
            .await
            {
                StepOutcome::Done(Some(r)) => match r {
                    Ok(r) => r,
                    Err(e) => {
                        // Context-overflow recovery: compact the
                        // context once and retry the call once. The
                        // tap/progress stay live (the turn continues);
                        // a second overflow falls through to the
                        // normal error path below — never a loop.
                        if !overflow_recovered {
                            let is_overflow = matches!(
                                &e,
                                AgentError::Llm(le)
                                    if le.kind
                                        == crate::harness::types::LlmErrorKind::ContextOverflow
                            );
                            if is_overflow {
                                overflow_recovered = true;
                                compact_for_overflow(&mut self.messages);
                                continue;
                            }
                        }
                        self.shared.config.progress = saved_progress;
                        flush_tap(tap_flush).await;
                        // A provider error caused by cancellation
                        // (the cancellable stream lost the race) is
                        // still a cancelled turn: drain its spawned
                        // background jobs before leaving.
                        if crate::harness::cancel::is_cancelled() {
                            drain_spawned_jobs(&self.shared).await;
                        }
                        // Preserve the structured LlmError intact —
                        // stringifying here would throw away the
                        // classification the wiring seam just made.
                        return Err(e);
                    }
                },
                StepOutcome::WatchdogCut(cut) => {
                    // The model stream wedged (or the turn hit its
                    // total cap) before answering: cut it. The
                    // trace's completed steps feed the cut notice
                    // composed at the end of the turn.
                    emit_phase(
                        &self.shared.config.progress,
                        TurnPhase::with_detail("watchdog_cut", &cut.describe()),
                    );
                    stop_reason = cut.stop_reason().to_string();
                    wd_cut = Some(cut);
                    broke = true;
                    break;
                }
                StepOutcome::Done(None) => {
                    // Stopped mid-generation: the partial stream is
                    // dropped; the trace's last observation stands
                    // as the (possibly empty) answer.
                    final_text = trace
                        .last()
                        .and_then(|s| s.observation.clone())
                        .unwrap_or_default();
                    stop_reason = "cancelled".to_string();
                    broke = true;
                    break;
                }
            };

            // The model answered: that is progress, whatever it
            // decided (more tools, or the final answer).
            watchdog.note("reasoning");

            if let Some(usage) = &resp.usage {
                self.ledger.record_usage(usage);
                self.charge_budget(usage.input_tokens, usage.output_tokens);
            }

            if resp.tool_calls.is_empty() {
                // Echo guard: a weak reply sometimes just repeats the
                // last tool result verbatim (e.g. pastes the raw search
                // JSON as the "answer"). Nudge ONCE to synthesize or
                // retry differently instead of accepting the dump.
                if !echo_nudged
                    && trace
                        .iter()
                        .filter_map(|s| s.observation.as_deref())
                        .any(|obs| is_tool_echo(&resp.content, obs))
                {
                    echo_nudged = true;
                    self.messages.push(Message::assistant(&resp.content));
                    self.messages.push(Message::user(TOOL_ECHO_NUDGE));
                    continue;
                }
                // Plan-completion gate: if this session's plan still
                // has open steps, the model must confront them ONCE
                // before its answer is accepted — finish them now, or
                // disclose them by name in the final answer. Mirrors
                // the echo guard: one bounce, then the next final
                // answer stands whatever it says (no hostage-taking).
                if !plan_gate_fired {
                    if let Some(note) = plan_gate_note_for_turn(&self.shared) {
                        plan_gate_fired = true;
                        self.messages.push(Message::assistant(&resp.content));
                        self.messages.push(Message::user(&note));
                        continue;
                    }
                }
                // Deliverable gate: the prompt named an output file
                // and the model is finishing without ever writing it
                // this turn — bounce ONCE to write it from what the
                // turn gathered, then the next final answer stands
                // whatever it says (no hostage-taking, same as the
                // gates above). Live evidence: Part B task B1 ended
                // with its named report file never written.
                if !deliverable_gate_fired {
                    if let Some(file) = &deliverable {
                        if deliverable_last_write.is_none() {
                            deliverable_gate_fired = true;
                            self.messages.push(Message::assistant(&resp.content));
                            self.messages
                                .push(Message::user(&deliverable_final_nudge(file)));
                            continue;
                        }
                    }
                }
                // Deliverable finalize gate (N1): the file WAS
                // written, but its latest content is only a draft /
                // placeholder — bounce ONCE to replace it with the
                // final content before finishing. The Part B re-run's
                // B1 ended with an 82-byte "Drafting in progress..."
                // stub in the file and the whole report in chat
                // because the old boolean guard had already latched.
                if !deliverable_finalize_fired {
                    if let Some(file) = &deliverable {
                        if deliverable_last_write.is_some()
                            && !deliverable_is_final(&deliverable_last_write)
                        {
                            deliverable_finalize_fired = true;
                            self.messages.push(Message::assistant(&resp.content));
                            self.messages
                                .push(Message::user(&deliverable_finalize_nudge(file)));
                            continue;
                        }
                    }
                }
                // Transcript grounding gate (finding N3): the model
                // is finishing an answer carrying segment
                // timestamps, but EVERY youtube_transcript call this
                // turn failed or returned no cues — those timestamps
                // can only come from parametric memory. Bounce ONCE
                // to strip them or disclose the missing transcript;
                // the next answer stands whatever it says. A turn
                // that obtained cues, or an answer without a
                // timestamp list, passes untouched.
                if !transcript_gate_fired
                    && transcript_calls > 0
                    && !transcript_got_cues
                    && answer_has_segment_timestamps(&resp.content)
                {
                    transcript_gate_fired = true;
                    // Learning loop: the bounce drafts a lesson for
                    // the owner to review (best-effort, no behaviour
                    // change to the gate itself).
                    crate::tools::lessons::draft_gate_lesson(
                        "transcript",
                        &self.shared.config.session_id.clone(),
                    );
                    self.messages.push(Message::assistant(&resp.content));
                    self.messages.push(Message::user(TRANSCRIPT_GROUNDING_NUDGE));
                    continue;
                }
                // Research-integrity gate (finding F2): the model
                // is finishing an answer — or a deliverable file —
                // that cites sources this turn never opened (the
                // B1 shape: the report cited the canonical caching
                // page, surfaced by search, while nothing was ever
                // fetched and the mechanism described was wrong).
                // Bounce ONCE to open the cited sources and revise,
                // or to drop the citations and label the claims
                // unverified; the next answer stands whatever it
                // says. The deliverable file's content is judged by
                // the same ledger at this same finalize point — no
                // separate path (the N1 write-back below still owns
                // landing the final text in the file).
                if !research_gate_fired {
                    let violation = research_violation_for_text(&resp.content, &source_ledger)
                        .or_else(|| {
                            deliverable_last_write.as_ref().and_then(|(_, content)| {
                                research_violation_for_text(content, &source_ledger)
                            })
                        });
                    if let Some(violation) = violation {
                        research_gate_fired = true;
                        crate::tools::lessons::draft_gate_lesson(
                            "research",
                            &self.shared.config.session_id.clone(),
                        );
                        self.messages.push(Message::assistant(&resp.content));
                        self.messages
                            .push(Message::user(&research_grounding_nudge(&violation)));
                        continue;
                    }
                    // Research-QA gate (research-QA wave): a
                    // deep_research verdict pack this turn flagged
                    // claims CONTESTED / SINGLE_SOURCE, and the
                    // answer asserts one plainly — no flag, no both
                    // sides. Same one-bounce latch as F2 above: the
                    // next answer stands whatever it says.
                    if let Some(qa_violation) =
                        qa_flag_violation_for_text(&resp.content, &source_ledger)
                    {
                        research_gate_fired = true;
                        crate::tools::lessons::draft_gate_lesson(
                            "research_qa",
                            &self.shared.config.session_id.clone(),
                        );
                        self.messages.push(Message::assistant(&resp.content));
                        self.messages
                            .push(Message::user(&qa_flag_nudge(&qa_violation)));
                        continue;
                    }
                }
                // Goal-evidence gate (P4): the model marked goal
                // steps done in this turn without evidence pointers
                // this turn's work produced — the completion-claim
                // twin of the research gate above. Bounce ONCE to
                // attach real pointers (or to stop claiming the
                // step); the next answer stands whatever it says.
                // Subagent children are exempt, like the plan gate:
                // their claims settle through the parent's turn.
                // Chitchat and turns that never touch goal_progress
                // record no claims and pass silently.
                if !goal_evidence_gate_fired && self.shared.subagent_depth == 0 {
                    if let Some(violation) = goal_evidence.violation() {
                        goal_evidence_gate_fired = true;
                        crate::tools::lessons::draft_gate_lesson(
                            "goal_evidence",
                            &self.shared.config.session_id.clone(),
                        );
                        self.messages.push(Message::assistant(&resp.content));
                        self.messages
                            .push(Message::user(&goal_evidence_nudge(&violation)));
                        continue;
                    }
                }
                // Real phase: no more tools — the model is writing the final answer.
                emit_phase(&self.shared.config.progress, TurnPhase::new("writing"));
                final_text = resp.content.clone();
                self.messages.push(Message::assistant(&final_text));
                broke = true;
                break;
            }

            // Record the assistant turn (with its tool calls) before executing.
            self.messages.push(Message {
                role: "assistant".to_string(),
                content: resp.content.clone(),
                tool_calls: Some(
                    resp.tool_calls
                        .iter()
                        .map(|tc| ToolCall { id: tc.id.clone(), name: tc.name.clone(), arguments: tc.arguments.clone(), thought_signature: tc.thought_signature.clone() })
                        .collect(),
                ),
                tool_call_id: None,
                images: Vec::new(),
                cache_boundary: None,
            });

            // If the model streamed preamble text before deciding to
            // call tools, seal it as a narration segment: the UI moves
            // it into the Thoughts timeline and starts a fresh bubble
            // for whatever comes next, instead of letting it vanish
            // when the final answer replaces the streamed text.
            if !resp.content.trim().is_empty() {
                emit_phase(&self.shared.config.progress, TurnPhase::new("segment_end"));
            }

            let thought = resp.thought.clone().unwrap_or_default();
            // Real phases: one per tool the model actually requested, emitted
            // just before execution. Web-research tools read as `searching`.
            // The detail carries a short argument summary ("web_search ·
            // rust 1.92 release") so the UI shows HOW the tool is being
            // used, not just its name.
            for tc in &resp.tool_calls {
                let phase = if is_search_tool(&tc.name) { "searching" } else { "tool_call" };
                let detail = match summarize_tool_args(&tc.arguments) {
                    Some(summary) => format!("{} \u{b7} {}", tc.name, summary),
                    None => tc.name.clone(),
                };
                emit_phase(
                    &self.shared.config.progress,
                    TurnPhase::with_detail(phase, &detail),
                );
            }
            // The batch starts now: it gets a full no-progress
            // window from here, and the watchdog activity names the
            // tools it would die in.
            watchdog.note(&format!(
                "tool_call:{}",
                resp.tool_calls
                    .iter()
                    .map(|c| c.name.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            ));
            let outcomes = match await_supervised(
                execute_calls(&self.shared, &resp.tool_calls),
                &watchdog,
                &*park_check,
            )
            .await
            {
                StepOutcome::Done(outcomes) => outcomes,
                StepOutcome::WatchdogCut(cut) => {
                    // A tool in this batch never returned (H1's
                    // disease). The batch future is dropped — the
                    // in-flight calls are aborted — and every call
                    // in the batch is recorded with a cut
                    // observation instead: the transcript stays
                    // paired (one tool message per call) and the
                    // turn resolves visibly below instead of
                    // hanging. Results of any calls that did finish
                    // inside the batch are discarded with it; the
                    // observation says exactly that.
                    let desc = cut.describe();
                    emit_phase(
                        &self.shared.config.progress,
                        TurnPhase::with_detail("watchdog_cut", &desc),
                    );
                    stop_reason = cut.stop_reason().to_string();
                    wd_cut = Some(cut);
                    resp.tool_calls
                        .iter()
                        .map(|pc| {
                            (
                                ToolCall {
                                    id: pc.id.clone(),
                                    name: pc.name.clone(),
                                    arguments: pc.arguments.clone(),
                                    thought_signature: pc.thought_signature.clone(),
                                },
                                format!(
                                    "Error: tool '{}' was cut by the turn watchdog ({desc}) before it completed; its result, if any, was discarded.",
                                    pc.name
                                ),
                                true,
                                // Q4 F5: no duration — the cut
                                // aborted the batch future, so the
                                // calls' runtimes are unknowable.
                                None,
                            )
                        })
                        .collect()
                }
            };
            // The batch landed (or was cut): progress either way —
            // the turn now moves on with what it has.
            watchdog.note("reasoning");
            // Real phase: each tool's result just landed (success or failure).
            for (call, _observation, is_error, _duration) in &outcomes {
                let detail = if *is_error {
                    format!("{}:error", call.name)
                } else {
                    call.name.clone()
                };
                emit_phase(
                    &self.shared.config.progress,
                    TurnPhase::with_detail("tool_result", &detail),
                );
            }

            let sig: Vec<(String, Value)> = resp
                .tool_calls
                .iter()
                .map(|tc| (tc.name.clone(), tc.arguments.clone()))
                .collect();
            let mut turn_observations: Vec<String> = Vec::with_capacity(outcomes.len());
            // Plan gate (P3): did THIS batch publish a plan? Set
            // inside the recording loop below; the park check runs
            // once the whole batch is recorded.
            let mut plan_published_this_batch = false;

            // Loop guard: snapshot the deliverable's content digest
            // before this batch is recorded — a change across the
            // batch is one of the P1 progress sources (DESIGN §9.7)
            // that dispatch itself cannot see.
            let deliverable_digest_before = deliverable_last_write
                .as_ref()
                .map(|(path, content)| (path.clone(), loop_guard::digest(content)));

            // Recording stays strictly sequential in the original
            // tool_calls order, however the calls were executed.
            for (call, mut observation, _is_error, duration) in outcomes {
                // Poll damping (finding N2): a parent polling the
                // SAME still-running background job back-to-back
                // gets the compact "still running, nothing new"
                // observation from the second poll on — the full
                // payload was already shown and has not changed.
                // Any other call (or the job finishing) resets the
                // streak, and a finished job's full outcome always
                // passes through untouched.
                if is_subagent_poll(&call.name) {
                    let id = call
                        .arguments
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if !id.is_empty()
                        && observation_job_status(&observation).as_deref() == Some("running")
                    {
                        let streak = match &last_poll {
                            Some((prev, n)) if *prev == id => n + 1,
                            _ => 1,
                        };
                        if streak >= 2 {
                            observation = still_running_compact_observation(&id);
                        }
                        last_poll = Some((id, streak));
                    } else {
                        last_poll = None;
                    }
                } else {
                    last_poll = None;
                }
                // Transcript tracking (finding N3): remember whether
                // this turn ever obtained caption cues — the finish
                // gate below judges the final answer against it.
                if call.name == "youtube_transcript" {
                    transcript_calls += 1;
                    if !_is_error && observation_has_cues(&observation) {
                        transcript_got_cues = true;
                    }
                }
                // Source ledger (finding F2): every tool result
                // passes through here — record what this call
                // actually opened, so the finalize-time integrity
                // gate can judge the answer's citations against it.
                source_ledger.record(&call, &observation, _is_error);
                // Goal evidence (P4): the same recording point
                // feeds the completion-claim tracker.
                goal_evidence.record(&call, &observation, _is_error);
                // Plan gate (P3): a successfully published plan in
                // this batch arms the park check below.
                if call.name == "update_plan" && !_is_error {
                    plan_published_this_batch = true;
                }
                if let Some(file) = &deliverable {
                    if call.name == "file_write"
                        && !_is_error
                        && write_targets_file(&call.arguments, file)
                    {
                        // The LAST write governs the guard state: a
                        // later write can finalize a draft — or
                        // regress a final file back to a stub (N1).
                        let path = call
                            .arguments
                            .get("path")
                            .and_then(Value::as_str)
                            .unwrap_or(file.as_str())
                            .to_string();
                        let content = call
                            .arguments
                            .get("content")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        deliverable_last_write = Some((path, content));
                    }
                }
                turn_observations.push(observation.clone());
                trace.push(ReactStep {
                    thought: thought.clone(),
                    action: Some(call.clone()),
                    observation: Some(observation.clone()),
                });
                self.trajectory.record_step_with_duration(
                    thought.clone(),
                    Some(call.name.clone()),
                    Some(call.arguments.clone()),
                    Some(observation.clone()),
                    duration.map(|d| d.as_millis() as u64),
                );
                // Only the model's copy is capped (see
                // `cap_tool_result`): the trace, trajectory, source
                // ledger and goal-evidence tracker above all keep
                // the full observation.
                self.messages
                    .push(Message::tool(&call.id, &cap_tool_result(&observation)));
            }

            // Watchdog cut (BITE 1): the batch just recorded was
            // the cut one — the turn ends here with the cut notice
            // composed at the end of the turn; it does not continue
            // to another model step and does not pass through the
            // smart-exit guard (the cut already named the outcome).
            if wd_cut.is_some() {
                broke = true;
                break;
            }

            // --- plan-approval gate (P3, opt-in per bot, default
            // OFF) ------------------------------------------------
            // This batch published a plan and the owner enabled
            // the gate for this bot: park until the owner approves,
            // edits, or declines it. `plan_gate_decision` returns
            // None when the gate does not apply (off, no bot
            // context, subagent child, single-step plan) — the
            // turn then continues exactly as it always has.
            if plan_published_this_batch
                && !plan_gate_parked
                && self.shared.subagent_depth == 0
            {
                plan_gate_parked = true;
                match plan_gate_decision(&self.shared, &watchdog, &*park_check).await {
                    Some(PlanGateOutcome::Proceed) => {
                        self.messages.push(Message::user(PLAN_GATE_APPROVED_NOTE));
                    }
                    Some(PlanGateOutcome::ProceedEdited) => {
                        self.messages.push(Message::user(PLAN_GATE_EDITED_NOTE));
                    }
                    Some(PlanGateOutcome::Declined(note)) => {
                        // The plan must NOT execute: end the turn
                        // with one tool-less call so the bot
                        // confirms in character, or the fixed
                        // fallback line when that call yields
                        // nothing. No further tool batch runs.
                        self.messages.push(Message::user(&note));
                        watchdog.note("writing");
                        let text = match await_supervised(
                            crate::harness::cancel::await_cancellable(
                                self.shared.llm.stream_with_tools(
                                    &self.messages,
                                    &[],
                                    self.shared.config.progress.as_ref(),
                                ),
                            ),
                            &watchdog,
                            &*park_check,
                        )
                        .await
                        {
                            StepOutcome::Done(Some(Ok(resp))) => {
                                if let Some(usage) = &resp.usage {
                                    self.ledger.record_usage(usage);
                                }
                                resp.content.trim().to_string()
                            }
                            _ => String::new(),
                        };
                        final_text = if text.is_empty() {
                            PLAN_GATE_DECLINED_FALLBACK.to_string()
                        } else {
                            text
                        };
                        broke = true;
                        break;
                    }
                    Some(PlanGateOutcome::Cancelled) => {
                        // The owner's Stop landed during the park:
                        // the ordinary cancelled outcome.
                        final_text = trace
                            .last()
                            .and_then(|s| s.observation.clone())
                            .unwrap_or_default();
                        stop_reason = "cancelled".to_string();
                        broke = true;
                        break;
                    }
                    None => {}
                }
            }

            // --- loop guard evaluation (P1 + P3) ----------------------
            // The batch just landed: streaks that crossed their
            // soft thresholds become NOTE decisions, a no-progress
            // streak at the ceiling a STOP decision. In shadow mode
            // these are only written to `loop_guard/shadow.jsonl`
            // and the TurnController below still holds stopping
            // authority. In active mode the decisions are enforced
            // here: NOTE texts join the conversation as system
            // notes (the same channel the plan gate and the draft
            // nudge use), and a STOP — parked by a dispatch-time
            // verdict in this batch, or the no-progress ceiling
            // reached by it — ends the turn through the truthful-
            // abort pass below, with `early_exit:loop_guard:<signal>`
            // (DESIGN §9.3). Runs regardless of `smart_exit`:
            // observing is not exiting.
            if self.shared.config.loop_guard_mode.is_on() {
                let deliverable_digest_after = deliverable_last_write
                    .as_ref()
                    .map(|(path, content)| (path.clone(), loop_guard::digest(content)));
                let evaluation = lock_guard(&self.shared).evaluate_after_batch(
                    &guard_bot_id(&self.shared),
                    deliverable_digest_after != deliverable_digest_before,
                );
                emit_guard_events(evaluation.events);
                if let Some(signal) = evaluation.stop {
                    // Guard STOP: like the smart-exit stop below,
                    // the last observation is only a placeholder —
                    // the truthful-abort pass replaces it with the
                    // explicit incomplete-task reply and flags the
                    // turn unsuccessful.
                    final_text = trace
                        .last()
                        .and_then(|s| s.observation.clone())
                        .unwrap_or_default();
                    stop_reason = format!("early_exit:loop_guard:{}", signal.as_str());
                    broke = true;
                    break;
                }
                for note in evaluation.notes {
                    self.messages.push(Message::user(note));
                }
            }
            // ----------------------------------------------------------

            // --- smart early exit -------------------------------------
            if self.shared.config.smart_exit {
                self.controller.record_turn(&sig, &turn_observations);
                let (keep_going, reason) = self.controller.should_continue(&sig, &turn_observations);
                if !keep_going {
                    // Early stop: the guard killed a turn that was
                    // making no progress. The last observation is
                    // kept here only as a placeholder — the
                    // end-of-turn truthful-abort pass below replaces
                    // it with an explicit incomplete-task reply and
                    // flags the turn unsuccessful.
                    final_text = trace.last().and_then(|s| s.observation.clone()).unwrap_or_default();
                    stop_reason = format!("early_exit:{reason}");
                    broke = true;
                    break;
                }
            }
            // ----------------------------------------------------------

            // Deliverable draft pressure: most of the step budget is
            // spent and the named file still holds no final content
            // — nudge ONCE to draft it now, from whatever the turn
            // has, rather than leaving the write to the turn's last
            // step.
            tool_steps += 1;
            if let Some(file) = &deliverable {
                if !deliverable_is_final(&deliverable_last_write)
                    && !draft_nudged
                    && tool_steps >= draft_threshold
                    && tool_steps < max_turns
                {
                    draft_nudged = true;
                    self.messages.push(Message::user(&deliverable_draft_nudge(file)));
                }
            }
        }

        if !broke {
            stop_reason = "max_turns".to_string();
            // Forced synthesis: instead of dumping the raw last tool
            // observation as the "answer", give the model ONE no-tools
            // call to write a real final reply from everything it
            // gathered. Only when that fails do we fall back to the
            // old dump-and-flag-error behaviour.
            let mut synthesized = false;
            let mut synthesis_cancelled = false;
            // Stop pressed before synthesis (e.g. during the final
            // tool batch): do not start a brand-new provider call —
            // return the cancelled outcome like a main-loop stop.
            if crate::harness::cancel::is_cancelled() {
                synthesis_cancelled = true;
            } else if !trace.is_empty() {
                // Plan gate, synthesis edition: the model is out of
                // tool turns, so "keep working" is off the table —
                // surface the open steps BEFORE the synthesis
                // instruction so the forced final answer must take
                // the disclosure path (name the unfinished steps and
                // why). The synthesized answer is then accepted
                // as-is; the gate never fires twice in one turn.
                if !plan_gate_fired {
                    if let Some(note) = plan_gate_note_for_turn(&self.shared) {
                        self.messages.push(Message::user(&note));
                    }
                }
                // Transcript grounding, synthesis edition (N3): no
                // bounce is possible once tool turns run out, so
                // when no transcript call this turn produced cues,
                // the no-timestamps rule rides along with the
                // synthesis instruction.
                if transcript_calls > 0 && !transcript_got_cues {
                    self.messages.push(Message::user(TRANSCRIPT_SYNTHESIS_NOTE));
                }
                // Research integrity, synthesis edition (F2): no
                // bounce is possible once tool turns run out, so
                // when the turn did web research but opened nothing
                // — or the deliverable file already on disk cites
                // sources never opened — the cite-only-what-was-
                // opened rule rides along with the synthesis call.
                let deliverable_violation = deliverable_last_write
                    .as_ref()
                    .and_then(|(_, content)| {
                        research_violation_for_text(content, &source_ledger)
                    });
                if (source_ledger.web_active && source_ledger.opened_is_empty())
                    || deliverable_violation.is_some()
                {
                    self.messages.push(Message::user(RESEARCH_SYNTHESIS_NOTE));
                }
                self.messages.push(Message::user(FINAL_SYNTHESIS_NUDGE));
                watchdog.note("writing");
                // Race the synthesis call against Stop exactly like
                // the main-loop call, and record its usage in the
                // ledger exactly like the main loop does — synthesis
                // spend must not be invisible to cost recording.
                // The watchdog supervises it too (BITE 1): a wedged
                // synthesis stream is cut like any other step.
                match await_supervised(
                    crate::harness::cancel::await_cancellable(
                        self.shared.llm.stream_with_tools(
                            &self.messages,
                            &[],
                            self.shared.config.progress.as_ref(),
                        ),
                    ),
                    &watchdog,
                    &*park_check,
                )
                .await
                {
                    StepOutcome::Done(Some(Ok(resp))) => {
                        if let Some(usage) = &resp.usage {
                            self.ledger.record_usage(usage);
                        }
                        let text = resp.content.trim().to_string();
                        if !text.is_empty() {
                            final_text = text;
                            synthesized = true;
                        }
                    }
                    StepOutcome::Done(Some(Err(_))) => {}
                    StepOutcome::Done(None) => {
                        synthesis_cancelled = true;
                    }
                    StepOutcome::WatchdogCut(cut) => {
                        emit_phase(
                            &self.shared.config.progress,
                            TurnPhase::with_detail("watchdog_cut", &cut.describe()),
                        );
                        stop_reason = cut.stop_reason().to_string();
                        wd_cut = Some(cut);
                    }
                }
                // Deliverable write-back (finding N1): on this path
                // the synthesis IS the turn's final report, but it
                // exists only as chat text. When the named
                // deliverable is missing entirely or holds only a
                // draft/placeholder, the harness writes the
                // synthesized text into the file itself — through
                // the ordinary file_write path, recorded as a trace
                // step — so the guard guarantees the report IN the
                // file, not just a file. A deliverable the model
                // already filled with final content is never
                // overwritten, and a failed write changes nothing
                // (the chat answer still stands).
                if synthesized {
                    if let Some(file) = &deliverable {
                        if !deliverable_is_final(&deliverable_last_write) {
                            let target = deliverable_last_write
                                .as_ref()
                                .map(|(path, _)| path.clone())
                                .unwrap_or_else(|| file.clone());
                            let parsed = ParsedToolCall {
                                id: "harness-deliverable-writeback".to_string(),
                                name: "file_write".to_string(),
                                arguments: serde_json::json!({
                                    "path": target,
                                    "content": final_text,
                                }),
                                args_error: None,
                                thought_signature: None,
                            };
                            let (call, observation, is_error, duration) =
                                execute_one(&self.shared, &parsed).await;
                            if !is_error {
                                trace.push(ReactStep {
                                    thought:
                                        "[harness] deliverable write-back of the forced synthesis"
                                            .to_string(),
                                    action: Some(call.clone()),
                                    observation: Some(observation.clone()),
                                });
                                self.trajectory.record_step_with_duration(
                                    "[harness] deliverable write-back".to_string(),
                                    Some(call.name.clone()),
                                    Some(call.arguments.clone()),
                                    Some(observation),
                                    duration.map(|d| d.as_millis() as u64),
                                );
                            }
                        }
                    }
                }
            }
            if wd_cut.is_some() {
                // Watchdog cut during synthesis (BITE 1): the cut
                // notice composed below is the answer; neither the
                // cancelled nor the max_turns fallback may mask it.
            } else if synthesis_cancelled {
                // Cancelled outcome, mirroring a main-loop stop:
                // no error, no synthesized answer — the trace's
                // last observation stands as the answer.
                stop_reason = "cancelled".to_string();
                final_text =
                    trace.last().and_then(|s| s.observation.clone()).unwrap_or_default();
            } else if !synthesized {
                error = Some(format!("Reached max_turns={max_turns} without a final answer."));
                final_text =
                    trace.last().and_then(|s| s.observation.clone()).unwrap_or_default();
            }
        }

        // Truthful abort: a turn stopped by the smart-exit guard,
        // the token budget, or the step budget WITHOUT a synthesized
        // final answer did not finish its task — it must not read as
        // success in the reply or in the digest (`success` below is
        // `error.is_none()`, and the wiring digest inherits it).
        // The model never wrote a final answer on these paths; the
        // "answer" would otherwise be the raw last tool observation.
        // A `max_turns` turn whose synthesis DID produce an answer
        // (error stays `None`) keeps that answer — it was written
        // under the plan-gate disclosure note. `cancelled` is the
        // user's own stop and keeps its existing semantics.
        let aborted_without_answer = stop_reason.starts_with("early_exit:")
            || stop_reason == "budget_exhausted"
            || (stop_reason == "max_turns" && error.is_some());
        if aborted_without_answer {
            if error.is_none() {
                error = Some(format!(
                    "Turn stopped early ({stop_reason}) before the task completed."
                ));
            }
            final_text = truthful_abort_reply(&stop_reason, prompt, &self.shared);
        }

        // Watchdog cut (BITE 1): the turn's visible outcome is the
        // cut notice — what phase/tool it died in, the steps it
        // completed, the plan steps still open — and the turn is
        // unsuccessful, like the other truthful aborts. The
        // stop_reason was set at the cut site ("watchdog:…") and is
        // deliberately outside `aborted_without_answer` above: the
        // cut reply is composed here, not by the abort pass.
        if let Some(cut) = &wd_cut {
            if error.is_none() {
                error = Some(format!("Turn cut by watchdog: {}", cut.describe()));
            }
            final_text = watchdog_cut_reply(cut, &trace, prompt, &self.shared);
        }

        // The Python loop appends a per-prompt summary to self.history; the
        // trajectory already carries every step, so nothing extra is needed.
        // Real phase: the turn is complete (the route's `done` SSE event follows).
        emit_phase(&self.shared.config.progress, TurnPhase::new("done"));
        // Restore the caller's progress sender, then seal + flush
        // the watchdog tap: `done` (and every phase before it) is
        // delivered to the caller's sink before this return, so a
        // consumer draining the sink at turn end sees the whole
        // ordered stream, terminal phase included.
        self.shared.config.progress = saved_progress;
        flush_tap(tap_flush).await;
        // Cancelled turn: drain the background jobs it spawned
        // (signal + bounded wait for their records to settle), so
        // no orphaned child is still writing in the bot's workspace
        // when this turn's digest seals. A NORMAL turn end
        // deliberately does not drain: a detached job outlives its
        // turn by design and stays reachable via the job tools.
        if stop_reason == "cancelled" || crate::harness::cancel::is_cancelled() {
            drain_spawned_jobs(&self.shared).await;
        }
        // Loop guard (P1): close the shadow record for this turn —
        // how the turn actually ended, against the decisions the
        // guard logged while it ran (DESIGN §Lớp 4.1). Emits
        // nothing when the guard stayed silent.
        if self.shared.config.loop_guard_mode.is_on() {
            let events = lock_guard(&self.shared)
                .finish_turn(&guard_bot_id(&self.shared), &stop_reason);
            emit_guard_events(events);
        }
        Ok(TurnResult {
            success: error.is_none(),
            final_answer: if final_text.is_empty() && stop_reason != "cancelled" {
                "No response.".to_string()
            } else {
                final_text
            },
            steps: trace,
            input_tokens: self.ledger.input_tokens,
            output_tokens: self.ledger.output_tokens,
            stop_reason,
            error,
        })
    }

    /// Execute a single tool programmatically (no model involved).
    /// Mirrors `ReActLoop.step(action=...)`.
    pub async fn run_single_tool(&mut self, thought: &str, call: ToolCall) -> ReactStep {
        let parsed = ParsedToolCall {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
            args_error: None,
            thought_signature: call.thought_signature.clone(),
        };
        let (call, observation, _is_error, duration) =
            execute_one(&self.shared, &parsed).await;
        let step = ReactStep {
            thought: thought.to_string(),
            action: Some(call.clone()),
            observation: Some(observation.clone()),
        };
        self.trajectory.record_step_with_duration(
            thought,
            Some(call.name.clone()),
            Some(call.arguments.clone()),
            Some(observation),
            duration.map(|d| d.as_millis() as u64),
        );
        step
    }
}

/// Render a caught panic payload as readable text: `&str` / `String`
/// payloads keep their message, anything else gets a generic note.
fn panic_payload_text(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// Execute one parsed call with panic isolation: a panicking tool —
/// or a panic inside the intercepted `spawn_subagent` / `run_council`
/// paths, which flow through here — becomes an error observation for
/// THAT call, honouring the contract in `harness/types.rs` ("No
/// panics cross a harness boundary"). This is the single choke point
/// for the sequential path, the parallel path (each spawned task),
/// and `run_single_tool`, so wrapping here covers all of them.
async fn execute_one(
    shared: &Shared,
    parsed: &ParsedToolCall,
) -> (ToolCall, String, bool, Option<std::time::Duration>) {
    // Q4 F5: the tool call's wall-clock duration rides along so the
    // trajectory can record it and the digest can report each
    // browser action's duration_ms. The clock covers the tool
    // execution proper (execute_one_inner + panic handling), not
    // the shield redaction / guard bookkeeping below it.
    let started = std::time::Instant::now();
    let call = ToolCall {
        id: parsed.id.clone(),
        name: parsed.name.clone(),
        arguments: parsed.arguments.clone(),
        thought_signature: parsed.thought_signature.clone(),
    };
    let name = parsed.name.clone();
    let outcome = match std::panic::AssertUnwindSafe(execute_one_inner(shared, parsed))
        .catch_unwind()
        .await
    {
        Ok(outcome) => outcome,
        Err(payload) => (
            call,
            format!(
                "Error: tool '{name}' panicked: {}",
                panic_payload_text(payload)
            ),
            true,
        ),
    };
    let duration = Some(started.elapsed());
    // Secret-egress GĐ1 ingress (audit I1): EVERY result that flows
    // to the conversation passes the known-value shield here, before
    // the caller inserts it as the tool message. This wrapper is the
    // single choke point for the sequential path, the parallel path
    // and `run_single_tool`, and `execute_one_inner` is the only
    // producer — so shell output, file reads, browser snapshots,
    // http/web results, MCP results and the intercepted
    // subagent/council reports are all covered, and the subagent
    // sub-loop (which reuses this same function via `execute_calls`)
    // inherits the redaction for its own tool results. The marker
    // (`[REDACTED:<store>]`) is itself the note to the model that a
    // secret was withheld. Benign output passes through
    // byte-identical (redact is a no-op without a hit).
    let outcome = (
        outcome.0,
        crate::security::shield().redact(&outcome.1).0,
        outcome.2,
        duration,
    );
    // Policy post-execution seam: `execute_one` is the single choke
    // point for the sequential path, the parallel path and
    // `run_single_tool`, so annotating here covers every surface
    // that records an observation. The policy only annotates calls
    // it released in `check` (its own bookkeeping decides); every
    // other call passes through unchanged.
    let outcome = match &shared.policy {
        Some(policy) => (
            outcome.0.clone(),
            policy.after_execution(&outcome.0, outcome.1).await,
            outcome.2,
            outcome.3,
        ),
        None => outcome,
    };
    // Loop guard (P1): record the result the model will actually
    // see — post-redaction, panic outcomes included — against the
    // fingerprint registered at dispatch. Detection bookkeeping
    // only; decisions are taken after the batch in the loop.
    if shared.config.loop_guard_mode.is_on() {
        lock_guard(shared).record_result(&parsed.id, &outcome.1, outcome.2);
    }
    // Outcome recording for the plan card: a top-level tool failure
    // is noted on the plan step that was in progress when it happened
    // (see `tools::plan::note_step_failure`), so a step whose search
    // or fetch failed carries that fact — live, and as its settled
    // outcome if the turn ends without the model resolving it —
    // instead of looking indistinguishable from a success.
    // Subagent-internal calls are exempt (only the sub-turn's own
    // verdict, this level's spawn call, speaks for the parent's
    // step), update_plan itself is exempt (its failure concerns the
    // plan record, not the step's work), and a cancellation is not a
    // failure.
    if outcome.2
        && shared.subagent_depth == 0
        && parsed.name != "update_plan"
        && !outcome.1.contains("turn was cancelled")
    {
        crate::tools::plan::note_step_failure(&parsed.name, &outcome.1);
    }
    outcome
}

/// Execute one parsed call: malformed-args and unknown-tool cases never reach
/// a tool; the policy verdict maps to the Python `_refusal` error strings.
async fn execute_one_inner(shared: &Shared, parsed: &ParsedToolCall) -> (ToolCall, String, bool) {
    let call = ToolCall {
        id: parsed.id.clone(),
        name: parsed.name.clone(),
        arguments: parsed.arguments.clone(),
        thought_signature: parsed.thought_signature.clone(),
    };
    // Loop guard (P1 + P3, DESIGN §9.2): pre-run check-and-record
    // on the shared dispatch path — every surface (chat, subagent,
    // council worker, single-tool) flows through here. In shadow
    // mode this only records the call's fingerprint occurrence
    // and logs the ladder rungs a re-dispatched fingerprint has
    // reached; it never blocks the call. In active mode the
    // verdict is enforced: a REFUSE / STOP rung means the call
    // does NOT run — the model receives the guard's refusal as
    // the call's observation (a STOP additionally ends the turn
    // at the post-batch evaluation point, via the signal the
    // guard parked). The refusal is produced here, before every
    // other dispatch outcome, because the call never happened.
    if shared.config.loop_guard_mode.is_on() {
        let check = lock_guard(shared).check_dispatch(
            &guard_bot_id(shared),
            &parsed.id,
            &parsed.name,
            &parsed.arguments,
            &crate::security::shield(),
        );
        emit_guard_events(check.events);
        match check.verdict {
            loop_guard::DispatchVerdict::Proceed => {}
            loop_guard::DispatchVerdict::Refuse { signal } => {
                return (
                    call,
                    loop_guard::refusal_text(signal, &parsed.name, false),
                    true,
                );
            }
            loop_guard::DispatchVerdict::Stop { signal } => {
                return (
                    call,
                    loop_guard::refusal_text(signal, &parsed.name, true),
                    true,
                );
            }
        }
    }
    if let Some(args_error) = &parsed.args_error {
        guard_mark_dispatch_error(shared, &parsed.id);
        return (
            call,
            format!(
                "Error: tool '{}' was called with malformed JSON arguments ({}). Retry with valid JSON.",
                parsed.name, args_error
            ),
            true,
        );
    }
    // `spawn_subagent` is intercepted here — not dispatched to the registry —
    // because running a sub-turn needs the harness pieces (LLM client, tool
    // executor, schemas) that a plain `Tool` never gets. The registry copy
    // exists only for schema discovery and refuses direct dispatch honestly.
    if parsed.name == subagent::TOOL_NAME {
        // Secret-egress GĐ1 (audit E12): this intercept runs BEFORE
        // policy.check, so the broker never sees subagent prompts —
        // scan them here (see `spawn_prompt_block`).
        if let Some(msg) = spawn_prompt_block(&parsed.name, &parsed.arguments) {
            return (call, format!("Error: {msg}"), true);
        }
        return execute_subagent(shared, parsed).await;
    }
    // `run_council` is intercepted for the same reason: the engine
    // drives subagent turns and needs the harness pieces.
    if parsed.name == council::TOOL_NAME {
        if let Some(msg) = spawn_prompt_block(&parsed.name, &parsed.arguments) {
            return (call, format!("Error: {msg}"), true);
        }
        return execute_council(shared, parsed).await;
    }
    if !shared.tool_schemas.iter().any(|s| s.name == parsed.name) {
        guard_mark_dispatch_error(shared, &parsed.id);
        return (call, format!("Error: Tool '{}' not found", parsed.name), true);
    }
    if let Some(policy) = &shared.policy {
        if let Err(reason) = policy.check(&call).await {
            guard_mark_dispatch_error(shared, &parsed.id);
            return (call, format!("Error: {reason}"), true);
        }
    }
    // Deferred tool loading (ToolDeck): when the deck serves this
    // turn (no legacy selector installed, list over the threshold),
    // `search_tools` is answered by the deck over THIS loop's scoped
    // catalog — builtins, connectors and MCP alike, restricted to
    // what this bot actually owns — instead of the registry's
    // builtin-only snapshot. The intercept sits AFTER the policy
    // check, so the broker verdict on the search call itself is
    // unchanged, and any tool the search surfaces still faces the
    // broker when actually called. The result flows back through
    // `execute_one`, so the secret shield redacts it like any other.
    if parsed.name == crate::tools::discovery::TOOL_NAME
        && shared.selector.is_none()
        && shared.deck.enabled()
    {
        let (output, is_error) =
            shared.deck.execute_search(&shared.tool_schemas, &parsed.arguments);
        return (call, output, is_error);
    }
    // In-flight dedupe (parallel-chat §2.6): a sibling turn of
    // this bot may be running the IDENTICAL call right now. Reads
    // wait and share the leader's result; writes are not run a
    // second time. This turn's own identical in-flight call (its
    // parallel batch) is untouched — the loop-guard ladder above
    // is what judges a turn's own repetitions.
    let dedupe_owner = crate::server::turn_pool::current_turn_id()
        .unwrap_or_else(|| format!("loop-{:p}", shared));
    loop {
        match loop_guard::inflight_registry().begin(
            &guard_bot_id(shared),
            &dedupe_owner,
            &parsed.name,
            &parsed.arguments,
            &crate::security::shield(),
        ) {
            loop_guard::InflightBegin::OwnCall => {
                return match shared.tools.execute(&call).await {
                    Ok(result) => (call, result.output, result.is_error),
                    Err(e) => {
                        (call, format!("Error executing '{}': {e}", parsed.name), true)
                    }
                };
            }
            loop_guard::InflightBegin::DuplicateWrite => {
                return (
                    call,
                    format!(
                        "Note: an identical '{}' call is already being executed by \
                         another turn of this bot — it was NOT run a second time. \
                         Check the current state (or wait for that turn to finish) \
                         before deciding whether it still needs doing.",
                        parsed.name
                    ),
                    false,
                );
            }
            loop_guard::InflightBegin::Wait(slot) => match slot.wait().await {
                Some(shared_result) => return (call, shared_result.0, shared_result.1),
                // The leader vanished without a result: retry as
                // this turn's own call.
                None => continue,
            },
            loop_guard::InflightBegin::Leader(leader) => {
                let outcome = match shared.tools.execute(&call).await {
                    Ok(result) => (call.clone(), result.output, result.is_error),
                    Err(e) => (
                        call.clone(),
                        format!("Error executing '{}': {e}", parsed.name),
                        true,
                    ),
                };
                leader.complete((outcome.1.clone(), outcome.2));
                return outcome;
            }
        }
    }
}

/// Secret-egress GĐ1 (audit E12): scan a `spawn_subagent` /
/// `run_council` call's serialized arguments (`task`/`context`, resp.
/// `goal`/`tasks`) for a known secret. These tools are intercepted
/// before `policy.check`, so without this scan a secret in the
/// prompt would be forwarded into sub-turns (and, for group
/// councils, into OTHER bots' contexts) unexamined. On a hit the
/// spawn is refused with an error naming only the store class, and
/// the interception is audited. Returns the refusal message.
fn spawn_prompt_block(tool_name: &str, args: &Value) -> Option<String> {
    let store = spawn_prompt_hit(args, &crate::security::shield())?;
    crate::security::secret_shield::record_secret_egress(tool_name, "", "", store);
    Some(format!(
        "blocked: the {tool_name} prompt contains a known {} secret (secret_egress); \
         the call was not started. Dias's stored secrets are never forwarded into sub-turns.",
        store.label()
    ))
}

/// Pure scan half of [`spawn_prompt_block`] (fixture-testable).
fn spawn_prompt_hit(
    args: &Value,
    shield: &crate::security::SecretShield,
) -> Option<crate::security::StoreClass> {
    shield.first_hit(&args.to_string())
}

/// Run a `spawn_subagent` call: validate, then drive a fresh ReAct turn with
/// isolated context.
///
/// The subagent sees ONLY `task` + `context` (+ the optional
/// `deliverable`) — a brand-new message list, its own system prompt,
/// and an isolated session id. The parent's history, tool results, and
/// system prompt never cross over. Only the structured result
/// contract returns; every intermediate step stays inside the
/// subagent's context.
///
/// With `background: true` the validated run is detached into a job
/// (see [`spawn_subagent_background`]) and the call returns the job
/// handle immediately instead of the summary.
/// Boxed future: breaks the async-recursion type cycle
/// (`execute_one` → `execute_subagent` → `ReActLoop::run_turn` →
/// `execute_calls` → `execute_one`). The `dyn` indirection means the
/// compiler never has to fully expand the recursive opaque type.
fn execute_subagent<'a>(
    shared: &'a Shared,
    parsed: &'a ParsedToolCall,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = (ToolCall, String, bool)> + Send + 'a>> {
    Box::pin(async move {
        let call = ToolCall {
            id: parsed.id.clone(),
            name: parsed.name.clone(),
            arguments: parsed.arguments.clone(),
            thought_signature: parsed.thought_signature.clone(),
        };
        let fail = |msg: String| (call.clone(), format!("Error: {msg}"), true);

        let task = match parsed.arguments.get("task").and_then(Value::as_str) {
            Some(t) => t.to_string(),
            None => {
                return fail(
                    "spawn_subagent requires a 'task' string argument describing the subtask.".to_string(),
                )
            }
        };
        let context_raw = parsed
            .arguments
            .get("context")
            .and_then(Value::as_str)
            .unwrap_or("");

        let deliverable = parsed
            .arguments
            .get("deliverable")
            .and_then(Value::as_str)
            .and_then(subagent::normalize_deliverable);

        let background = parsed
            .arguments
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        // Validation (depth cap included) runs synchronously in both
        // modes: a bad request fails the call itself instead of
        // quietly becoming a failed job nobody polls.
        let context = match subagent::validate_subagent_request(shared.subagent_depth, &task, context_raw) {
            Ok(c) => c,
            Err(reason) => return fail(reason),
        };

        // D-5 fan-out budget: blocking fan-out and background jobs
        // share one per-bot semaphore, acquired HERE — the single
        // choke point every spawn (any surface, any depth) passes
        // through. Over the cap the spawn queues briefly, then
        // refuses with an instruction the model can act on; a spawn
        // is never silently dropped. No deadlock: queueing is
        // bounded and cancellation-aware, so a child whose
        // grandchild cannot get a slot just receives the refusal
        // and does the remaining work itself.
        let budget_key = child_budget_key(shared);
        let Some(slot) =
            subagent::acquire_child_slot(&budget_key, subagent::CHILD_SLOT_WAIT).await
        else {
            return fail(format!(
                "{} subagents are already running for this bot (the per-bot cap, \
                 blocking + background combined). Do not queue more spawns: wait \
                 for one to finish (subagent_list shows them) or cancel one with \
                 subagent_cancel, then retry — or do the remaining work yourself.",
                subagent::MAX_CONCURRENT_CHILDREN_PER_BOT
            ));
        };

        if background {
            return spawn_subagent_background(shared, &call, &task, &context, deliverable, slot);
        }

        let outcome = run_subagent_turn(
            shared,
            &task,
            &context,
            deliverable.as_deref(),
            BLOCKING_SUBAGENT_LIMITS,
        )
        .await;
        // Parent-facing rendering: an unconfirmed contract (partial /
        // unstructured) is banner-flagged as UNVERIFIED — the bare JSON
        // alone let a parent present a child's non-result as a checked
        // finding (capability exam Part B, B4). The stored contract
        // stays pure JSON; only this observation carries the banner.
        (call, subagent::observation_for_parent(&outcome.report_json), outcome.is_error)
    })
}

/// Execute one council unit of work (a worker task or a peer
/// review) as a REAL bot turn via the group DM executor (group
/// mode): the named member bot receives the text as a DM — its own
/// provider, model, memory and session — and its reply is mapped
/// onto the same closing-report contract subagents use, so packets,
/// mechanical gates and verdict parsing downstream work identically.
/// The DM path does not surface token usage, so the outcome carries
/// zero tokens and group-mode packets price at `null` rather than
/// inventing numbers (usage is ledgered per bot server-side).
async fn run_group_turn(
    dm_ctx: Option<&crate::groups::dm::DmContext>,
    bot_name: Option<&str>,
    task_text: &str,
    context: &str,
) -> subagent::SubTurnOutcome {
    let (Some(ctx), Some(name)) = (dm_ctx, bot_name) else {
        let report = subagent::build_subagent_report(
            "group council turn lost its DM context or assignee",
            false,
            false,
        );
        return subagent::SubTurnOutcome {
            report_json: report.to_wire(),
            is_error: true,
            ..Default::default()
        };
    };
    match ctx.executor.send_dm(ctx, name, task_text, context).await {
        Ok(reply) => {
            let report = subagent::build_subagent_report(&reply, true, false);
            let is_error = report.is_error();
            subagent::SubTurnOutcome {
                report_json: report.to_wire(),
                is_error,
                ..Default::default()
            }
        }
        Err(e) => {
            let report = subagent::build_subagent_report(&e, false, false);
            subagent::SubTurnOutcome {
                report_json: report.to_wire(),
                is_error: true,
                ..Default::default()
            }
        }
    }
}

/// Run a `run_council` call: validate the Lead's plan, resolve the
/// standard-list price for this turn's model, then drive the DAG —
/// parallel worker sub-turns for every ready task, the mechanical
/// gate on every packet, one retry for a mechanically failed task —
/// and hand the Lead back the council report rendered from the
/// persistent board. The engine is plain code: it never synthesizes
/// content, it schedules, gates, prices, and records.
///
/// Boxed future for the same async-recursion reason as
/// [`execute_subagent`].
fn execute_council<'a>(
    shared: &'a Shared,
    parsed: &'a ParsedToolCall,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = (ToolCall, String, bool)> + Send + 'a>> {
    Box::pin(async move {
        let call = ToolCall {
            id: parsed.id.clone(),
            name: parsed.name.clone(),
            arguments: parsed.arguments.clone(),
            thought_signature: parsed.thought_signature.clone(),
        };
        let fail = |msg: String| (call.clone(), format!("Error: {msg}"), true);

        // Councils are a Lead-level tool: a worker convening its own
        // council would multiply cost with no extra oversight.
        if shared.subagent_depth > 0 {
            return fail(
                "run_council cannot be called from inside a subagent — only the Lead (the top-level turn) may convene a council."
                    .to_string(),
            );
        }
        let goal = match parsed
            .arguments
            .get("goal")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(g) => g.to_string(),
            None => return fail("run_council requires a non-empty 'goal' string.".to_string()),
        };
        let tasks = match council::parse_tasks(&parsed.arguments) {
            Ok(t) => t,
            Err(e) => return fail(e),
        };
        if let Err(e) = council::validate_plan(&tasks) {
            return fail(e);
        }
        let budget_cap = parsed
            .arguments
            .get("max_cost_usd")
            .and_then(Value::as_f64)
            .filter(|v| *v > 0.0)
            .unwrap_or(council::DEFAULT_BUDGET_USD);
        let force = parsed
            .arguments
            .get("force")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        // Group mode: inside a group turn (a DM context is present),
        // the Lead may assign every task to a real member bot. Mixed
        // assignment is refused — a half-real council would present
        // subagent packets as if they were bot work.
        let dm_ctx = crate::groups::dm::DM_CONTEXT.try_with(|c| c.clone()).ok();
        let assigned = tasks.iter().filter(|t| t.bot.is_some()).count();
        let group_mode = if assigned == 0 {
            false
        } else if assigned < tasks.len() {
            return fail(
                "run_council: either assign EVERY task to a member bot ('bot' field — group council) or NONE (subagent council); mixed assignment is refused."
                    .to_string(),
            );
        } else {
            match &dm_ctx {
                Some(ctx) if ctx.group_id.is_some() => {
                    if tasks
                        .iter()
                        .any(|t| t.bot.as_deref() == Some(ctx.from_bot_name.as_str()))
                    {
                        return fail(format!(
                            "run_council: do not assign a task to yourself ('{}') — the Lead decomposes, arbitrates disputes and synthesizes; it does not execute.",
                            ctx.from_bot_name
                        ));
                    }
                    true
                }
                _ => {
                    return fail(
                        "run_council: tasks name member bots ('bot' field) but this turn is not inside a group — group councils can only be convened from a group turn. Drop the 'bot' fields for a subagent council."
                            .to_string(),
                    )
                }
            }
        };
        let reviewer_map = if group_mode {
            council::reviewer_assignment(&tasks)
        } else {
            std::collections::HashMap::new()
        };

        council::ensure_standard_pricing_file();
        let model = shared.llm.model_id();
        let (price_pair, price_source) = if group_mode {
            // Each member bot runs its own provider/model; there is
            // no single price for the run (see the board notes).
            (None, None)
        } else {
            match &model {
                Some(m) => match council::price_for_model(m).await {
                    Some((input, output, source)) => (Some((input, output)), Some(source)),
                    None => (None, None),
                },
                None => (None, None),
            }
        };
        let est = price_pair.map(|p| council::estimate_cost_usd(&tasks, p));
        if !group_mode {
            if let Err(e) = council::gate_check(&tasks, est, force) {
                return fail(e);
            }
        }

        let mut board = council::CouncilBoard::new(
            council::new_run_id(),
            shared.config.session_id.clone(),
            goal,
            tasks,
            budget_cap,
            if group_mode { None } else { model.clone() },
            price_source,
        );
        if group_mode {
            board.notes.push(
                "Group council: every task runs as a REAL turn of its named member bot (own provider, model, memory) via bot-to-bot DM; reviewers are the next distinct assignee bot in the circle."
                    .to_string(),
            );
            board.notes.push(
                "Group mode does not attribute USD per task on this board — each bot turn's usage is recorded per bot in the cost ledger (Settings -> Chi phi). The USD cap is not enforced here; runaway protection is structural (max 8 tasks, 1 mechanical retry, 1 revision, max 2 reviews per task)."
                    .to_string(),
            );
        } else if price_pair.is_none() {
            board.notes.push(
                "No standard price is known for this run's model — per-task token usage is recorded, USD spend is null, and the budget cap cannot be enforced."
                    .to_string(),
            );
        }
        if let Some(est_usd) = est {
            board.notes.push(format!(
                "Pre-run planning estimate: ${est_usd:.2} at standard list prices (the ledger below uses real turn usage)."
            ));
        }
        if let Err(e) = board.save() {
            board.notes.push(format!("board save failed: {e}"));
        }

        // Mechanical-gate retry notes, keyed by task id: a task whose
        // packet fails the gate once is re-run with the reason in its
        // brief; a second failure is terminal.
        let mut retry_notes: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        // Peer-review revision notes, keyed by task id: the issues a
        // reviewer cited when failing a task that gets its one
        // revision round.
        let mut revision_notes: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        let mut review_skip_noted = false;

        loop {
            // Propagate upstream failures to dependents.
            for id in board.blocked_ids() {
                if let Some(row) = board.row_mut(&id) {
                    row.status = council::ROW_SKIPPED_UPSTREAM.to_string();
                }
                board.notes.push(format!(
                    "Task '{id}' skipped: an upstream dependency did not deliver an accepted packet."
                ));
            }
            let ready = board.ready_ids();
            if ready.is_empty() {
                break;
            }
            if board.budget_state() == council::BudgetState::Exhausted {
                for id in &ready {
                    if let Some(row) = board.row_mut(&id) {
                        row.status = council::ROW_SKIPPED_BUDGET.to_string();
                    }
                }
                board.notes
                    .push("Budget cap reached — remaining tasks were not started.".to_string());
                let _ = board.save();
                continue;
            }

            // Build the worker specs from the board, then fan out.
            struct WorkerSpec {
                id: String,
                bot: Option<String>,
                task_text: String,
                context: String,
                deliverable: String,
            }
            let mut specs = Vec::with_capacity(ready.len());
            for id in &ready {
                let Some(row) = board.row(id) else { continue };
                let task = row.task.clone();
                let mut task_text = council::worker_task_text(&task);
                if let Some(note) = retry_notes.get(id) {
                    task_text.push_str(&format!(
                        "\n\nYour previous attempt failed the mechanical gate: {note} Fix that in this attempt."
                    ));
                }
                if let Some(issues) = revision_notes.get(id) {
                    let prev_summary = row
                        .packet
                        .as_ref()
                        .map(|p| p.summary.clone())
                        .unwrap_or_default();
                    task_text.push_str(&format!(
                        "\n\nA peer reviewer FAILED your previous attempt. Previous summary: {prev_summary}\nCited issues you must address:\n{}",
                        issues
                            .iter()
                            .map(|i| format!("- {i}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    ));
                }
                if group_mode {
                    task_text.push_str(council::GROUP_REPORT_DEMAND);
                }
                specs.push(WorkerSpec {
                    id: id.clone(),
                    bot: task.bot.clone(),
                    task_text,
                    context: council::worker_context(&board, &task),
                    deliverable: council::deliverable_text(&task),
                });
            }
            for spec in &specs {
                if let Some(row) = board.row_mut(&spec.id) {
                    row.status = council::ROW_RUNNING.to_string();
                    row.attempts += 1;
                }
            }
            let _ = board.save();

            let caps = CapturedContexts::capture();
            let mut set = tokio::task::JoinSet::new();
            for spec in specs {
                let shared_c = shared.clone();
                let caps_c = caps.clone();
                let dm_c = dm_ctx.clone();
                set.spawn(async move {
                    let outcome = caps_c
                        .scope_around(async move {
                            if group_mode {
                                run_group_turn(
                                    dm_c.as_ref(),
                                    spec.bot.as_deref(),
                                    &spec.task_text,
                                    &spec.context,
                                )
                                .await
                            } else {
                                run_subagent_turn(
                                    &shared_c,
                                    &spec.task_text,
                                    &spec.context,
                                    Some(&spec.deliverable),
                                    COUNCIL_SUBAGENT_LIMITS,
                                )
                                .await
                            }
                        })
                        .await;
                    (spec.id, outcome)
                });
            }
            while let Some(joined) = set.join_next().await {
                match joined {
                    Ok((id, outcome)) => {
                        let Some(task) = board.row(&id).map(|r| r.task.clone()) else {
                            continue;
                        };
                        let packet = council::packet_from_outcome(&task, &outcome, price_pair);
                        board.add_spend(packet.cost_usd);
                        let packet_status = packet.status.clone();
                        let attempts = board.row(&id).map(|r| r.attempts).unwrap_or(0);
                        if packet_status == council::ROW_FAILED && attempts < 2 {
                            // One mechanical retry with the reason.
                            let reason = if packet.errors.is_empty() {
                                "the closing report did not pass the council gates".to_string()
                            } else {
                                packet.errors.join("; ")
                            };
                            retry_notes.insert(id.clone(), reason);
                            if let Some(row) = board.row_mut(&id) {
                                row.status = council::ROW_PENDING.to_string();
                                row.packet = Some(packet);
                            }
                        } else if let Some(row) = board.row_mut(&id) {
                            row.status = packet_status;
                            row.packet = Some(packet);
                        }
                    }
                    Err(e) => {
                        board.notes.push(format!("a council worker task panicked: {e}"));
                    }
                }
                if board.budget_state() == council::BudgetState::Warned && !board.budget_warned {
                    board.budget_warned = true;
                    board.notes
                        .push("Budget warning: spend crossed 80% of the cap.".to_string());
                }
                let _ = board.save();
            }
            // A panicked worker never reports back; its row would sit
            // in `running` forever — close those rows out as failed.
            let stuck: Vec<String> = board
                .rows
                .iter()
                .filter(|r| r.status == council::ROW_RUNNING)
                .map(|r| r.task.id.clone())
                .collect();
            for id in stuck {
                if let Some(row) = board.row_mut(&id) {
                    row.status = council::ROW_FAILED.to_string();
                }
                board.notes.push(format!(
                    "Task '{id}' failed: its worker run ended without a report (panic)."
                ));
            }

            // Peer-review phase: a fresh isolated reviewer turn (it
            // never sees the worker's process, only the brief, the
            // criteria and the packet) judges each fresh accepted
            // packet. Pass → the packet is attested and downstream
            // tasks may treat it as a verified premise. Fail → ONE
            // revision round for the worker, then ONE re-review; a
            // second fail marks the task disputed and the Lead
            // arbitrates from the evidence. A reviewer that fails or
            // produces no verdict never counts as a pass.
            let reviewable: Vec<String> = board
                .rows
                .iter()
                .filter(|r| {
                    (r.status == council::ROW_COMPLETED || r.status == council::ROW_PARTIAL)
                        && r.task.review
                        && r.review_rounds < 2
                        && r.packet
                            .as_ref()
                            .map(|p| p.review.is_none())
                            .unwrap_or(false)
                })
                .map(|r| r.task.id.clone())
                .collect();
            if !reviewable.is_empty() {
                if board.budget_state() == council::BudgetState::Exhausted {
                    if !review_skip_noted {
                        review_skip_noted = true;
                        board.notes.push(
                            "Budget cap reached before peer review — the affected packets are delivered UNREVIEWED."
                                .to_string(),
                        );
                    }
                    let _ = board.save();
                } else {
                    // Group mode with a single distinct assignee:
                    // no peer exists to review — record those tasks
                    // as unreviewed right away instead of spawning.
                    if group_mode {
                        let no_peer: Vec<String> = reviewable
                            .iter()
                            .filter(|id| {
                                reviewer_map
                                    .get(*id)
                                    .map(|r| r.is_none())
                                    .unwrap_or(true)
                            })
                            .cloned()
                            .collect();
                        for id in &no_peer {
                            if let Some(row) = board.row_mut(id) {
                                if let Some(packet) = row.packet.as_mut() {
                                    packet.review = Some(council::ReviewRecord {
                                        verdict: "unavailable".to_string(),
                                        issues: Vec::new(),
                                        reviewer: None,
                                        input_tokens: 0,
                                        output_tokens: 0,
                                        cost_usd: None,
                                    });
                                }
                            }
                            board.notes.push(format!(
                                "Task '{id}' has no peer reviewer: every task in this council is assigned to a single bot — its packet is delivered unreviewed, NOT attested."
                            ));
                        }
                    }
                    struct ReviewSpec {
                        id: String,
                        reviewer_bot: Option<String>,
                        task_text: String,
                    }
                    let mut rspecs = Vec::with_capacity(reviewable.len());
                    for id in &reviewable {
                        let Some(row) = board.row(id) else { continue };
                        let Some(packet) = &row.packet else { continue };
                        if packet.review.is_some() {
                            continue; // settled above (no-peer group tasks)
                        }
                        let reviewer_bot = if group_mode {
                            reviewer_map.get(id).cloned().unwrap_or(None)
                        } else {
                            None
                        };
                        let mut task_text = council::reviewer_task_text(&row.task, packet);
                        if group_mode {
                            task_text.push_str(council::GROUP_REPORT_DEMAND);
                        }
                        rspecs.push(ReviewSpec {
                            id: id.clone(),
                            reviewer_bot,
                            task_text,
                        });
                    }
                    for spec in &rspecs {
                        if let Some(row) = board.row_mut(&spec.id) {
                            row.review_rounds += 1;
                        }
                    }
                    let _ = board.save();
                    let caps = CapturedContexts::capture();
                    let mut rset = tokio::task::JoinSet::new();
                    for spec in rspecs {
                        let shared_c = shared.clone();
                        let caps_c = caps.clone();
                        let dm_c = dm_ctx.clone();
                        rset.spawn(async move {
                            let reviewer_bot = spec.reviewer_bot.clone();
                            let outcome = caps_c
                                .scope_around(async move {
                                    if group_mode {
                                        run_group_turn(
                                            dm_c.as_ref(),
                                            spec.reviewer_bot.as_deref(),
                                            &spec.task_text,
                                            "",
                                        )
                                        .await
                                    } else {
                                        run_subagent_turn(
                                            &shared_c,
                                            &spec.task_text,
                                            "",
                                            None,
                                            COUNCIL_SUBAGENT_LIMITS,
                                        )
                                            .await
                                    }
                                })
                                .await;
                            (spec.id, outcome, reviewer_bot)
                        });
                    }
                    while let Some(joined) = rset.join_next().await {
                        let Ok((id, outcome, reviewer_bot)) = joined else {
                            continue;
                        };
                        let verdict = council::parse_review_verdict(&outcome.report_json);
                        let cost = price_pair.map(|p| {
                            council::turn_cost(outcome.input_tokens, outcome.output_tokens, p)
                        });
                        board.add_spend(cost);
                        let (verdict_str, issues): (String, Vec<String>) = match &verdict {
                            council::ReviewVerdict::Pass => ("pass".to_string(), Vec::new()),
                            council::ReviewVerdict::Fail(iss) => {
                                ("fail".to_string(), iss.clone())
                            }
                            council::ReviewVerdict::Unavailable => {
                                ("unavailable".to_string(), Vec::new())
                            }
                        };
                        let record = council::ReviewRecord {
                            verdict: verdict_str,
                            issues: issues.clone(),
                            reviewer: reviewer_bot,
                            input_tokens: outcome.input_tokens,
                            output_tokens: outcome.output_tokens,
                            cost_usd: cost,
                        };
                        match verdict {
                            council::ReviewVerdict::Pass => {
                                if let Some(row) = board.row_mut(&id) {
                                    if let Some(packet) = row.packet.as_mut() {
                                        packet.review = Some(record);
                                    }
                                    row.status = council::ROW_ATTESTED.to_string();
                                }
                            }
                            council::ReviewVerdict::Fail(_) => {
                                let can_revise =
                                    board.row(&id).map(|r| r.revisions < 1).unwrap_or(false);
                                if let Some(row) = board.row_mut(&id) {
                                    if let Some(packet) = row.packet.as_mut() {
                                        packet.review = Some(record);
                                    }
                                    if can_revise {
                                        row.revisions += 1;
                                        row.status = council::ROW_PENDING.to_string();
                                    } else {
                                        row.status = council::ROW_DISPUTED.to_string();
                                    }
                                }
                                if can_revise {
                                    revision_notes.insert(id.clone(), issues);
                                } else {
                                    board.notes.push(format!(
                                        "Task '{id}' is DISPUTED: peer review failed it again after its revision — the Lead arbitrates from the packet and the cited issues."
                                    ));
                                }
                            }
                            council::ReviewVerdict::Unavailable => {
                                if let Some(row) = board.row_mut(&id) {
                                    if let Some(packet) = row.packet.as_mut() {
                                        packet.review = Some(record);
                                    }
                                }
                                board.notes.push(format!(
                                    "Task '{id}' could not be peer-reviewed (reviewer unavailable) — its packet is delivered unreviewed, NOT attested."
                                ));
                            }
                        }
                        if board.budget_state() == council::BudgetState::Warned
                            && !board.budget_warned
                        {
                            board.budget_warned = true;
                            board.notes.push(
                                "Budget warning: spend crossed 80% of the cap.".to_string(),
                            );
                        }
                        let _ = board.save();
                    }
                }
            }
        }

        board.status = "completed".to_string();
        board.updated_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let _ = board.save();
        let report = council::render_report(&board);
        (call, report.to_string(), false)
    })
}

/// Run ONE isolated subagent turn and map its outcome to a
/// [`subagent::SubTurnOutcome`]: the result contract built by
/// [`subagent::build_subagent_report`],
/// serialized — never the subagent's raw final text. This is the
/// single routine behind both the blocking path and the
/// background-job path: fresh session id, small turn budget, the
/// subagent system prompt (NOT the parent's), no progress sink of its
/// own, and the shared 120s deadline.
/// The limits one child run lives under. Three presets exist on
/// purpose: blocking children keep the tight interactive leash,
/// background jobs get the longer one (D-2: detaching must mean
/// long work is welcome), and council legs keep the historical
/// behaviour exactly (their own packet discipline, no token
/// ceiling) — the subagent budget must not silently change council.
#[derive(Clone, Copy)]
struct SubagentLimits {
    timeout_secs: u64,
    max_turns: usize,
    token_budget: Option<u64>,
}

const BLOCKING_SUBAGENT_LIMITS: SubagentLimits = SubagentLimits {
    timeout_secs: subagent::SUBAGENT_TIMEOUT_SECS,
    max_turns: subagent::SUBAGENT_MAX_TURNS,
    token_budget: Some(subagent::SUBAGENT_TOKEN_BUDGET),
};

const BACKGROUND_SUBAGENT_LIMITS: SubagentLimits = SubagentLimits {
    timeout_secs: subagent::SUBAGENT_BG_TIMEOUT_SECS,
    max_turns: subagent::SUBAGENT_BG_MAX_TURNS,
    token_budget: Some(subagent::SUBAGENT_TOKEN_BUDGET),
};

const COUNCIL_SUBAGENT_LIMITS: SubagentLimits = SubagentLimits {
    timeout_secs: subagent::SUBAGENT_TIMEOUT_SECS,
    max_turns: subagent::SUBAGENT_MAX_TURNS,
    token_budget: None,
};

/// The fan-out budget key for a turn: the bot its broker policy
/// attributes it to. A child inherits its parent's policy, so
/// grandchildren draw from the SAME bot budget (D-5 is per bot,
/// not per turn).
fn child_budget_key(shared: &Shared) -> String {
    shared
        .policy
        .as_ref()
        .and_then(|p| p.bot_id())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "main".to_string())
}

/// The join key under which a turn's background jobs register for
/// the turn-cancel drain: the conversation's approval-ticket id
/// when the server minted one, else the raw session id.
fn spawn_parent_key(session_id: &str) -> String {
    crate::server::tickets::ticket_id_for_session(session_id)
        .unwrap_or_else(|| session_id.to_string())
}

/// Cancelled-turn cleanup: signal this turn's live background jobs
/// and wait (bounded) for them to settle, so no orphaned child is
/// still writing in the bot's workspace when the turn's digest
/// seals. Called only on cancel exits — a normal turn end leaves
/// detached jobs running by design.
async fn drain_spawned_jobs(shared: &Shared) {
    subagent::drain_jobs_for_session(
        &spawn_parent_key(&shared.config.session_id),
        std::time::Duration::from_secs(10),
    )
    .await;
}

async fn run_subagent_turn(
    shared: &Shared,
    task: &str,
    context: &str,
    deliverable: Option<&str>,
    limits: SubagentLimits,
) -> subagent::SubTurnOutcome {
    use std::time::Duration;

    // Fresh, isolated turn: new session id, small turn budget, the subagent
    // system prompt (NOT the parent's), and no progress sink — the
    // subagent runs silently, the parent only gets the summary.
    let mut sub_config = shared.config.clone();
    sub_config.session_id = subagent::subagent_session_id(&shared.config.session_id);
    sub_config.max_turns = limits.max_turns;
    sub_config.system_prompt = Some(subagent::subagent_system_prompt());
    sub_config.progress = None;
    // Never let token-budget state leak across: the parent's
    // REMAINING budget is not the child's. Instead the child gets
    // its own fresh ceiling from its limits (or none, for council
    // legs, whose runs historically went unbudgeted).
    sub_config.token_budget = limits.token_budget;

    // Hide the tool from the subagent's own schemas at max depth (defense
    // in depth — the validator above already refuses, this keeps the model
    // from even trying).
    let mut sub_schemas = shared.tool_schemas.clone();
    // Council is a Lead-level tool: a worker must never start one
    // (nested councils multiply cost with no extra oversight).
    sub_schemas.retain(|s| s.name != council::TOOL_NAME);
    if shared.subagent_depth + 1 >= subagent::MAX_SUBAGENT_DEPTH {
        sub_schemas.retain(|s| s.name != subagent::TOOL_NAME);
    }

    let mut sub_loop = ReActLoop::new(
        shared.llm.clone(),
        shared.tools.clone(),
        sub_config,
        sub_schemas,
    )
    .with_subagent_depth(shared.subagent_depth + 1);
    if let Some(selector) = &shared.selector {
        sub_loop = sub_loop.with_selector(selector.clone());
    }
    if let Some(policy) = &shared.policy {
        sub_loop = sub_loop.with_policy(policy.clone());
    }
    if let Some(park_check) = &shared.park_check {
        sub_loop = sub_loop.with_park_check(park_check.clone());
    }

    let context_block = if context.trim().is_empty() {
        String::new()
    } else {
        format!("\n\nBackground context:\n{context}")
    };
    let deliverable_block = match deliverable {
        Some(d) => format!(
            "\n\nDeliverable: {d}\nYour closing report's summary must address this deliverable."
        ),
        None => String::new(),
    };
    let prompt = format!("Task:\n{task}{context_block}{deliverable_block}");

    // Real phase for the Thoughts timeline: the parent is
    // delegating. The detail is the task DIGEST — bounded,
    // single-line, the same text the job store keeps — never the
    // raw brief: the whisper layer renders this detail live, so
    // it must be as safe as anything else shown while a turn runs.
    emit_phase(
        &shared.config.progress,
        TurnPhase::with_detail("subagent", &subagent::task_digest_of(task)),
    );
    let outcome = tokio::time::timeout(
        Duration::from_secs(limits.timeout_secs),
        sub_loop.run_turn(&prompt),
    )
    .await;

    let outcome = match outcome {
        Err(_) => {
            let report =
                subagent::build_subagent_report_timed("", false, true, limits.timeout_secs);
            subagent::SubTurnOutcome {
                report_json: report.to_wire(),
                is_error: report.is_error(),
                ..Default::default()
            }
        }
        Ok(Err(e)) => {
            let report =
                subagent::build_subagent_report(&format!("turn error: {e}"), false, false);
            subagent::SubTurnOutcome {
                report_json: report.to_wire(),
                is_error: report.is_error(),
                ..Default::default()
            }
        }
        Ok(Ok(turn)) => {
            // A child stopped by its token ceiling or by
            // cancellation did not FAIL: the run behaved as
            // designed and its contract must say partial + why,
            // not "failed". (On a budget cut the loop's
            // truthful-abort pass has already replaced the final
            // answer, so the child never wrote a report of its
            // own — build one from what survived, marked partial.)
            let budget_cut = turn.stop_reason == "budget_exhausted";
            let mut report = subagent::build_subagent_report_timed(
                &turn.final_answer,
                turn.success || budget_cut,
                false,
                limits.timeout_secs,
            );
            if budget_cut {
                if report.status != subagent::ReportStatus::Failed {
                    report.status = subagent::ReportStatus::Partial;
                }
                report.errors.insert(
                    0,
                    format!(
                        "token budget exhausted: this subagent stopped at its {}-token \
                         work ceiling (its fixed tool presentation is counted once, \
                         not per step) — the work reported above is partial",
                        subagent::SUBAGENT_TOKEN_BUDGET
                    ),
                );
            } else if turn.stop_reason == "cancelled" {
                if report.status == subagent::ReportStatus::Completed {
                    report.status = subagent::ReportStatus::Partial;
                }
                report.errors.insert(
                    0,
                    "subagent turn was cancelled before completion — treat the \
                     result as partial"
                        .to_string(),
                );
            }
            subagent::SubTurnOutcome {
                report_json: report.to_wire(),
                is_error: report.is_error() && !budget_cut,
                input_tokens: turn.input_tokens,
                output_tokens: turn.output_tokens,
            }
        }
    };
    // Finish phase on the PARENT's sink (the child's own sink is
    // None): how the delegation ended, in one line. For a
    // background job this fires from the detached task — it lands
    // only while the parent turn's tap is still open; the durable
    // record of a detached job is its job-store entry (BotPanel),
    // never this phase.
    emit_phase(
        &shared.config.progress,
        TurnPhase::with_detail("subagent_done", &subagent_outcome_line(&outcome)),
    );
    outcome
}

/// One-line outcome for the `subagent_done` phase detail: the
/// contract's status plus the first line of its summary,
/// hard-capped — a progress detail is a whisper, not a report.
fn subagent_outcome_line(outcome: &subagent::SubTurnOutcome) -> String {
    let parsed: Option<serde_json::Value> = serde_json::from_str(&outcome.report_json).ok();
    let status = parsed
        .as_ref()
        .and_then(|v| v.get("status"))
        .and_then(|s| s.as_str())
        .unwrap_or(if outcome.is_error { "failed" } else { "done" });
    let summary = parsed
        .as_ref()
        .and_then(|v| v.get("summary"))
        .and_then(|s| s.as_str())
        .unwrap_or("");
    let first = summary.lines().next().unwrap_or("").trim();
    let line = if first.is_empty() {
        status.to_string()
    } else {
        format!("{status}: {first}")
    };
    let capped: String = line.chars().take(120).collect();
    if capped.len() < line.len() {
        format!("{capped}…")
    } else {
        capped
    }
}

/// Per-turn task-locals snapshotted before crossing a `tokio::spawn`
/// boundary. Task-locals do NOT propagate into spawned tasks, so a
/// detached subagent would silently lose the plan context, the
/// deep-research LLM factory, and (in bot/group turns) the bot-factory
/// and DM contexts — its tools would refuse to run or target the wrong
/// session. The group routes solve the same problem by re-scoping
/// freshly-built contexts inside the new boundary; here the parent
/// turn's live values are cloned out via `try_with` and re-scoped
/// around the detached run.
#[derive(Clone)]
struct CapturedContexts {
    cancel: Option<Arc<crate::harness::cancel::CancelSignal>>,
    plan: Option<crate::tools::plan::PlanContext>,
    research: Option<Arc<crate::tools::research::ResearchLlmFactory>>,
    bot_factory: Option<crate::groups::bot_factory::BotFactoryContext>,
    dm: Option<crate::groups::dm::DmContext>,
    primary_note: Option<crate::groups::primary_map::PrimaryNoteContext>,
    retrieval: Option<Arc<crate::tools::retrieval::RetrievalCollector>>,
    /// The active work contract of a contracted DM recipient turn:
    /// without ferrying it, `work_submit` inside a spawned tool
    /// task would see no contract and refuse — the recipient could
    /// never submit, however well it followed the procedure.
    work: Option<crate::server::work_contract::ActiveWork>,
}

impl CapturedContexts {
    /// Snapshot whichever task-locals the current turn has installed.
    /// Absent contexts stay absent — the detached run then behaves
    /// exactly like a turn that never had them.
    fn capture() -> Self {
        Self {
            cancel: crate::harness::cancel::current(),
            plan: crate::tools::plan::PLAN_CONTEXT
                .try_with(|c| c.clone())
                .ok(),
            research: crate::tools::research::RESEARCH_LLM
                .try_with(|f| f.clone())
                .ok(),
            bot_factory: crate::groups::bot_factory::BOT_FACTORY_CONTEXT
                .try_with(|c| c.clone())
                .ok(),
            dm: crate::groups::dm::DM_CONTEXT.try_with(|c| c.clone()).ok(),
            primary_note: crate::groups::primary_map::PRIMARY_NOTE_CONTEXT
                .try_with(|c| c.clone())
                .ok(),
            retrieval: crate::tools::retrieval::RETRIEVAL_CONTEXT
                .try_with(|c| c.clone())
                .ok(),
            work: crate::server::work_contract::ACTIVE_WORK
                .try_with(|c| c.clone())
                .ok(),
        }
    }

    /// The captured turn-cancel signal, if the spawning turn had
    /// one (a background spawn forwards it into the job's own
    /// signal, so the owner's Stop still reaches the detached job
    /// while the spawning turn lives).
    fn parent_cancel(&self) -> Option<Arc<crate::harness::cancel::CancelSignal>> {
        self.cancel.clone()
    }

    /// Run `fut` with every captured context re-scoped around it,
    /// but under a DIFFERENT cancel signal than the captured one:
    /// background jobs run under their own per-job signal (so
    /// `subagent_cancel` can stop one job without touching the
    /// parent turn), while every other context — plan, bot, DM —
    /// still comes from the spawning turn.
    async fn scope_around_with_cancel<F>(
        mut self,
        cancel: Arc<crate::harness::cancel::CancelSignal>,
        fut: F,
    ) -> F::Output
    where
        F: std::future::Future + Send,
        F::Output: Send,
    {
        self.cancel = Some(cancel);
        self.scope_around(fut).await
    }

    /// Run `fut` with every captured context re-scoped around it.
    async fn scope_around<F>(self, fut: F) -> F::Output
    where
        F: std::future::Future + Send,
        F::Output: Send,
    {
        let mut boxed: std::pin::Pin<
            Box<dyn std::future::Future<Output = F::Output> + Send>,
        > = Box::pin(fut);
        if let Some(sig) = self.cancel {
            boxed = Box::pin(crate::harness::cancel::TURN_CANCEL.scope(sig, boxed));
        }
        if let Some(ctx) = self.plan {
            boxed = Box::pin(crate::tools::plan::PLAN_CONTEXT.scope(ctx, boxed));
        }
        if let Some(factory) = self.research {
            boxed = Box::pin(crate::tools::research::RESEARCH_LLM.scope(factory, boxed));
        }
        if let Some(ctx) = self.bot_factory {
            boxed = Box::pin(crate::groups::bot_factory::BOT_FACTORY_CONTEXT.scope(ctx, boxed));
        }
        if let Some(ctx) = self.dm {
            boxed = Box::pin(crate::groups::dm::DM_CONTEXT.scope(ctx, boxed));
        }
        if let Some(ctx) = self.primary_note {
            boxed = Box::pin(
                crate::groups::primary_map::PRIMARY_NOTE_CONTEXT.scope(ctx, boxed),
            );
        }
        if let Some(collector) = self.retrieval {
            boxed = Box::pin(
                crate::tools::retrieval::RETRIEVAL_CONTEXT.scope(collector, boxed),
            );
        }
        if let Some(work) = self.work {
            boxed = Box::pin(
                crate::server::work_contract::ACTIVE_WORK.scope(work, boxed),
            );
        }
        boxed.await
    }
}

/// Launch a validated `spawn_subagent` request as a detached
/// background job: register it, snapshot the turn's task-locals, spawn
/// the run, and return the job handle immediately. The job runs the
/// same [`run_subagent_turn`] under the BACKGROUND limits (600s /
/// 12 turns, D-2) and records its terminal result contract in the
/// job store. `slot` is the D-5 fan-out permit acquired by
/// [`execute_subagent`]; it moves into the detached task and is
/// held for the job's whole life. The job also registers a per-job
/// cancel signal in the live-job registry: `subagent_cancel` fires
/// it directly, the spawning turn's own cancel signal is forwarded
/// into it (owner Stop), and a cancelled parent turn drains the job
/// through the registry before its digest seals.
fn spawn_subagent_background(
    shared: &Shared,
    call: &ToolCall,
    task: &str,
    context: &str,
    deliverable: Option<String>,
    slot: tokio::sync::OwnedSemaphorePermit,
) -> (ToolCall, String, bool) {
    // Record the spawning parent on the job record (it persists):
    // the parent turn's session, plus the requesting bot when this
    // turn runs inside a bot/group context.
    let parent_bot_id = crate::groups::bot_factory::BOT_FACTORY_CONTEXT
        .try_with(|c| c.requester_bot_id.clone())
        .ok();
    // IDEA 1 trace: the parent turn's session is the join key the
    // ticket store already exposes (`by_session`); resolve the
    // ticket here, at the one place a background job is registered,
    // and stamp it on the job record. Blocking spawns create no job
    // record — their trace leg is the parent turn's digest (which
    // counts `spawn_subagent` calls and carries the same ticket id).
    let ticket_id =
        crate::server::tickets::ticket_id_for_session(&shared.config.session_id);
    let job_id = subagent::register_resumable_job(
        task,
        context,
        deliverable.as_deref(),
        Some(shared.config.session_id.clone()),
        parent_bot_id,
        ticket_id,
    );
    let caps = CapturedContexts::capture();
    let shared_bg = shared.clone();
    let task_bg = task.to_string();
    let context_bg = context.to_string();
    let job_id_bg = job_id.clone();
    // Per-job cancel signal: `subagent_cancel` and the turn-cancel
    // drain reach the job through the live-job registry under this
    // signal; the job runs under it (not the parent's), so one job
    // can be stopped without touching the parent turn or siblings.
    let job_cancel = Arc::new(crate::harness::cancel::CancelSignal::new());
    subagent::register_live_job(
        &job_id,
        Some(spawn_parent_key(&shared.config.session_id)),
        job_cancel.clone(),
    );
    // The owner's Stop on the SPAWNING turn must still reach the
    // job while that turn lives: forward the captured parent signal
    // into the job's. The forwarder exits when the job settles (the
    // done channel fires), so it never outlives the job.
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    if let Some(parent_signal) = caps.parent_cancel() {
        let job_cancel_fwd = job_cancel.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = parent_signal.cancelled() => job_cancel_fwd.cancel(),
                _ = done_rx => {}
            }
        });
    }
    tokio::spawn(async move {
        let _slot = slot; // D-5: held for the job's whole life
        let outcome = caps
            .scope_around_with_cancel(job_cancel, async move {
                run_subagent_turn(
                    &shared_bg,
                    &task_bg,
                    &context_bg,
                    deliverable.as_deref(),
                    BACKGROUND_SUBAGENT_LIMITS,
                )
                .await
            })
            .await;
        subagent::finish_job(&job_id_bg, outcome.report_json, outcome.is_error);
        subagent::unregister_live_job(&job_id_bg);
        let _ = done_tx.send(());
    });
    let payload = serde_json::json!({
        "subagent_id": job_id,
        "status": "running",
        "note": "Subagent detached and running in the background. Do NOT wait idly: \
                 continue other work, then poll subagent_status and fetch the final \
                 result contract with subagent_result using this subagent_id.",
    });
    (call.clone(), payload.to_string(), false)
}

/// Execute one assistant turn's tool calls, returning
/// `(call, observation, is_error)` in the original call order.
///
/// Parallel mode fans out via `tokio::spawn` (one slow or failing tool
/// cannot block the rest); a panicking task becomes an error observation,
/// never a broken turn.

// ---------------------------------------------------------------------------
// Microcompaction: keep old tool outputs from flooding the context
// ---------------------------------------------------------------------------

/// Per-result ceiling (chars) for ONE tool result entering the live
/// context. Individual tools cap their own output generously and
/// inconsistently (shell 100 KB, file_read 100k chars, web_scrape up
/// to 200k), and the aggregate microcompaction below protects the
/// newest tool messages — so without this cap a single fresh result
/// could add ~200k chars (~50k tokens) to every remaining step of a
/// turn. The cap keeps the head and the tail (results usually carry
/// their payload at one of the two ends) with an omission notice in
/// the middle, mirroring the stale-output truncation style below.
const MAX_TOOL_RESULT_CHARS: usize = 32_000;
const TOOL_RESULT_HEAD_CHARS: usize = 24_000;
const TOOL_RESULT_TAIL_CHARS: usize = 6_000;

/// Cap one tool observation for the model's context. At or under
/// [`MAX_TOOL_RESULT_CHARS`] the text passes through untouched.
fn cap_tool_result(observation: &str) -> String {
    let len = observation.chars().count();
    if len <= MAX_TOOL_RESULT_CHARS {
        return observation.to_string();
    }
    let head: String = observation.chars().take(TOOL_RESULT_HEAD_CHARS).collect();
    let tail: String = observation
        .chars()
        .skip(len - TOOL_RESULT_TAIL_CHARS)
        .collect();
    let omitted = len - TOOL_RESULT_HEAD_CHARS - TOOL_RESULT_TAIL_CHARS;
    format!(
        "{head}\n…[tool output truncated: {omitted} chars omitted from the middle to save context]\n{tail}"
    )
}

/// Budget (chars) for tool-role messages in the live context. Past this,
/// the oldest tool outputs are truncated to a head snippet — the model
/// keeps the gist (what tool ran) without paying for stale megabytes.
/// Mirrors Claude's "clear stale tool results" context editing.
const MAX_TOOL_HISTORY_CHARS: usize = 50_000;
/// How much of a truncated tool output survives.
const TRUNCATED_TOOL_HEAD_CHARS: usize = 500;
/// The newest tool messages are never touched (the model is still working
/// with them).
const PROTECTED_RECENT_TOOL_MSGS: usize = 2;

/// Truncate stale tool outputs in `messages` when they exceed
/// [`MAX_TOOL_HISTORY_CHARS`]. Oldest first, newest
/// [`PROTECTED_RECENT_TOOL_MSGS`] untouched. Each truncated message keeps
/// a head snippet plus an omission notice so the model knows data was cut.
///
/// This mutates only the live context the model sees; the trajectory keeps
/// full records separately.
fn compact_stale_tool_outputs(messages: &mut [Message]) {
    let total: usize = messages
        .iter()
        .filter(|m| m.role == "tool")
        .map(|m| m.content.chars().count())
        .sum();
    if total <= MAX_TOOL_HISTORY_CHARS {
        return;
    }
    // Indices of tool messages, oldest first; skip the protected tail.
    let mut tool_idx: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == "tool")
        .map(|(i, _)| i)
        .collect();
    if tool_idx.len() <= PROTECTED_RECENT_TOOL_MSGS {
        return;
    }
    tool_idx.truncate(tool_idx.len() - PROTECTED_RECENT_TOOL_MSGS);

    let mut over = total.saturating_sub(MAX_TOOL_HISTORY_CHARS);
    for i in tool_idx {
        if over == 0 {
            break;
        }
        // Idempotence (prompt-cache hygiene): a message an earlier
        // pass already truncated carries the marker; truncating it
        // AGAIN would rewrite its bytes a second time (the head is
        // re-cut and the omission count changes), invalidating the
        // cached prefix behind it on a later step for a saving of
        // ~zero — its surviving form is already near the head size.
        if messages[i].content.contains("[older tool output truncated:") {
            continue;
        }
        let len = messages[i].content.chars().count();
        if len <= TRUNCATED_TOOL_HEAD_CHARS {
            continue;
        }
        let head: String = messages[i]
            .content
            .chars()
            .take(TRUNCATED_TOOL_HEAD_CHARS)
            .collect();
        let omitted = len - TRUNCATED_TOOL_HEAD_CHARS;
        messages[i].content = format!(
            "{head}\n…[older tool output truncated: {omitted} chars omitted to save context]"
        );
        over = over.saturating_sub(omitted);
    }
}

/// Aggressive one-shot compaction after the provider reports a
/// context overflow: first the cheap stale-tool-output truncation,
/// then drop the oldest droppable messages after the leading system
/// prefix, keeping the newest [`OVERFLOW_KEEP_RECENT`]. Tool-call
/// integrity is preserved: dropping an assistant message also drops
/// its tool results, and any tool result left orphaned by the drop is
/// removed (providers reject orphaned calls/results). A system note
/// marks the gap when anything was dropped.
const OVERFLOW_KEEP_RECENT: usize = 6;

fn compact_for_overflow(messages: &mut Vec<Message>) {
    compact_stale_tool_outputs(messages);
    let prefix = messages
        .iter()
        .take_while(|m| m.role == "system")
        .count();
    if messages.len() <= prefix + OVERFLOW_KEEP_RECENT {
        return;
    }
    let drop_end = messages.len() - OVERFLOW_KEEP_RECENT;
    let dropped: Vec<Message> = messages.drain(prefix..drop_end).collect();
    let dropped_count = dropped.len();
    // Remove tool results whose assistant call was just dropped.
    let dropped_ids: std::collections::HashSet<&str> = dropped
        .iter()
        .filter_map(|m| m.tool_calls.as_ref())
        .flatten()
        .map(|c| c.id.as_str())
        .collect();
    if !dropped_ids.is_empty() {
        messages.retain(|m| {
            m.role != "tool"
                || m.tool_call_id
                    .as_deref()
                    .map(|id| !dropped_ids.contains(id))
                    .unwrap_or(true)
        });
    }
    // Never leave a lone tool message at the head of the kept range:
    // its call is gone, so the provider would reject the request.
    while messages.len() > prefix && messages[prefix].role == "tool" {
        messages.remove(prefix);
    }
    if dropped_count > 0 {
        messages.insert(
            prefix,
            Message::system(
                "Earlier messages were dropped by automatic context compaction \
                 after the provider reported context overflow. Continue from the \
                 recent messages still present; re-read files or re-run tools if \
                 missing detail matters.",
            ),
        );
    }
}

async fn execute_calls(
    shared: &Shared,
    parsed_calls: &[ParsedToolCall],
) -> Vec<(ToolCall, String, bool, Option<std::time::Duration>)> {
    // Focus, pointer and keyboard are shared. A read after a click must see its result.
    if !shared.config.parallel_tools
        || parsed_calls.len() < 2
        || parsed_calls.iter().any(|pc| pc.name.starts_with("desktop_") || pc.name == "cua_computer")
    {
        let mut out = Vec::with_capacity(parsed_calls.len());
        for pc in parsed_calls {
            // Stop pressed mid-batch: do not START any further
            // (side-effecting) calls. The remaining calls still get
            // a cancelled error observation each, in original order,
            // so transcript pairing (a tool message for every call)
            // holds. Duration is None: the call never ran, so there
            // is nothing honest to measure (Q4 F5).
            if crate::harness::cancel::is_cancelled() {
                out.push((
                    ToolCall {
                        id: pc.id.clone(),
                        name: pc.name.clone(),
                        arguments: pc.arguments.clone(),
                        thought_signature: pc.thought_signature.clone(),
                    },
                    format!(
                        "Error: tool '{}' was not executed because the turn was cancelled",
                        pc.name
                    ),
                    true,
                    None,
                ));
                continue;
            }
            out.push(execute_one(shared, pc).await);
        }
        return out;
    }

    // Parallel execution crosses a spawn boundary per call, and
    // task-locals do not propagate into spawned tasks: without
    // re-scoping, identity-sensitive tools in a multi-call turn
    // silently lost the turn's contexts (browser_* fell back to the
    // shared "default" bot, remember_fact/goal_* had no identity,
    // deep_research lost its LLM). Snapshot the contexts once and
    // re-scope them inside every spawned task — the same treatment
    // background subagents already get.
    let caps = CapturedContexts::capture();
    let mut set: JoinSet<(usize, (ToolCall, String, bool, Option<std::time::Duration>))> =
        JoinSet::new();
    // Map each spawned task's tokio Id back to its call index, so a
    // task that fails to join (panic outside `execute_one`'s own
    // catch, abort) still lands in ITS OWN slot — a bare `JoinError`
    // carries no index, and guessing the first empty slot writes the
    // error under the wrong call and leaves the real slot empty.
    let mut task_index: std::collections::HashMap<tokio::task::Id, usize> =
        std::collections::HashMap::new();
    for (i, pc) in parsed_calls.iter().enumerate() {
        let shared = shared.clone();
        let pc = pc.clone();
        let caps = caps.clone();
        let handle = set.spawn(async move {
            let outcome = caps
                .scope_around(async move { execute_one(&shared, &pc).await })
                .await;
            (i, outcome)
        });
        task_index.insert(handle.id(), i);
    }
    let mut ordered: Vec<Option<(ToolCall, String, bool, Option<std::time::Duration>)>> =
        (0..parsed_calls.len()).map(|_| None).collect();
    while let Some(joined) = set.join_next_with_id().await {
        match joined {
            Ok((_id, (i, outcome))) => {
                if i < ordered.len() {
                    ordered[i] = Some(outcome);
                }
            }
            Err(e) => {
                // A JoinError becomes that call's error observation,
                // in that call's own slot (resolved via the task Id).
                // Duration is None: the task failed to join, so its
                // runtime is unknowable (Q4 F5).
                if let Some(idx) = task_index.remove(&e.id()) {
                    if idx < ordered.len() && ordered[idx].is_none() {
                        let pc = &parsed_calls[idx];
                        ordered[idx] = Some((
                            ToolCall {
                                id: pc.id.clone(),
                                name: pc.name.clone(),
                                arguments: pc.arguments.clone(),
                                thought_signature: pc.thought_signature.clone(),
                            },
                            format!("Error: tool task failed to complete: {e}"),
                            true,
                            None,
                        ));
                    }
                }
            }
        }
    }
    // Every slot is filled by construction (success outcomes carry
    // their index, `execute_one` converts panics to observations,
    // and JoinErrors are mapped back via the task Id). The fallback
    // is belt-and-braces only: an error observation, never a panic.
    ordered
        .into_iter()
        .enumerate()
        .map(|(i, o)| {
            o.unwrap_or_else(|| {
                let pc = &parsed_calls[i];
                (
                    ToolCall {
                        id: pc.id.clone(),
                        name: pc.name.clone(),
                        arguments: pc.arguments.clone(),
                        thought_signature: pc.thought_signature.clone(),
                    },
                    "Error: tool task failed to complete".to_string(),
                    true,
                    None,
                )
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------


#[cfg(test)]
mod tests;
