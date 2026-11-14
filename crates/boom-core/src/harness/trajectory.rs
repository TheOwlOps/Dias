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
        self.counter += 1;
        self.steps.push(TrajectoryStep {
            step_id: self.counter,
            thought: thought.into(),
            action_tool: tool,
            action_args: args,
            observation,
            timestamp: now_secs(),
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

        for step in &self.steps {
            let Some(tool) = step.action_tool.as_deref() else {
                continue;
            };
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
            plan,
            ticket_id: None,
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
        let dir = std::env::temp_dir().join("boom_harness_test_traj");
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
