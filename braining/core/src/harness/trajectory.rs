//! Trajectory recording: fine-grained think → act → observe logs plus token
//! accounting. Port of `agent/src/loop/trajectory.py`.
//!
//! The Python `TrajectoryRecorder` writes one JSON file per session for evals
//! and dataset collection; the Rust version does the same (plus an in-memory
//! [`TokenLedger`] the ReAct loop uses for its per-turn budget).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::types::AgentError;

// ---------------------------------------------------------------------------
// Steps
// ---------------------------------------------------------------------------

/// One recorded reasoning step.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrajectoryStep {
    pub step_id: usize,
    pub thought: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub action_tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub action_args: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub observation: Option<String>,
    pub timestamp: f64,
    /// Wall-clock time the tool call took, when it was measured
    /// (Q4 F5: the digest's `browser_actions[].duration_ms`).
    /// `None` for thought-only steps and for calls that never
    /// completed measurably (watchdog cut, cancelled, join failure).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub duration_ms: Option<u64>,
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Records an agent's reasoning trajectory for one session.
#[derive(Debug, Default)]
pub struct Trajectory {
    session_id: String,
    steps: Vec<TrajectoryStep>,
    counter: usize,
}

impl Trajectory {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self { session_id: session_id.into(), steps: Vec::new(), counter: 0 }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Append one step; ids are 1-based and strictly increasing.
    pub fn record_step(
        &mut self,
        thought: impl Into<String>,
        tool: Option<String>,
        args: Option<Value>,
        observation: Option<String>,
    ) -> &TrajectoryStep {
        self.record_step_with_duration(thought, tool, args, observation, None)
    }

    /// Append one step with the tool call's measured duration.
    /// `duration_ms` is `None` when the call never completed
    /// measurably (watchdog cut, cancelled, join failure) — the
    /// digest omits the field rather than recording a false zero.
    pub fn record_step_with_duration(
        &mut self,
        thought: impl Into<String>,
        tool: Option<String>,
        args: Option<Value>,
        observation: Option<String>,
        duration_ms: Option<u64>,
    ) -> &TrajectoryStep {
        self.counter += 1;
        self.steps.push(TrajectoryStep {
            step_id: self.counter,
            thought: thought.into(),
            action_tool: tool,
            action_args: args,
            observation,
            timestamp: now_secs(),
            duration_ms,
        });
        // Indexing is safe: we just pushed.
        &self.steps[self.steps.len() - 1]
    }

    pub fn steps(&self) -> &[TrajectoryStep] {
        &self.steps
    }

    pub fn len(&self) -> usize {
        self.steps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// Serialize the whole trajectory (mirrors the Python export dict).
    pub fn to_json_value(&self) -> Value {
        serde_json::json!({
            "session_id": self.session_id,
            "total_steps": self.steps.len(),
            "steps": self.steps,
        })
    }

    /// Write `trajectory_{session_id}_{unix_ts}.json` into `log_dir`
    /// (created if missing) and return its path.
    pub fn export_json(&self, log_dir: &Path) -> Result<PathBuf, AgentError> {
        std::fs::create_dir_all(log_dir)?;
        let safe_id: String = self
            .session_id
            .chars()
            .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        let out = log_dir.join(format!(
            "trajectory_{}_{}.json",
            safe_id,
            now_secs() as u64
        ));
        std::fs::write(&out, serde_json::to_string_pretty(&self.to_json_value()).unwrap_or_else(|_| "{}".into()))?;
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// Turn evidence digest
// ---------------------------------------------------------------------------

/// Tools whose arguments name local files the turn touched. Path-shaped
/// arguments (`path`, plus `src`/`dst` for copy/move) are collected.
const FILE_TOOLS: &[&str] = &[
    "file_read",
    "file_write",
    "file_edit",
    "file_append",
    "file_delete",
    "file_copy",
    "file_move",
    "file_exists",
    "file_info",
    "dir_list",
    "glob",
    "grep",
    "create_docx",
    "create_xlsx",
    "create_pdf",
    "ingest_knowledge",
];

/// Tools that fetch one specific URL (argument `url`). Search tools are
/// excluded on purpose: a query is not a fetched URL.
const URL_TOOLS: &[&str] = &[
    "web_fetch",
    "http_get",
    "http_post",
    "browser_open",
    "web_scrape",
    "web_map",
    "web_crawl",
];

/// Argument keys that carry a file path for [`FILE_TOOLS`].
const PATH_ARG_KEYS: &[&str] = &["path", "src", "dst"];

const MAX_DIGEST_PATHS: usize = 50;
const MAX_DIGEST_ERRORS: usize = 10;
const MAX_ERROR_CHARS: usize = 200;
/// Cap on per-action browser entries in a digest (Q4 F5 / C-G1):
/// a turn that clicks fifty times still digests to a bounded size.
const MAX_DIGEST_BROWSER_ACTIONS: usize = 20;
/// Cap on a digest target's length (element labels, wait text).
const MAX_TARGET_CHARS: usize = 80;

/// One browser action's metadata in the turn digest (Q4 F5 / C-G1).
/// Metadata only: the target is a URL or an element fingerprint
/// (`tag|label` from the snapshot) — never typed text or snapshot
/// content, so nothing the model typed (possibly a secret) can leak
/// into the digest and the digest stays small.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BrowserActionDigest {
    /// Registry tool name, e.g. `"browser_open"`.
    pub tool: String,
    /// Sidecar method, e.g. `"open"` (the tool name minus `browser_`).
    pub method: String,
    /// URL or element fingerprint; absent when unknowable (e.g. a
    /// fill on a page whose snapshot carried no matching ref).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// `"ok"`, or an error code word (`"ACTION_TIMEOUT"`,
    /// `"TIMEOUT"`, `"WATCHDOG_CUT"`, `"REPEATED_NO_CHANGE"`,
    /// `"error"`, ...).
    pub outcome: String,
    /// Wall-clock time the tool call took, when measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// `"browser-rpc-<id>"` — the same id the sidecar's timeout
    /// and recycle traces carry (C-G5), so the digest entry joins
    /// to both. Absent when the observation carries none (older
    /// sidecars, non-RPC paths).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
}

/// One tool's call count within a turn.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolUseCount {
    pub name: String,
    pub count: usize,
}

/// Plan progress snapshot at digest time (`done` of `total` steps).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct PlanDigest {
    pub done: usize,
    pub total: usize,
}

/// A compact, mechanical summary of what one agent turn actually did:
/// the tools it called, the files and URLs it touched, the errors it
/// hit, the subagents it spawned, and its plan progress. This is the
/// first programmatic consumer of the recorded trajectory — the raw
/// material later verification compares a turn's claims against, so
/// every field is extracted from recorded steps, never from the
/// model's final prose.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TurnDigest {
    pub session_id: String,
    /// Unix epoch seconds when the digest was computed.
    pub ts: i64,
    /// Whether the turn ended with a final answer (`TurnResult::success`).
    pub success: bool,
    /// The loop's stop reason (`"ok"`, `"max_turns"`, ...).
    pub stop_reason: String,
    /// Number of recorded trajectory steps (≈ tool calls) in the turn.
    pub steps: usize,
    /// Per-tool call counts, most-used first (name breaks ties).
    pub tools_used: Vec<ToolUseCount>,
    /// Distinct file paths from file-tool arguments, first-touch order.
    pub files_touched: Vec<String>,
    /// Distinct URLs from fetch-tool arguments, first-fetch order.
    pub urls_fetched: Vec<String>,
    /// Tool errors seen, as `"tool: message"` (first line, capped).
    pub errors: Vec<String>,
    /// How many `spawn_subagent` calls the turn made.
    pub subagents: usize,
    /// One metadata entry per browser action in the turn, in call
    /// order, capped at [`MAX_DIGEST_BROWSER_ACTIONS`] (Q4 F5 /
    /// C-G1). The data already lived in the recorded trajectory —
    /// the digest used to discard it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub browser_actions: Vec<BrowserActionDigest>,
    /// Plan progress when the session has a plan; `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<PlanDigest>,
    /// IDEA 1 trace: the durable ticket this turn executed for,
    /// when the turn belonged to one (channel / routine work).
    /// Stamped by the wiring layer at record time via the ticket
    /// store's `by_session` join — the harness itself stays
    /// storage-free, so `digest()` always leaves this `None` and
    /// direct-chat digests serialize exactly as before (field
    /// absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket_id: Option<String>,
    /// Parallel-chat trace (design §2.2): the TurnPool `turn_id` of
    /// the turn this digest evidences, stamped by the wiring layer
    /// from the turn-meta task-local at record time — `digest()`
    /// itself always leaves it `None`, and digests recorded before
    /// the pool existed (or by surfaces not yet migrated) serialize
    /// exactly as before (field absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    /// The turn's per-conversation arrival sequence (TurnPool
    /// `seq`), stamped together with `turn_id`. `last-turn` reads
    /// the digest with the HIGHEST committed `seq`, not the one
    /// that happened to write the ring last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
}

fn push_unique(list: &mut Vec<String>, value: &str, cap: usize) {
    if list.len() < cap && !value.is_empty() && !list.iter().any(|v| v == value) {
        list.push(value.to_string());
    }
}

/// Extract the error message from a step's observation, when the step
/// failed. Two shapes occur in the loop: harness-level failures are
/// observations starting with `Error` (`Error: ...`, `Error executing
/// 'x': ...`), and registry dispatch failures are the stringified
/// `{"error": ...}` envelope (the same test `is_error_envelope`
/// applies in the wiring layer).
fn step_error(tool: &str, observation: &str) -> Option<String> {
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
    let capped: String = first_line.chars().take(MAX_ERROR_CHARS).collect();
    Some(format!("{tool}: {capped}"))
}

// ---------------------------------------------------------------------------
// Browser-action digest (Q4 F5 / C-G1)
// ---------------------------------------------------------------------------

/// The snapshot's page URL from an observation, when it parses as
/// JSON and carries one. Shared fallback target for actions that
/// return a snapshot.
fn observation_page_url(observation: Option<&str>) -> Option<String> {
    let obs = observation?;
    serde_json::from_str::<Value>(obs)
        .ok()
        .and_then(|v| v.get("url").and_then(Value::as_str).map(str::to_string))
}

/// An element's digest fingerprint (`tag|label`, label capped) from
/// a snapshot's `elements` array, looked up by the ref the call
/// used. `None` when the ref is absent — the ref string itself is
/// never a target: refs are re-issued on every snapshot and mean
/// nothing on their own.
fn find_element_label(elements: &Value, ref_: &str) -> Option<String> {
    let els = elements.as_array()?;
    let el = els
        .iter()
        .find(|e| e.get("ref").and_then(Value::as_str) == Some(ref_))?;
    let tag = el.get("tag").and_then(Value::as_str).unwrap_or("?");
    let label: String = el
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .take(MAX_TARGET_CHARS)
        .collect();
    if label.is_empty() {
        Some(tag.to_string())
    } else {
        Some(format!("{tag}|{label}"))
    }
}

/// An element's digest fingerprint from a snapshot observation.
/// `fallback_elements` is the turn's most recent snapshot (see
/// `digest()`): a refused or failed action's observation is an
/// error string, not a snapshot, so its target resolves against
/// the snapshot the model acted on instead.
fn snapshot_element_target(
    observation: Option<&str>,
    fallback_elements: Option<&Value>,
    ref_: &str,
) -> Option<String> {
    if let Some(obs) = observation {
        if let Ok(v) = serde_json::from_str::<Value>(obs) {
            if let Some(els) = v.get("elements") {
                if let Some(label) = find_element_label(els, ref_) {
                    return Some(label);
                }
            }
        }
    }
    fallback_elements.and_then(|els| find_element_label(els, ref_))
}

/// The digest target for one browser action. Typed text is never a
/// target (`browser_type`/`fill_login` arguments are secrets until
/// proven otherwise); `browser_wait`'s condition text is the
/// exception the audit names — it is a search condition, capped.
/// `fallback_elements` / `fallback_url` are the turn's most recent
/// snapshot, for actions whose own observation is an error string.
fn browser_action_target(
    tool: &str,
    args: Option<&Value>,
    observation: Option<&str>,
    fallback_elements: Option<&Value>,
    fallback_url: Option<&str>,
) -> Option<String> {
    let page_url = observation_page_url(observation)
        .or_else(|| fallback_url.map(str::to_string));
    match tool {
        "browser_open" => args
            .and_then(|a| a.get("url").and_then(Value::as_str))
            .map(str::to_string)
            .or(page_url),
        "browser_click" | "browser_type" | "browser_upload" => args
            .and_then(|a| a.get("ref").and_then(Value::as_str))
            .and_then(|r| snapshot_element_target(observation, fallback_elements, r))
            .or(page_url),
        // Scroll has no ref/text argument to fingerprint: its
        // target is the page it scrolled (the snapshot URL, or
        // the turn's most recent page URL on an error string).
        "browser_scroll" => page_url,
        "browser_wait" => {
            if let Some(text) = args.and_then(|a| a.get("text").and_then(Value::as_str)) {
                let capped: String = text.chars().take(MAX_TARGET_CHARS).collect();
                Some(format!("text:{capped}"))
            } else {
                args.and_then(|a| a.get("ref").and_then(Value::as_str))
                    .and_then(|r| {
                        snapshot_element_target(observation, fallback_elements, r)
                    })
                    .or(page_url)
            }
        }
        _ => page_url,
    }
}

/// The digest outcome for one browser action's observation: `"ok"`
/// on success, else the error's code word. The two code-less
/// timeout shapes are mapped explicitly: the Rust 90s client
/// timeout (`browser_<method> timed out after 90 seconds`) has no
/// leading code word, and a turn-watchdog cut's observation names
/// the cut, not a code.
fn browser_action_outcome(observation: Option<&str>) -> String {
    let Some(obs) = observation else {
        return "ok".to_string();
    };
    let text = obs.trim();
    if text.contains("was cut by the turn watchdog") {
        return "WATCHDOG_CUT".to_string();
    }
    if text.contains("timed out after 90 seconds") {
        return "TIMEOUT".to_string();
    }
    if text.contains("was not executed because the turn was cancelled") {
        return "CANCELLED".to_string();
    }
    // Error observations: harness `Error: ...` / `Error executing
    // 'tool': ...`, or the `{"error": ...}` envelope (see
    // `step_error`). The code word, when present, leads the
    // message after those prefixes are stripped.
    let message = if let Ok(v) = serde_json::from_str::<Value>(text) {
        match v.get("error") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Object(o)) => {
                return o
                    .get("code")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| "error".to_string());
            }
            Some(other) if !other.is_null() => other.to_string(),
            _ => return "ok".to_string(),
        }
    } else if text.starts_with("Error") {
        text.to_string()
    } else {
        return "ok".to_string();
    };
    let first = message.lines().next().unwrap_or("").trim();
    // Strip the nested prefixes, in order, until the message
    // itself leads: harness "Error: " / "Error executing 'tool': ",
    // then the browser tool's own "browser: " (browser.rs maps a
    // sidecar error into ToolError::Other("browser: ...")). The
    // code word must LEAD what remains — scanning for a code word
    // anywhere would misread a URL ("HTTP:") later in the text.
    let mut s = first;
    loop {
        let t = s.trim();
        if let Some(rest) = t.strip_prefix("Error:") {
            s = rest;
            continue;
        }
        if let Some(rest) = t.strip_prefix("Error executing") {
            // "Error executing 'tool': <message>" — the message
            // follows the first ": " after the quoted tool name.
            if let Some((_, msg)) = rest.split_once(": ") {
                s = msg;
                continue;
            }
            break;
        }
        if let Some(rest) = t.strip_prefix("browser:") {
            s = rest;
            continue;
        }
        break;
    }
    let code = s.trim().split(':').next().unwrap_or("").trim();
    let is_code = code.len() >= 3
        && code
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    if is_code {
        code.to_string()
    } else {
        "error".to_string()
    }
}

/// The correlation id from an observation: the sidecar echoes it as
/// a top-level `correlation_id` field on success results and in
/// error `data` (which Rust appends to the error message as
/// `(correlation_id=...)`), and the Rust 90s timeout message
/// carries it the same way. The JSON fields are authoritative;
/// the token scan covers the text forms.
fn browser_action_correlation_id(observation: Option<&str>) -> Option<String> {
    let obs = observation?;
    if let Ok(v) = serde_json::from_str::<Value>(obs) {
        if let Some(id) = v.get("correlation_id").and_then(Value::as_str) {
            return Some(id.to_string());
        }
        if let Some(id) = v
            .get("error")
            .and_then(|e| e.get("correlation_id"))
            .and_then(Value::as_str)
        {
            return Some(id.to_string());
        }
    }
    let start = obs.find("browser-rpc-")?;
    let rest = &obs[start..];
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .unwrap_or(rest.len());
    let id = &rest[..end];
    if id.len() > "browser-rpc-".len() {
        Some(id.to_string())
    } else {
        None
    }
}

impl Trajectory {
    /// Compute the evidence digest for the turn this trajectory
    /// recorded. `plan` is the session's plan progress at turn end
    /// (the caller reads the plan store — the harness stays storage-
    /// free); `success`/`stop_reason` come from the turn's outcome.
    pub fn digest(
        &self,
        plan: Option<PlanDigest>,
        success: bool,
        stop_reason: &str,
    ) -> TurnDigest {
        let mut counts: Vec<ToolUseCount> = Vec::new();
        let mut files_touched: Vec<String> = Vec::new();
        let mut urls_fetched: Vec<String> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        let mut subagents = 0usize;
        let mut browser_actions: Vec<BrowserActionDigest> = Vec::new();
        // Q4 F5: the turn's most recent snapshot (elements array +
        // page URL). A refused or failed action's observation is an
        // error string, not a snapshot — its target resolves
        // against this instead of coming back empty.
        let mut last_elements: Option<Value> = None;
        let mut last_page_url: Option<String> = None;

        for step in &self.steps {
            let Some(tool) = step.action_tool.as_deref() else {
                continue;
            };
            // The step's own snapshot wins; anything without an
            // elements array (error strings, fill results) leaves
            // the last snapshot untouched.
            if let Some(obs) = step.observation.as_deref() {
                if let Ok(v) = serde_json::from_str::<Value>(obs) {
                    if let Some(els) = v.get("elements").and_then(Value::as_array) {
                        last_elements = Some(Value::Array(els.clone()));
                    }
                    if let Some(u) = v.get("url").and_then(Value::as_str) {
                        last_page_url = Some(u.to_string());
                    }
                }
            }
            match counts.iter_mut().find(|c| c.name == tool) {
                Some(c) => c.count += 1,
                None => counts.push(ToolUseCount {
                    name: tool.to_string(),
                    count: 1,
                }),
            }
            if tool == "spawn_subagent" {
                subagents += 1;
            }
            // Q4 F5 (C-G1): one metadata entry per browser action,
            // in call order, capped — the trajectory already holds
            // the tool, args, observation and duration; the digest
            // used to throw them away.
            if crate::tools::browser::BROWSER_TOOL_NAMES.contains(&tool)
                && browser_actions.len() < MAX_DIGEST_BROWSER_ACTIONS
            {
                browser_actions.push(BrowserActionDigest {
                    tool: tool.to_string(),
                    method: tool
                        .strip_prefix("browser_")
                        .unwrap_or(tool)
                        .to_string(),
                    target: browser_action_target(
                        tool,
                        step.action_args.as_ref(),
                        step.observation.as_deref(),
                        last_elements.as_ref(),
                        last_page_url.as_deref(),
                    ),
                    outcome: browser_action_outcome(step.observation.as_deref()),
                    duration_ms: step.duration_ms,
                    correlation_id: browser_action_correlation_id(
                        step.observation.as_deref(),
                    ),
                });
            }
            if let Some(args) = &step.action_args {
                if FILE_TOOLS.contains(&tool) {
                    for key in PATH_ARG_KEYS {
                        if let Some(p) = args.get(*key).and_then(Value::as_str) {
                            push_unique(&mut files_touched, p.trim(), MAX_DIGEST_PATHS);
                        }
                    }
                }
                if URL_TOOLS.contains(&tool) {
                    if let Some(u) = args.get("url").and_then(Value::as_str) {
                        push_unique(&mut urls_fetched, u.trim(), MAX_DIGEST_PATHS);
                    }
                    // Batch reads (`web_scrape`'s `urls`): every
                    // entry was opened, so every entry belongs in
                    // the digest — the same set the harness's
                    // per-turn source ledger records live.
                    if let Some(urls) = args.get("urls").and_then(Value::as_array) {
                        for u in urls.iter().filter_map(Value::as_str) {
                            push_unique(&mut urls_fetched, u.trim(), MAX_DIGEST_PATHS);
                        }
                    }
                }
            }
            if errors.len() < MAX_DIGEST_ERRORS {
                if let Some(obs) = step.observation.as_deref() {
                    if let Some(err) = step_error(tool, obs) {
                        errors.push(err);
                    }
                }
            }
        }
        counts.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));

        TurnDigest {
            session_id: self.session_id.clone(),
            ts: now_secs() as i64,
            success,
            stop_reason: stop_reason.to_string(),
            steps: self.steps.len(),
            tools_used: counts,
            files_touched,
            urls_fetched,
            errors,
            subagents,
            browser_actions,
            plan,
            ticket_id: None,
            turn_id: None,
            seq: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Token accounting
// ---------------------------------------------------------------------------

/// Per-turn token ledger feeding the ReAct loop's spend ceiling
/// (`HarnessConfig::token_budget`) and session usage records.
///
/// Cache counters ride along so the per-turn usage ledger
/// (`server::usage`) can persist them and cache hit-rate stays
/// measurable. They are subsets/details of the provider's own
/// accounting (see `providers::Usage`) and never enter `total()` —
/// spend ceilings keep counting exactly what they counted before.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TokenLedger {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
}

impl TokenLedger {
    pub fn record(&mut self, input: u64, output: u64) {
        self.input_tokens = self.input_tokens.saturating_add(input);
        self.output_tokens = self.output_tokens.saturating_add(output);
    }

    /// Record one provider response's full usage report, cache
    /// counters included.
    pub fn record_usage(&mut self, usage: &super::types::Usage) {
        self.record(usage.input_tokens, usage.output_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(usage.cache_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(usage.cache_write_tokens);
    }

    pub fn total(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    /// True once the ledger has reached or passed `budget`.
    pub fn budget_exceeded(&self, budget: u64) -> bool {
        self.total() >= budget
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn step_ids_increase_monotonically() {
        let mut t = Trajectory::new("s1");
        t.record_step("thinking", Some("read_file".into()), Some(json!({"path": "x"})), Some("ok".into()));
        t.record_step("done", None, None, None);
        assert_eq!(t.len(), 2);
        assert_eq!(t.steps()[0].step_id, 1);
        assert_eq!(t.steps()[1].step_id, 2);
        assert_eq!(t.steps()[0].action_tool.as_deref(), Some("read_file"));
        assert!(t.steps()[1].observation.is_none());
    }

    #[test]
    fn export_json_writes_a_parseable_file() {
        let mut t = Trajectory::new("sess/abc");
        t.record_step("thought", Some("shell_run".into()), None, Some("out".into()));
        let dir = std::env::temp_dir().join("dias_harness_test_traj");
        let path = t.export_json(&dir).expect("export works");
        let raw = std::fs::read_to_string(&path).expect("file written");
        let v: Value = serde_json::from_str(&raw).expect("valid json");
        assert_eq!(v["session_id"], json!("sess/abc"));
        assert_eq!(v["total_steps"], json!(1));
        assert_eq!(v["steps"][0]["action_tool"], json!("shell_run"));
        std::fs::remove_file(&path).ok();
    }

    fn synthetic_trajectory() -> Trajectory {
        let mut t = Trajectory::new("sess-digest");
        t.record_step(
            "read the file",
            Some("file_read".into()),
            Some(json!({"path": "/tmp/a.txt"})),
            Some("contents".into()),
        );
        t.record_step(
            "read it again",
            Some("file_read".into()),
            Some(json!({"path": "/tmp/a.txt"})),
            Some("contents".into()),
        );
        t.record_step(
            "write the output",
            Some("file_write".into()),
            Some(json!({"path": "/tmp/b.txt", "content": "x"})),
            Some("ok".into()),
        );
        t.record_step(
            "copy it",
            Some("file_copy".into()),
            Some(json!({"src": "/tmp/b.txt", "dst": "/tmp/c.txt"})),
            Some("ok".into()),
        );
        t.record_step(
            "fetch a page",
            Some("web_fetch".into()),
            Some(json!({"url": "https://example.com/x"})),
            Some("<html>".into()),
        );
        t.record_step(
            "delegate",
            Some("spawn_subagent".into()),
            Some(json!({"task": "look into it"})),
            Some("{\"status\": \"completed\"}".into()),
        );
        t.record_step(
            "missing file",
            Some("file_read".into()),
            Some(json!({"path": "/tmp/nope.txt"})),
            Some("Error executing 'file_read': no such file".into()),
        );
        t.record_step(
            "tool-level failure",
            Some("http_get".into()),
            Some(json!({"url": "https://example.com/dead"})),
            Some("{\"error\": \"connection refused\"}".into()),
        );
        t
    }

    #[test]
    fn digest_extracts_tools_files_urls_errors_and_subagents() {
        let t = synthetic_trajectory();
        let d = t.digest(Some(PlanDigest { done: 2, total: 4 }), true, "ok");

        assert_eq!(d.session_id, "sess-digest");
        assert!(d.success);
        assert_eq!(d.stop_reason, "ok");
        assert_eq!(d.steps, 8);
        // Counts sorted by count desc, name asc on ties.
        assert_eq!(
            d.tools_used[0],
            ToolUseCount { name: "file_read".into(), count: 3 }
        );
        assert_eq!(d.tools_used.len(), 6);
        // Distinct paths, first-touch order; src+dst both collected.
        assert_eq!(
            d.files_touched,
            vec!["/tmp/a.txt", "/tmp/b.txt", "/tmp/c.txt", "/tmp/nope.txt"]
        );
        // Both URL tools contribute; duplicates would collapse.
        assert_eq!(
            d.urls_fetched,
            vec!["https://example.com/x", "https://example.com/dead"]
        );
        // Both error shapes are recognized and attributed to their tool.
        assert_eq!(d.errors.len(), 2);
        assert!(d.errors[0].starts_with("file_read: Error executing 'file_read'"));
        assert_eq!(d.errors[1], "http_get: connection refused");
        assert_eq!(d.subagents, 1);
        assert_eq!(d.plan, Some(PlanDigest { done: 2, total: 4 }));
    }

    #[test]
    fn digest_records_browser_actions_with_targets_outcomes_and_ids() {
        // Q4 F5 (C-G1/C-G5): the digest keeps one metadata entry
        // per browser action — target, outcome, duration and the
        // correlation id that joins the timeout/recycle traces —
        // and never the text the model typed.
        let mut t = Trajectory::new("sess-browser");
        let snap = |elements: Value| {
            json!({
                "url": "https://example.com/shop",
                "title": "shop",
                "text": "shop page",
                "elements": elements,
                "correlation_id": "browser-rpc-7",
            })
            .to_string()
        };
        t.record_step_with_duration(
            "open the shop",
            Some("browser_open".into()),
            Some(json!({"url": "https://example.com/shop"})),
            Some(snap(json!([]))),
            Some(123),
        );
        t.record_step_with_duration(
            "click the no-op button",
            Some("browser_click".into()),
            Some(json!({"ref": "e2"})),
            Some(snap(
                json!([{"ref": "e2", "tag": "button", "label": "Do nothing"}]),
            )),
            Some(45),
        );
        t.record_step_with_duration(
            "type the password",
            Some("browser_type".into()),
            Some(json!({"ref": "e5", "text": "hunter2-secret"})),
            Some(snap(
                json!([{"ref": "e5", "tag": "input", "label": "Password"}]),
            )),
            Some(67),
        );
        t.record_step(
            "click, but the page hung",
            Some("browser_click".into()),
            Some(json!({"ref": "e2"})),
            Some(
                "Error: ACTION_TIMEOUT: the click timed out waiting for the page \
                 (correlation_id=browser-rpc-9) — the page may still be loading; \
                 use browser_wait or take a fresh snapshot, then retry"
                    .into(),
            ),
        );
        t.record_step(
            "open, but the sidecar never answered",
            Some("browser_open".into()),
            Some(json!({"url": "https://example.com/slow"})),
            Some(
                "Error: browser_open timed out after 90 seconds \
                 (correlation_id=browser-rpc-12) — the sidecar did not answer in time; \
                 the page may still be loading"
                    .into(),
            ),
        );
        t.record_step(
            "click, cut by the turn watchdog",
            Some("browser_click".into()),
            Some(json!({"ref": "e2"})),
            Some(
                "Error: tool 'browser_click' was cut by the turn watchdog \
                 (budget 600s) before it completed; its result, if any, was discarded."
                    .into(),
            ),
        );
        t.record_step(
            "wait for the confirmation text",
            Some("browser_wait".into()),
            Some(json!({"text": "Order confirmed"})),
            Some(snap(
                json!([{"ref": "e2", "tag": "button", "label": "Do nothing"}]),
            )),
        );
        t.record_step(
            "click again, refused by the repeat ladder",
            Some("browser_click".into()),
            Some(json!({"ref": "e2"})),
            Some(
                "Error: browser: REPEATED_NO_CHANGE: this exact action has already \
                 produced no visible change 2 times in a row — stop repeating it; \
                 pick a different element or try a different approach instead \
                 (correlation_id=browser-rpc-17)"
                    .into(),
            ),
        );
        t.record_step(
            "a non-browser tool",
            Some("file_read".into()),
            Some(json!({"path": "/tmp/a.txt"})),
            Some("contents".into()),
        );

        let d = t.digest(None, true, "ok");
        assert_eq!(d.browser_actions.len(), 8);

        let open = &d.browser_actions[0];
        assert_eq!(open.tool, "browser_open");
        assert_eq!(open.method, "open");
        assert_eq!(open.target.as_deref(), Some("https://example.com/shop"));
        assert_eq!(open.outcome, "ok");
        assert_eq!(open.duration_ms, Some(123));
        assert_eq!(open.correlation_id.as_deref(), Some("browser-rpc-7"));

        let click = &d.browser_actions[1];
        assert_eq!(click.method, "click");
        assert_eq!(click.target.as_deref(), Some("button|Do nothing"));
        assert_eq!(click.outcome, "ok");
        assert_eq!(click.duration_ms, Some(45));
        assert_eq!(click.correlation_id.as_deref(), Some("browser-rpc-7"));

        let typed = &d.browser_actions[2];
        assert_eq!(typed.target.as_deref(), Some("input|Password"));
        assert_eq!(typed.duration_ms, Some(67));
        // The typed text must not appear anywhere in the digest.
        let serialized = serde_json::to_string(&d).expect("digest serializes");
        assert!(
            !serialized.contains("hunter2-secret"),
            "digest must never carry typed text: {serialized}"
        );

        let hung = &d.browser_actions[3];
        assert_eq!(hung.outcome, "ACTION_TIMEOUT");
        assert_eq!(hung.correlation_id.as_deref(), Some("browser-rpc-9"));
        assert_eq!(hung.duration_ms, None);
        // The hung click's own observation is an error string, and
        // the most recent snapshot before it ([e5]) has no e2, so
        // the target falls back to the page URL.
        assert_eq!(
            hung.target.as_deref(),
            Some("https://example.com/shop")
        );

        let rust_timeout = &d.browser_actions[4];
        assert_eq!(rust_timeout.outcome, "TIMEOUT");
        assert_eq!(
            rust_timeout.correlation_id.as_deref(),
            Some("browser-rpc-12")
        );

        let cut = &d.browser_actions[5];
        assert_eq!(cut.outcome, "WATCHDOG_CUT");
        assert_eq!(cut.correlation_id, None);
        assert_eq!(cut.duration_ms, None);

        let wait = &d.browser_actions[6];
        assert_eq!(wait.method, "wait");
        assert_eq!(wait.target.as_deref(), Some("text:Order confirmed"));
        assert_eq!(wait.outcome, "ok");

        // The refused click: the "browser: " prefix must not hide
        // the code word, and the target resolves against the
        // turn's most recent snapshot (the wait's), which still
        // carries e2.
        let refused = &d.browser_actions[7];
        assert_eq!(refused.method, "click");
        assert_eq!(refused.outcome, "REPEATED_NO_CHANGE");
        assert_eq!(refused.target.as_deref(), Some("button|Do nothing"));
        assert_eq!(
            refused.correlation_id.as_deref(),
            Some("browser-rpc-17")
        );
    }

    #[test]
    fn digest_records_browser_scroll_actions() {
        // Q4 follow-up: a `browser_scroll` step must become a
        // digest entry like every other browser action — method
        // `scroll` (tool minus `browser_`), target = the page URL
        // (scroll carries no ref or typed text), outcome,
        // duration and correlation id. Recognition flows through
        // `BROWSER_TOOL_NAMES`, which now lists `browser_scroll`.
        let mut t = Trajectory::new("sess-scroll");
        let snap = |extra: Value| {
            let mut base = json!({
                "url": "https://example.com/long",
                "title": "long page",
                "text": "long page body",
                "elements": [{"ref": "e1", "tag": "a", "label": "Next"}],
                "correlation_id": "browser-rpc-21",
            });
            if let (Some(obj), Some(extra_obj)) =
                (base.as_object_mut(), extra.as_object())
            {
                for (k, v) in extra_obj {
                    obj.insert(k.clone(), v.clone());
                }
            }
            base.to_string()
        };
        t.record_step_with_duration(
            "open the long page",
            Some("browser_open".into()),
            Some(json!({"url": "https://example.com/long"})),
            Some(snap(json!({}))),
            Some(100),
        );
        t.record_step_with_duration(
            "scroll down to read more",
            Some("browser_scroll".into()),
            Some(json!({"direction": "down", "amount": 600})),
            Some(snap(json!({
                "scroll": {"direction": "down", "amount": 600},
                "change": {},
            }))),
            Some(33),
        );
        t.record_step(
            "scroll to the bottom, refused by the repeat ladder",
            Some("browser_scroll".into()),
            Some(json!({"direction": "bottom"})),
            Some(
                "Error: browser: REPEATED_NO_CHANGE: this exact action has already \
                 produced no visible change 2 times in a row — stop repeating it \
                 (correlation_id=browser-rpc-22)"
                    .into(),
            ),
        );
        t.record_step(
            "scroll, but the sidecar never answered",
            Some("browser_scroll".into()),
            Some(json!({"direction": "down"})),
            Some(
                "Error: browser_scroll timed out after 90 seconds \
                 (correlation_id=browser-rpc-23) — the sidecar did not answer in time"
                    .into(),
            ),
        );

        let d = t.digest(None, true, "ok");
        assert_eq!(d.browser_actions.len(), 4);

        let scroll = &d.browser_actions[1];
        assert_eq!(scroll.tool, "browser_scroll");
        assert_eq!(scroll.method, "scroll");
        assert_eq!(scroll.target.as_deref(), Some("https://example.com/long"));
        assert_eq!(scroll.outcome, "ok");
        assert_eq!(scroll.duration_ms, Some(33));
        assert_eq!(scroll.correlation_id.as_deref(), Some("browser-rpc-21"));

        // Error-string observation: target falls back to the
        // turn's most recent page URL, outcome keeps its code word.
        let refused = &d.browser_actions[2];
        assert_eq!(refused.tool, "browser_scroll");
        assert_eq!(refused.method, "scroll");
        assert_eq!(refused.target.as_deref(), Some("https://example.com/long"));
        assert_eq!(refused.outcome, "REPEATED_NO_CHANGE");
        assert_eq!(
            refused.correlation_id.as_deref(),
            Some("browser-rpc-22")
        );

        let timeout = &d.browser_actions[3];
        assert_eq!(timeout.method, "scroll");
        assert_eq!(timeout.outcome, "TIMEOUT");
        assert_eq!(
            timeout.correlation_id.as_deref(),
            Some("browser-rpc-23")
        );
    }

    #[test]
    fn digest_browser_actions_cap_at_twenty() {
        let mut t = Trajectory::new("sess-many-clicks");
        for i in 0..21 {
            t.record_step(
                "open",
                Some("browser_open".into()),
                Some(json!({"url": format!("https://example.com/p{i}")})),
                Some("{\"url\": \"https://example.com\"}".into()),
            );
        }
        let d = t.digest(None, true, "ok");
        assert_eq!(d.browser_actions.len(), MAX_DIGEST_BROWSER_ACTIONS);
        assert_eq!(d.browser_actions.len(), 20);
    }

    #[test]
    fn digest_without_browser_actions_omits_the_field() {
        let t = Trajectory::new("sess-empty");
        let d = t.digest(None, false, "error");
        assert!(d.browser_actions.is_empty());
        let v = serde_json::to_value(&d).expect("digest serializes");
        assert!(
            v.get("browser_actions").is_none(),
            "empty browser_actions must serialize absent, got: {v}"
        );
    }

    #[test]
    fn digest_without_plan_or_steps_is_empty_but_well_formed() {
        let t = Trajectory::new("sess-empty");
        let d = t.digest(None, false, "error");
        assert_eq!(d.steps, 0);
        assert!(d.tools_used.is_empty());
        assert!(d.files_touched.is_empty());
        assert!(d.urls_fetched.is_empty());
        assert!(d.errors.is_empty());
        assert_eq!(d.subagents, 0);
        assert_eq!(d.plan, None);
        // Serializes with the exact public key names; plan omitted.
        let v = serde_json::to_value(&d).unwrap();
        for key in [
            "session_id",
            "ts",
            "success",
            "stop_reason",
            "steps",
            "tools_used",
            "files_touched",
            "urls_fetched",
            "errors",
            "subagents",
        ] {
            assert!(v.get(key).is_some(), "missing key {key}");
        }
        assert!(v.get("plan").is_none());
        assert_eq!(v["tools_used"], json!([]));
    }

    #[test]
    fn digest_ignores_non_file_non_url_tool_args() {
        let mut t = Trajectory::new("sess-other");
        // A search query is not a fetched URL; a shell command string is
        // not a touched file.
        t.record_step(
            "search",
            Some("web_search".into()),
            Some(json!({"query": "https://not-a-fetch.example"})),
            Some("results".into()),
        );
        t.record_step(
            "shell",
            Some("shell_run".into()),
            Some(json!({"command": "cat /tmp/a.txt", "path": "/tmp/a.txt"})),
            Some("ok".into()),
        );
        let d = t.digest(None, true, "ok");
        assert!(d.urls_fetched.is_empty());
        assert!(d.files_touched.is_empty());
        assert_eq!(d.tools_used.len(), 2);
    }

    #[test]
    fn ledger_tracks_budget() {
        let mut l = TokenLedger::default();
        assert!(!l.budget_exceeded(100));
        l.record(60, 30);
        assert_eq!(l.total(), 90);
        assert!(!l.budget_exceeded(100));
        l.record(5, 10);
        assert!(l.budget_exceeded(100));
    }
}
