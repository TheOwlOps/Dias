//! Subagent spawning: delegate a self-contained subtask to a fresh ReAct
//! turn with isolated context (Claude Code's Agent-tool pattern).
//!
//! The parent turn calls `spawn_subagent` with a concrete `task` plus
//! optional `context` and an optional `deliverable` (the concrete output
//! expected). The subagent runs a brand-new [`crate::harness::react::ReActLoop`]:
//! it sees ONLY the task and the context — never the parent's history,
//! tool results, or system prompt. When it finishes, the parent receives
//! a structured RESULT CONTRACT (see [`SubagentReport`]): `{status,
//! summary, evidence: [{claim, verified}], errors}` — never the raw
//! transcript; every intermediate tool call and observation stays
//! inside the subagent's context. Evidence claims that are local file
//! paths are checked against the disk at assembly time (`verified`
//! true/false); all other claims stay `verified: null` (unchecked).
//! The contract is still model-REPORTED — the harness verifies only
//! path existence, not the truth of the summary.
//!
//! Anti-stupidity guards (a confused parent must not fork-bomb the model):
//! - max depth 2 — deeper `spawn_subagent` calls are refused, and the tool
//!   is hidden from schemas at max depth (defense in depth);
//! - 120s hard timeout per subagent turn;
//! - the task must be concrete (min length, no "help me" vagueness);
//! - context is capped at 2000 chars — the parent distills, never dumps.
//!
//! Background mode (`background: true`): the same validated run is
//! detached into a tokio task and tracked in the process-wide
//! [`JobStore`]; the parent gets `{subagent_id, status: "running"}`
//! immediately and polls with the `subagent_status` / `subagent_result`
//! / `subagent_list` tools. v1 limits: jobs are IN-MEMORY ONLY (they
//! die with the process) and there is no steer/resume — a job runs to
//! its timeout-bounded conclusion or not at all.

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde_json::Value;

use super::super::tools::{req_str, schema_of, Tool, ToolError};

/// Tool name as the model uses it. Single source of truth for the
/// interception in `react::execute_one`.
pub const TOOL_NAME: &str = "spawn_subagent";

/// Max nesting: parent (depth 0) → subagent (depth 1) → sub-subagent
/// (depth 2). A turn already at this depth may not spawn further.
pub const MAX_SUBAGENT_DEPTH: u8 = 2;
/// Hard deadline for one subagent turn.
pub const SUBAGENT_TIMEOUT_SECS: u64 = 120;
/// Subagents get a smaller turn budget than a full user turn: they do one
/// focused job, then report back.
pub const SUBAGENT_MAX_TURNS: usize = 6;
/// Minimum task length in chars — mirrors the DM task-specificity rule.
pub const MIN_TASK_CHARS: usize = 10;
/// The parent must distill background, not dump its whole context.
pub const MAX_CONTEXT_CHARS: usize = 2000;
/// Cap on the report's `summary` field (and on the raw text carried by
/// an unstructured fallback): a short summary, never the raw log.
pub const MAX_SUMMARY_CHARS: usize = 2000;
/// Cap on the optional `deliverable` brief field.
pub const MAX_DELIVERABLE_CHARS: usize = 1000;

/// Vague task phrases that get rejected. The parent must describe WHAT the
/// subagent should do, not just ask for help. Checked case-insensitively
/// as substrings (same list as the DM validator — kept local so the
/// harness does not depend on the groups module).
const VAGUE_PHRASES: &[&str] = &[
    "giúp tôi",
    "giup toi",
    "giúp mình",
    "làm giúp",
    "lam giup",
    "help me",
    "help pls",
    "help please",
    "please help",
    "làm hộ",
    "nhờ bạn",
    "can you help",
    "giúp với",
    "giup voi",
];

/// Validate a spawn request. Returns the (possibly truncated) context on
/// success, or a human-readable rejection reason the parent can act on.
///
/// Checks, in order:
/// 1. depth < MAX_SUBAGENT_DEPTH
/// 2. task specific enough (length + not vague)
/// 3. context truncated to MAX_CONTEXT_CHARS (never rejected — optional)
pub fn validate_subagent_request(
    depth: u8,
    task: &str,
    context: &str,
) -> Result<String, String> {
    if depth >= MAX_SUBAGENT_DEPTH {
        return Err(format!(
            "Subagent depth limit reached (depth {depth} of max {MAX_SUBAGENT_DEPTH}). \
             Do the remaining work yourself instead of delegating further."
        ));
    }
    let task_trimmed = task.trim();
    if task_trimmed.chars().count() < MIN_TASK_CHARS {
        return Err(format!(
            "Task too vague ({} chars, need at least {MIN_TASK_CHARS}). Describe exactly \
             WHAT the subagent should do, with WHAT input, and WHAT output format you expect.",
            task_trimmed.chars().count()
        ));
    }
    let task_lower = task_trimmed.to_lowercase();
    if VAGUE_PHRASES.iter().any(|p| task_lower.contains(p)) {
        return Err(
            "Task is too vague (\"help me\" style). Rewrite it as a concrete instruction: \
             WHAT to do, with WHAT input, and WHAT output format you expect back."
                .to_string(),
        );
    }
    let context_out = if context.chars().count() > MAX_CONTEXT_CHARS {
        let truncated: String = context.chars().take(MAX_CONTEXT_CHARS).collect();
        format!("{truncated}\n…[context truncated to {MAX_CONTEXT_CHARS} chars]")
    } else {
        context.trim().to_string()
    };
    Ok(context_out)
}

/// System prompt for a subagent turn: narrow, no chit-chat, report back
/// through the closing-report contract. The subagent never talks to
/// the user — only to its parent.
pub fn subagent_system_prompt() -> String {
    "You are a SUBAGENT — a focused worker spawned by another agent to do ONE concrete task.\n\
     Rules:\n\
     1. Do exactly the task given below. Do not wander into unrelated work.\n\
     2. You cannot see the parent's conversation or history — the task description \
     and background context are everything you know. If something is missing, say so \
     instead of guessing wildly.\n\
     3. Work efficiently: use tools, verify your result, then stop.\n\
     4. End your final message with a CLOSING REPORT in exactly this form: at most a \
     short prose line, then a fenced ```json block:\n\
     {\"status\": \"completed\" | \"partial\" | \"failed\", \"summary\": \"<what you did, \
     key results, and how the deliverable was met>\", \"evidence\": [\"<one checkable \
     claim per entry>\"], \"errors\": [\"<anything that went wrong>\"]}\n\
     The parent reads ONLY this block — make the summary self-contained. No greetings, \
     no fluff.\n\
     5. Evidence entries must be individually verifiable: a bare file path for each \
     file you created or changed, a URL for each page you fetched, a concrete value \
     for each result you computed. The harness checks path claims against the disk — \
     a claimed path that does not exist marks your report as unverified, so only \
     claim what is real. If the task states a deliverable, the summary must say how \
     the outcome meets it (or why it does not).\n\
     6. Reply in the same language as the task."
        .to_string()
}

/// Normalize the optional `deliverable` brief field: blank → `None`,
/// over-long → truncated to [`MAX_DELIVERABLE_CHARS`] with a marker.
pub fn normalize_deliverable(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() > MAX_DELIVERABLE_CHARS {
        let head: String = trimmed.chars().take(MAX_DELIVERABLE_CHARS).collect();
        Some(format!("{head}…"))
    } else {
        Some(trimmed.to_string())
    }
}

// ---------------------------------------------------------------------------
// Result contract
//
// The subagent's closing instruction (see `subagent_system_prompt`)
// asks it to end with a fenced JSON report. The harness extracts the
// LAST well-formed report block from the final answer and hands the
// parent a structured object:
//
//   { "status": "completed" | "partial" | "failed" | "unstructured",
//     "summary": string,
//     "evidence": [{ "claim": string, "verified": true | false | null }],
//     "errors": [string] }
//
// Fallbacks are honest by construction:
// - no block / malformed block → status "unstructured", summary = the
//   raw final text (capped like the old free-text summary), evidence
//   empty, and an `errors` entry saying no structured report was
//   produced, so the parent knows the summary is unverified prose;
// - a harness-known failure (turn error / timeout / unsuccessful
//   turn) OVERRIDES the model's self-reported status to "failed" and
//   prepends the harness's own error note — the model cannot grade
//   its own failed run as "completed";
// - evidence verification is existence-only: claims that resolve to
//   a local path get `verified` from the filesystem; everything else
//   is `null` (unchecked), never silently "true".
// ---------------------------------------------------------------------------

/// Most evidence entries kept from a closing report.
pub const MAX_EVIDENCE_ITEMS: usize = 10;
/// Cap on one evidence claim's length (chars).
pub const MAX_EVIDENCE_CLAIM_CHARS: usize = 300;
/// Most error entries kept from a closing report.
pub const MAX_REPORT_ERRORS: usize = 10;
/// Cap on one error entry's length (chars).
pub const MAX_REPORT_ERROR_CHARS: usize = 500;

/// The `errors` entry added when the subagent produced no parseable
/// closing report: the summary that follows is raw prose the parent
/// must treat as unverified.
const NO_REPORT_NOTE: &str = "no structured report — raw summary passed through unverified";

/// Outcome status of a subagent run, as reported to the parent.
/// The first three are model-reported (subject to the harness
/// failure override); `Unstructured` is harness-assigned when no
/// valid closing report was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportStatus {
    Completed,
    Partial,
    Failed,
    Unstructured,
}

impl ReportStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            ReportStatus::Completed => "completed",
            ReportStatus::Partial => "partial",
            ReportStatus::Failed => "failed",
            ReportStatus::Unstructured => "unstructured",
        }
    }

    /// Parse a MODEL-reported status. `unstructured` is harness-only
    /// and deliberately not accepted from a report block.
    fn parse(s: &str) -> Option<Self> {
        match s {
            "completed" => Some(ReportStatus::Completed),
            "partial" => Some(ReportStatus::Partial),
            "failed" => Some(ReportStatus::Failed),
            _ => None,
        }
    }
}

/// One evidence claim from the closing report, annotated by the
/// harness: `verified` is `Some(true/false)` only when the claim
/// resolved to a local path whose existence was actually checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceCheck {
    pub claim: String,
    pub verified: Option<bool>,
}

/// The structured result of one subagent run — the ONLY thing a
/// parent ever receives from a finished subagent (sync or background).
#[derive(Debug, Clone)]
pub struct SubagentReport {
    pub status: ReportStatus,
    pub summary: String,
    pub evidence: Vec<EvidenceCheck>,
    pub errors: Vec<String>,
}

impl SubagentReport {
    /// The wire shape handed to the parent (and stored in job results).
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "status": self.status.as_str(),
            "summary": self.summary,
            "evidence": self.evidence.iter().map(|e| serde_json::json!({
                "claim": e.claim,
                "verified": e.verified,
            })).collect::<Vec<_>>(),
            "errors": self.errors,
        })
    }

    /// The report as the JSON string a tool observation carries.
    pub fn to_wire(&self) -> String {
        self.to_json().to_string()
    }

    /// Whether the parent tool call should be flagged as an error:
    /// exactly when the run (per contract, after harness overrides)
    /// failed. Mirrors the old semantics — an unsuccessful or
    /// timed-out turn is an error — extended so a model-reported
    /// "failed" also counts.
    pub fn is_error(&self) -> bool {
        self.status == ReportStatus::Failed
    }
}

/// Truncate `text` to `max` chars, appending `notice` when cut.
fn truncate_with_notice(text: &str, max: usize, notice: &str) -> String {
    if text.chars().count() > max {
        let head: String = text.chars().take(max).collect();
        format!("{head}{notice}")
    } else {
        text.to_string()
    }
}

/// The report's `summary` field cap (the same cap the old free-text
/// summary had, notice included).
fn cap_summary(text: &str) -> String {
    truncate_with_notice(
        text,
        MAX_SUMMARY_CHARS,
        &format!("\n…[summary truncated to {MAX_SUMMARY_CHARS} chars]"),
    )
}

/// Contents of every fenced (```) block in `text`, in order. An
/// unterminated final fence yields no block.
fn fenced_blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            match current.take() {
                Some(done) => blocks.push(done),
                None => current = Some(String::new()),
            }
        } else if let Some(buf) = &mut current {
            buf.push_str(line);
            buf.push('\n');
        }
    }
    blocks
}

/// Pull a capped string list (`evidence` / `errors`) out of a report
/// object: non-array → empty, non-string entries dropped.
fn report_string_list(raw: Option<&Value>, max_items: usize, max_chars: usize) -> Vec<String> {
    let Some(items) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(Value::as_str)
        .take(max_items)
        .map(|s| truncate_with_notice(s.trim(), max_chars, "…"))
        .collect()
}

/// A closing report as extracted from the final answer, before
/// evidence checks and harness failure overrides.
struct RawReport {
    status: ReportStatus,
    summary: String,
    evidence_claims: Vec<String>,
    errors: Vec<String>,
}

/// Extract the closing report from the subagent's final answer.
///
/// Blocks are scanned LAST to FIRST; the first block that parses as a
/// JSON object carrying a `status` or `summary` key is the candidate.
/// A candidate is valid only with a parseable `status`
/// (completed/partial/failed) AND a string `summary` — an invalid
/// candidate means the model attempted a report and botched it, so
/// the result is "no report" rather than a hunt for an earlier,
/// superseded block. Non-report fenced blocks (code snippets) are
/// skipped by the scan.
fn extract_raw_report(final_answer: &str) -> Option<RawReport> {
    for block in fenced_blocks(final_answer).iter().rev() {
        let Ok(value) = serde_json::from_str::<Value>(block.trim()) else {
            continue;
        };
        let Some(obj) = value.as_object() else {
            continue;
        };
        if !obj.contains_key("status") && !obj.contains_key("summary") {
            continue;
        }
        let status = obj
            .get("status")
            .and_then(Value::as_str)
            .and_then(ReportStatus::parse)?;
        let summary = obj.get("summary").and_then(Value::as_str)?.to_string();
        return Some(RawReport {
            status,
            summary,
            evidence_claims: report_string_list(
                obj.get("evidence"),
                MAX_EVIDENCE_ITEMS,
                MAX_EVIDENCE_CLAIM_CHARS,
            ),
            errors: report_string_list(
                obj.get("errors"),
                MAX_REPORT_ERRORS,
                MAX_REPORT_ERROR_CHARS,
            ),
        });
    }
    None
}

/// Roots a RELATIVE evidence path is resolved against, in order: the
/// file tools' own root (where the subagent's writes actually landed),
/// then `$BOOM_HOME`, then the process working directory.
fn evidence_bases() -> Vec<std::path::PathBuf> {
    let mut bases = vec![
        crate::tools::fs::tools_root(),
        crate::server::state::boom_home_dir(),
    ];
    if let Ok(cwd) = std::env::current_dir() {
        bases.push(cwd);
    }
    bases.dedup();
    bases
}

/// Check one evidence claim against the disk. Returns `Some(true)` /
/// `Some(false)` ONLY when the claim is a plausible local path (see
/// [`check_evidence_claim_in`]); `None` — unchecked — for everything
/// else (URLs, prose, computed values).
pub fn check_evidence_claim(claim: &str) -> Option<bool> {
    check_evidence_claim_in(claim, &evidence_bases())
}

/// The resolution rules behind [`check_evidence_claim`], with the
/// relative-path bases injected for testability:
///
/// - contains `://` or any whitespace → not a bare path (a claim
///   must BE the path, not prose mentioning one) → `None`;
/// - `~/…` → under the user's home; `/…` → absolute; `C:\…`/`C:/…`
///   → absolute (Windows drive) — existence checked as-is;
/// - otherwise the claim must contain a path separator AND look
///   file-ish (final segment contains a `.`, or it ends in a
///   separator) to count as a path at all — bare words and bare
///   filenames stay unchecked rather than risk marking a computed
///   value "false"; a qualifying relative claim exists iff it
///   exists under ANY of `bases`.
fn check_evidence_claim_in(claim: &str, bases: &[std::path::PathBuf]) -> Option<bool> {
    use std::path::Path;
    let c = claim.trim();
    if c.is_empty() || c.contains("://") || c.chars().any(char::is_whitespace) {
        return None;
    }
    if let Some(rest) = c.strip_prefix("~/") {
        let home = dirs::home_dir()?;
        return Some(home.join(rest).exists());
    }
    if c.starts_with('/') {
        return Some(Path::new(c).exists());
    }
    let b = c.as_bytes();
    if b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b[2] == b'/' || b[2] == b'\\')
    {
        return Some(Path::new(c).exists());
    }
    let has_sep = c.contains('/') || c.contains('\\');
    if !has_sep {
        return None;
    }
    let last_segment = c.rsplit(['/', '\\']).next().unwrap_or("");
    let file_ish = last_segment.contains('.') || c.ends_with('/') || c.ends_with('\\');
    if !file_ish {
        return None;
    }
    Some(bases.iter().any(|base| base.join(c).exists()))
}

/// Build the result contract for one finished subagent run from its
/// final answer and the harness-known outcome (`success` = the turn
/// completed cleanly, `timed_out` = the 120s deadline hit). This is
/// the single assembly point behind BOTH the blocking `spawn_subagent`
/// return and the background job's stored result, so the two paths
/// can never drift apart.
pub fn build_subagent_report(final_answer: &str, success: bool, timed_out: bool) -> SubagentReport {
    let (status, summary, claims, mut errors) = match extract_raw_report(final_answer) {
        Some(raw) => (
            raw.status,
            cap_summary(&raw.summary),
            raw.evidence_claims,
            raw.errors,
        ),
        None => (
            ReportStatus::Unstructured,
            cap_summary(final_answer),
            Vec::new(),
            vec![NO_REPORT_NOTE.to_string()],
        ),
    };
    let mut status = status;
    // Harness override: a run the harness KNOWS failed cannot be
    // reported as anything but "failed", whatever the model claimed.
    let harness_note = if timed_out {
        Some(format!(
            "subagent timed out after {SUBAGENT_TIMEOUT_SECS}s — partial work may exist"
        ))
    } else if !success {
        Some("subagent turn failed".to_string())
    } else {
        None
    };
    if let Some(note) = harness_note {
        status = ReportStatus::Failed;
        errors.insert(0, note);
    }
    let evidence = claims
        .into_iter()
        .map(|claim| EvidenceCheck {
            verified: check_evidence_claim(&claim),
            claim,
        })
        .collect();
    SubagentReport {
        status,
        summary,
        evidence,
        errors,
    }
}

/// Session id for a subagent turn: isolated from the parent's session so
/// per-session memory and logs never mix.
pub fn subagent_session_id(parent_session: &str) -> String {
    let rand: String = uuid::Uuid::new_v4()
        .to_string()
        .chars()
        .take(8)
        .collect();
    format!("subagent_{parent_session}_{rand}")
}

// ---------------------------------------------------------------------------
// Background job registry (in-memory, process-wide)
// ---------------------------------------------------------------------------

/// How many jobs [`list_jobs`] returns at most (newest first).
pub const MAX_LISTED_JOBS: usize = 50;
/// Storage bound: when the registry grows past this, the oldest
/// FINISHED jobs are pruned on insert (running jobs are kept).
const MAX_STORED_JOBS: usize = 200;
/// Chars of the task kept as the job's human-readable digest.
const MAX_DIGEST_CHARS: usize = 80;

/// Lifecycle of one background subagent job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Running,
    Done,
    Failed,
}

impl JobStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            JobStatus::Running => "running",
            JobStatus::Done => "done",
            JobStatus::Failed => "failed",
        }
    }
}

/// One background subagent job. `result` holds the same result-contract
/// JSON a blocking `spawn_subagent` would have returned; `error` holds
/// the contract JSON of a failed run (turn error / timeout), never both.
#[derive(Debug, Clone)]
pub struct SubagentJob {
    pub id: String,
    pub status: JobStatus,
    /// One-line digest of the task (whitespace-folded, truncated).
    pub task_digest: String,
    /// Unix seconds when the job was registered.
    pub started_at: i64,
    /// Unix seconds when the job reached a terminal state.
    pub finished_at: Option<i64>,
    pub result: Option<String>,
    pub error: Option<String>,
}

impl SubagentJob {
    /// The status/list wire shape: identity, status, digest, times.
    /// `finished_at` is omitted while the job is still running.
    pub fn status_json(&self) -> Value {
        let mut obj = serde_json::json!({
            "subagent_id": self.id,
            "status": self.status.as_str(),
            "task": self.task_digest,
            "started_at": self.started_at,
        });
        if let Some(finished) = self.finished_at {
            obj["finished_at"] = serde_json::json!(finished);
        }
        obj
    }

    /// The stored result parsed back into the contract object, when
    /// the job finished with one (a stored value that lacks the
    /// contract's `status`/`summary` keys is not a contract → `None`).
    pub fn report_json(&self) -> Option<Value> {
        let raw = self.result.as_deref().or(self.error.as_deref())?;
        let value: Value = serde_json::from_str(raw).ok()?;
        let obj = value.as_object()?;
        if obj.contains_key("status") && obj.contains_key("summary") {
            Some(value)
        } else {
            None
        }
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn new_job_id() -> String {
    let rand: String = uuid::Uuid::new_v4()
        .to_string()
        .chars()
        .take(8)
        .collect();
    format!("subjob_{rand}")
}

/// One-line digest of a task for job listings: whitespace folded so a
/// multi-line task stays one line, capped at [`MAX_DIGEST_CHARS`].
fn task_digest(task: &str) -> String {
    let one_line = task.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() > MAX_DIGEST_CHARS {
        let head: String = one_line.chars().take(MAX_DIGEST_CHARS).collect();
        format!("{head}…")
    } else {
        one_line
    }
}

/// The job store behind the process-wide registry. A plain struct (not
/// just free functions over a static) so tests can exercise the store
/// in isolation without touching global state.
///
/// v1: purely in-memory. Jobs are lost when the process exits; there
/// is deliberately no persistence, steering, or resume.
struct JobStore {
    jobs: Mutex<Vec<SubagentJob>>,
}

impl JobStore {
    const fn new() -> Self {
        Self {
            jobs: Mutex::new(Vec::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<SubagentJob>> {
        // A poisoned lock (a panicking writer) must not wedge every
        // later status poll — recover the guard and carry on.
        self.jobs.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Register a fresh Running job for `task`; returns its id.
    fn insert(&self, task: &str) -> String {
        let id = new_job_id();
        let mut jobs = self.lock();
        // Prune the oldest finished jobs once past the storage bound.
        while jobs.len() >= MAX_STORED_JOBS {
            match jobs.iter().position(|j| j.status != JobStatus::Running) {
                Some(pos) => {
                    jobs.remove(pos);
                }
                None => break,
            }
        }
        jobs.push(SubagentJob {
            id: id.clone(),
            status: JobStatus::Running,
            task_digest: task_digest(task),
            started_at: now_secs(),
            finished_at: None,
            result: None,
            error: None,
        });
        id
    }

    /// Move a job to its terminal state. `summary` is the result
    /// contract JSON the subagent run produced (see
    /// [`build_subagent_report`]); it is stored as the result on
    /// success, as the error on failure.
    /// Unknown ids are ignored (the job may have been pruned).
    fn finish(&self, id: &str, summary: String, is_error: bool) {
        let mut jobs = self.lock();
        if let Some(job) = jobs.iter_mut().find(|j| j.id == id) {
            job.status = if is_error {
                JobStatus::Failed
            } else {
                JobStatus::Done
            };
            job.finished_at = Some(now_secs());
            if is_error {
                job.error = Some(summary);
            } else {
                job.result = Some(summary);
            }
        }
    }

    fn get(&self, id: &str) -> Option<SubagentJob> {
        self.lock().iter().find(|j| j.id == id).cloned()
    }

    /// Newest first, capped at [`MAX_LISTED_JOBS`].
    fn list(&self) -> Vec<SubagentJob> {
        self.lock()
            .iter()
            .rev()
            .take(MAX_LISTED_JOBS)
            .cloned()
            .collect()
    }
}

static JOB_STORE: JobStore = JobStore::new();

/// Register a background job (status `running`) and return its id.
/// Called by the ReAct loop when `spawn_subagent` runs with
/// `background: true`.
pub fn register_job(task: &str) -> String {
    JOB_STORE.insert(task)
}

/// Record the terminal outcome of a background job.
pub fn finish_job(id: &str, summary: String, is_error: bool) {
    JOB_STORE.finish(id, summary, is_error)
}

/// Snapshot of one job, if it exists.
pub fn job_snapshot(id: &str) -> Option<SubagentJob> {
    JOB_STORE.get(id)
}

/// Recent jobs, newest first (at most [`MAX_LISTED_JOBS`]).
pub fn list_jobs() -> Vec<SubagentJob> {
    JOB_STORE.list()
}

// ---------------------------------------------------------------------------
// `spawn_subagent` tool (registry schema only)
// ---------------------------------------------------------------------------

/// The `spawn_subagent` tool as the model sees it. Real execution is
/// intercepted by the ReAct loop (`react::execute_one`), which has the
/// harness pieces (LLM client, tool executor, schemas) a plain `Tool`
/// never gets. Direct dispatch through the registry — e.g. `/api/tools/run`
/// — is refused with a clear error instead of faking a subagent.
pub struct SpawnSubagent;

#[async_trait]
impl Tool for SpawnSubagent {
    fn name(&self) -> &str {
        TOOL_NAME
    }
    fn description(&self) -> &str {
        "Delegate ONE substantial subtask to a fresh subagent with isolated context. \
         The subagent sees ONLY your `task` + `context` (never your history), does the work, \
         and returns a structured RESULT CONTRACT: {status: \"completed\"|\"partial\"|\"failed\"|\"unstructured\", \
         summary, evidence: [{claim, verified}], errors}. `verified` is true/false ONLY for \
         evidence claims that are local file paths (checked against the disk by the harness); \
         null means the claim was not mechanically checked. \
         Use when a task is big enough to deserve its own working context: multi-file coding, \
         deep research, long test/debug cycles. Do NOT use for trivial one-tool jobs. \
         `task` MUST be concrete: what to do, input, expected output format (min 10 chars). \
         For consequential delegations, also set `deliverable` — the concrete output you \
         expect; the subagent's report summary must address it, which makes the result \
         checkable instead of a vague claim of success. \
         Note: tools the subagent calls (update_plan, remember_fact) act under YOUR \
         identity and session, not a separate one. \
         Max nesting depth 2; each subagent times out after 120s. \
         With `background: true` the call returns immediately with {subagent_id, status: \"running\"} \
         and the subagent works detached — poll `subagent_status` and fetch the same \
         contract with `subagent_result` (or rediscover the id via `subagent_list`). Default is blocking."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "task",
                    "string",
                    "CONCRETE instruction for the subagent: what to do, with what input, what output format (min 10 chars)",
                ),
                (
                    "context",
                    "string",
                    "Distilled background the subagent needs (optional, max 2000 chars). Never dump raw history.",
                ),
                (
                    "deliverable",
                    "string",
                    "The concrete output expected (optional, e.g. \"a markdown report at reports/audit.md listing every panic site\"). When set, the subagent's report summary must address it. Recommended for consequential delegations.",
                ),
                (
                    "background",
                    "boolean",
                    "true = run detached: returns {subagent_id, status: \"running\"} immediately; poll subagent_status / subagent_result for the outcome. Default false = block until the subagent finishes.",
                ),
            ],
            &["task"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let _ = req_str(&args, "task")?;
        Err(ToolError::Other(
            "spawn_subagent can only run inside an agent turn — \
             call it from the ReAct loop, not via direct tool dispatch."
                .to_string(),
        ))
    }
}

// ---------------------------------------------------------------------------
// Background-job tools (real registry tools over the process-wide store)
// ---------------------------------------------------------------------------

/// Look up a job for the poll tools: unknown ids are a clean
/// `NotFound` error, never a panic or a fake "running".
fn job_or_err(id: &str) -> Result<SubagentJob, ToolError> {
    job_snapshot(id).ok_or_else(|| {
        ToolError::NotFound(format!(
            "no subagent job '{id}' — ids come from spawn_subagent(background=true); \
             check subagent_list for recent jobs"
        ))
    })
}

/// `subagent_status`: cheap progress check for one background job.
pub struct SubagentStatus;

#[async_trait]
impl Tool for SubagentStatus {
    fn name(&self) -> &str {
        "subagent_status"
    }
    fn description(&self) -> &str {
        "Check one background subagent job (started with spawn_subagent background=true): \
         its status — running, done or failed — plus start/finish timestamps. \
         Once the job has finished, the result contract is included under `report`. \
         Cheap: poll this instead of blocking. Use subagent_result for the full outcome."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[(
                "id",
                "string",
                "The subagent_id returned by spawn_subagent(background=true)",
            )],
            &["id"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let id = req_str(&args, "id")?;
        let job = job_or_err(&id)?;
        let mut out = job.status_json();
        if let Some(report) = job.report_json() {
            out["report"] = report;
        }
        Ok(out)
    }
}

/// `subagent_result`: the final outcome of a background job.
pub struct SubagentResult;

#[async_trait]
impl Tool for SubagentResult {
    fn name(&self) -> &str {
        "subagent_result"
    }
    fn description(&self) -> &str {
        "Fetch the outcome of a background subagent job: {status: \"running\"} while it is \
         still working; once finished, the subagent's result contract under `report` \
         ({status, summary, evidence: [{claim, verified}], errors}) — the same contract a \
         blocking spawn_subagent returns. `verified` is true/false only for local-path \
         evidence claims the harness checked on disk; null means unchecked. The raw \
         contract JSON is also kept in `result` (or `error` for a failed run). \
         Unknown ids are an error — see subagent_list."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[(
                "id",
                "string",
                "The subagent_id returned by spawn_subagent(background=true)",
            )],
            &["id"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let id = req_str(&args, "id")?;
        let job = job_or_err(&id)?;
        let mut out = job.status_json();
        if let Some(result) = &job.result {
            out["result"] = serde_json::json!(result);
        }
        if let Some(error) = &job.error {
            out["error"] = serde_json::json!(error);
        }
        if let Some(report) = job.report_json() {
            out["report"] = report;
        }
        Ok(out)
    }
}

/// `subagent_list`: recent background jobs, newest first.
pub struct SubagentList;

#[async_trait]
impl Tool for SubagentList {
    fn name(&self) -> &str {
        "subagent_list"
    }
    fn description(&self) -> &str {
        "List recent background subagent jobs (newest first, max 50): subagent_id, status, \
         a one-line task digest and start time. Use it to rediscover the id of a job you \
         started earlier, then read it with subagent_result."
    }
    fn schema(&self) -> Value {
        schema_of(&[], &[])
    }
    async fn execute(&self, _args: Value) -> Result<Value, ToolError> {
        let jobs: Vec<Value> = list_jobs().iter().map(SubagentJob::status_json).collect();
        Ok(serde_json::json!({ "jobs": jobs, "count": jobs.len() }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depth_limit_refused() {
        let err = validate_subagent_request(MAX_SUBAGENT_DEPTH, "do the thing properly", "")
            .unwrap_err();
        assert!(err.contains("depth limit"));
        // One below the max is fine.
        assert!(validate_subagent_request(MAX_SUBAGENT_DEPTH - 1, "do the thing properly", "").is_ok());
    }

    #[test]
    fn vague_tasks_rejected() {
        for vague in [
            "help me",
            "giúp tôi với",
            "short",
            "   ",
            "can you help me with this thing",
        ] {
            assert!(
                validate_subagent_request(0, vague, "").is_err(),
                "should reject: {vague}"
            );
        }
        assert!(validate_subagent_request(
            0,
            "Refactor crates/boom-core/src/tools/fs.rs: split FileRead into its own module",
            ""
        )
        .is_ok());
    }

    #[test]
    fn context_truncated_not_rejected() {
        let long = "x".repeat(MAX_CONTEXT_CHARS + 500);
        let out = validate_subagent_request(0, "a concrete task description here", &long).unwrap();
        assert!(out.contains("truncated"));
        assert!(out.chars().count() <= MAX_CONTEXT_CHARS + 100);
    }

    #[test]
    fn report_extracts_wellformed_block() {
        let answer = "Did the work.\n```json\n{\n  \"status\": \"completed\",\n  \
                      \"summary\": \"counted 42 files in src\",\n  \
                      \"evidence\": [\"https://example.com/spec\", \"the count is 42\"],\n  \
                      \"errors\": []\n}\n```";
        let report = build_subagent_report(answer, true, false);
        assert_eq!(report.status, ReportStatus::Completed);
        assert_eq!(report.summary, "counted 42 files in src");
        assert!(!report.is_error());
        // Neither claim is a local path: both stay unchecked (null).
        assert_eq!(report.evidence.len(), 2);
        assert!(report.evidence.iter().all(|e| e.verified.is_none()));
        assert!(report.errors.is_empty());
        // Wire shape carries the contract fields verbatim.
        let wire = report.to_json();
        assert_eq!(wire["status"], "completed");
        assert_eq!(wire["evidence"][0]["claim"], "https://example.com/spec");
        assert_eq!(wire["evidence"][0]["verified"], Value::Null);
    }

    #[test]
    fn report_missing_block_is_unstructured() {
        let report = build_subagent_report("just some prose answer", true, false);
        assert_eq!(report.status, ReportStatus::Unstructured);
        assert_eq!(report.summary, "just some prose answer");
        assert!(report.evidence.is_empty());
        assert_eq!(report.errors.len(), 1);
        assert!(report.errors[0].contains("no structured report"));
        assert!(!report.is_error());
    }

    #[test]
    fn report_malformed_block_is_unstructured_and_keeps_text() {
        let answer = "attempted a report:\n```json\n{\"status\": \"completed\", \"summary\": }\n```";
        let report = build_subagent_report(answer, true, false);
        assert_eq!(report.status, ReportStatus::Unstructured);
        // The raw text survives as the summary — nothing is lost.
        assert!(report.summary.contains("\"summary\": }"));
        assert!(report.errors[0].contains("no structured report"));
    }

    #[test]
    fn report_last_block_wins() {
        let answer = "```json\n{\"status\": \"partial\", \"summary\": \"first draft\", \"evidence\": [], \"errors\": []}\n```\n\
                      correcting myself:\n```json\n{\"status\": \"completed\", \"summary\": \"final version\", \"evidence\": [], \"errors\": []}\n```";
        let report = build_subagent_report(answer, true, false);
        assert_eq!(report.status, ReportStatus::Completed);
        assert_eq!(report.summary, "final version");
    }

    #[test]
    fn report_skips_non_report_fences() {
        // A trailing code sample must not shadow a real report block.
        let answer = "```json\n{\"status\": \"completed\", \"summary\": \"real report\", \"evidence\": [], \"errors\": []}\n```\n\
                      Example output:\n```\n{\"unrelated\": true}\n```";
        let report = build_subagent_report(answer, true, false);
        assert_eq!(report.status, ReportStatus::Completed);
        assert_eq!(report.summary, "real report");
    }

    #[test]
    fn report_summary_capped() {
        let long_summary = "y".repeat(MAX_SUMMARY_CHARS + 500);
        let answer = format!(
            "```json\n{{\"status\": \"completed\", \"summary\": \"{long_summary}\", \"evidence\": [], \"errors\": []}}\n```"
        );
        let report = build_subagent_report(&answer, true, false);
        assert!(report.summary.contains("truncated"));
        assert!(report.summary.chars().count() <= MAX_SUMMARY_CHARS + 60);
        // The unstructured fallback caps the raw text the same way.
        let raw = build_subagent_report(&"z".repeat(MAX_SUMMARY_CHARS + 500), true, false);
        assert_eq!(raw.status, ReportStatus::Unstructured);
        assert!(raw.summary.contains("truncated"));
        assert!(raw.summary.chars().count() <= MAX_SUMMARY_CHARS + 60);
    }

    #[test]
    fn report_harness_failure_overrides_model_status() {
        let answer = "```json\n{\"status\": \"completed\", \"summary\": \"all good\", \"evidence\": [], \"errors\": []}\n```";
        // Turn failed at the harness level: the model's "completed"
        // cannot stand.
        let report = build_subagent_report(answer, false, false);
        assert_eq!(report.status, ReportStatus::Failed);
        assert!(report.is_error());
        assert_eq!(report.errors[0], "subagent turn failed");
        assert_eq!(report.summary, "all good");
        // Timeout likewise, with the timeout as the lead error.
        let report = build_subagent_report("", false, true);
        assert_eq!(report.status, ReportStatus::Failed);
        assert!(report.errors[0].contains("timed out"));
    }

    #[test]
    fn evidence_check_marks_paths_and_skips_the_rest() {
        // A real temp file, claimed by absolute path → verified true.
        let dir = std::env::temp_dir().join(format!(
            "boom_evidence_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("made_it.txt");
        std::fs::write(&file, "x").unwrap();
        let abs = file.to_string_lossy().to_string();
        assert_eq!(check_evidence_claim(&abs), Some(true));
        // Same directory, never created → verified false.
        let missing = dir.join("never_made.txt").to_string_lossy().to_string();
        assert_eq!(check_evidence_claim(&missing), Some(false));
        // Relative claim resolved against an injected base.
        let bases = vec![dir.clone()];
        assert_eq!(
            check_evidence_claim_in("made_it.txt", &bases),
            None,
            "bare filenames stay unchecked"
        );
        assert_eq!(check_evidence_claim_in("./made_it.txt", &bases), Some(true));
        assert_eq!(check_evidence_claim_in("sub/made_it.txt", &bases), Some(false));
        // URLs, prose and computed values are not paths → unchecked.
        assert_eq!(check_evidence_claim("https://example.com/a/b.txt"), None);
        assert_eq!(check_evidence_claim("the total comes to 42 items"), None);
        assert_eq!(check_evidence_claim("42"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn deliverable_normalization() {
        assert_eq!(normalize_deliverable("   "), None);
        assert_eq!(normalize_deliverable(""), None);
        assert_eq!(
            normalize_deliverable("  a report at out.md  ").as_deref(),
            Some("a report at out.md")
        );
        let long = "d".repeat(MAX_DELIVERABLE_CHARS + 50);
        let out = normalize_deliverable(&long).unwrap();
        assert!(out.chars().count() <= MAX_DELIVERABLE_CHARS + 1);
        assert!(out.ends_with('…'));
    }

    #[test]
    fn session_id_isolated_and_unique() {
        let a = subagent_session_id("botmsg_1");
        let b = subagent_session_id("botmsg_1");
        assert!(a.starts_with("subagent_botmsg_1_"));
        assert_ne!(a, b);
    }

    #[tokio::test]
    async fn direct_dispatch_refuses_honestly() {
        let err = SpawnSubagent
            .execute(serde_json::json!({"task": "do a concrete thing here"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("inside an agent turn"));
    }

    #[test]
    fn spawn_schema_advertises_background_flag() {
        let schema = SpawnSubagent.schema();
        let props = &schema["properties"];
        assert!(props.get("background").is_some());
        assert_eq!(props["background"]["type"], "boolean");
        // The optional deliverable brief field is advertised too.
        assert!(props.get("deliverable").is_some());
        assert_eq!(props["deliverable"]["type"], "string");
        // Only `task` is required — background/deliverable stay optional.
        assert_eq!(schema["required"], serde_json::json!(["task"]));
    }

    #[tokio::test]
    async fn job_result_carries_the_contract() {
        // A background job finished with a contract (exactly what the
        // detached run stores) surfaces the same structured shape a
        // blocking spawn returns — via `report` on BOTH poll tools.
        let id = register_job("Contract shape probe for background jobs");
        let report = build_subagent_report(
            "done\n```json\n{\"status\": \"completed\", \"summary\": \"made 3 files\", \
             \"evidence\": [\"https://example.com/fetched\"], \"errors\": []}\n```",
            true,
            false,
        );
        finish_job(&id, report.to_wire(), false);

        let out = SubagentResult
            .execute(serde_json::json!({"id": id}))
            .await
            .unwrap();
        assert_eq!(out["status"], "done");
        assert_eq!(out["report"]["status"], "completed");
        assert_eq!(out["report"]["summary"], "made 3 files");
        assert_eq!(out["report"]["evidence"][0]["verified"], Value::Null);
        // The raw contract JSON remains available under `result`.
        assert!(out["result"].as_str().unwrap().contains("made 3 files"));

        let status = SubagentStatus
            .execute(serde_json::json!({"id": id}))
            .await
            .unwrap();
        assert_eq!(status["report"]["status"], "completed");

        // A job whose stored text is NOT a contract gets no `report`.
        let plain = register_job("Plain text probe for background jobs");
        finish_job(&plain, "probe finished cleanly".to_string(), false);
        let out = SubagentResult
            .execute(serde_json::json!({"id": plain}))
            .await
            .unwrap();
        assert!(out.get("report").is_none());
        assert_eq!(out["result"], "probe finished cleanly");
    }

    #[test]
    fn job_store_lifecycle_running_done_failed() {
        let store = JobStore::new();
        let id_ok = store.insert("Audit the parser module for panics");
        let id_bad = store.insert("Compile the release binary and report");
        let fresh = store.get(&id_ok).unwrap();
        assert_eq!(fresh.status, JobStatus::Running);
        assert!(fresh.finished_at.is_none());
        assert!(fresh.result.is_none() && fresh.error.is_none());
        assert!(fresh.task_digest.contains("Audit the parser"));

        store.finish(&id_ok, "found 2 panics".to_string(), false);
        let done = store.get(&id_ok).unwrap();
        assert_eq!(done.status, JobStatus::Done);
        assert_eq!(done.result.as_deref(), Some("found 2 panics"));
        assert!(done.error.is_none());
        assert!(done.finished_at.unwrap() >= done.started_at);

        store.finish(&id_bad, "[subagent turn failed] boom".to_string(), true);
        let failed = store.get(&id_bad).unwrap();
        assert_eq!(failed.status, JobStatus::Failed);
        assert_eq!(failed.error.as_deref(), Some("[subagent turn failed] boom"));
        assert!(failed.result.is_none());

        // Unknown ids snapshot to None; finishing one is a no-op.
        assert!(store.get("subjob_nope").is_none());
        store.finish("subjob_nope", "x".to_string(), false);
    }

    #[test]
    fn job_store_list_newest_first_and_capped() {
        let store = JobStore::new();
        let mut ids = Vec::new();
        for i in 0..(MAX_LISTED_JOBS + 10) {
            ids.push(store.insert(&format!("Background task number {i} for the cap test")));
        }
        let listed = store.list();
        assert_eq!(listed.len(), MAX_LISTED_JOBS);
        // Newest first: the last inserted job leads the list.
        assert_eq!(listed[0].id, *ids.last().unwrap());
        assert_eq!(listed[MAX_LISTED_JOBS - 1].id, ids[ids.len() - MAX_LISTED_JOBS]);
    }

    #[test]
    fn task_digest_folds_whitespace_and_truncates() {
        let d = task_digest("  line one\nline   two\tthree ");
        assert_eq!(d, "line one line two three");
        let long = task_digest(&"word ".repeat(40));
        assert!(long.chars().count() <= MAX_DIGEST_CHARS + 1);
        assert!(long.ends_with('…'));
    }

    #[tokio::test]
    async fn job_tools_track_a_registered_job() {
        // Global store, but assertions keyed to this test's unique job.
        let id = register_job("Unique lifecycle probe task for the tools test");
        let status = SubagentStatus
            .execute(serde_json::json!({"id": id}))
            .await
            .unwrap();
        assert_eq!(status["status"], "running");
        assert_eq!(status["subagent_id"], id);
        assert!(status.get("finished_at").is_none());

        // Still running: result reports the state, not a fake summary.
        let running = SubagentResult
            .execute(serde_json::json!({"id": id}))
            .await
            .unwrap();
        assert_eq!(running["status"], "running");
        assert!(running.get("result").is_none());

        finish_job(&id, "probe finished cleanly".to_string(), false);
        let done = SubagentResult
            .execute(serde_json::json!({"id": id}))
            .await
            .unwrap();
        assert_eq!(done["status"], "done");
        assert_eq!(done["result"], "probe finished cleanly");
        assert!(done["finished_at"].as_i64().unwrap() >= done["started_at"].as_i64().unwrap());

        // The list surfaces the job (it is among the most recent).
        let list = SubagentList.execute(serde_json::json!({})).await.unwrap();
        assert!(list["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|j| j["subagent_id"] == id));

        // Unknown ids error cleanly on both poll tools.
        for tool_err in [
            SubagentStatus
                .execute(serde_json::json!({"id": "subjob_missing42"}))
                .await
                .unwrap_err(),
            SubagentResult
                .execute(serde_json::json!({"id": "subjob_missing42"}))
                .await
                .unwrap_err(),
        ] {
            assert!(
                tool_err.to_string().contains("no subagent job"),
                "got: {tool_err}"
            );
        }
    }
}
