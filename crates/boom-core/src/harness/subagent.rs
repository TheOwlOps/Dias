//! Subagent spawning: delegate a self-contained subtask to a fresh ReAct
//! turn with isolated context (Claude Code's Agent-tool pattern).
//!
//! The parent turn calls `spawn_subagent` with a concrete `task` plus
//! optional `context`. The subagent runs a brand-new [`crate::harness::react::ReActLoop`]:
//! it sees ONLY the task and the context — never the parent's history,
//! tool results, or system prompt. When it finishes, only a short summary
//! (~2000 chars) returns to the parent; every intermediate tool call and
//! observation stays inside the subagent's context.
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
/// What comes back to the parent: a short summary, never the raw log.
pub const MAX_SUMMARY_CHARS: usize = 2000;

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
/// concisely. The subagent never talks to the user — only to its parent.
pub fn subagent_system_prompt() -> String {
    "You are a SUBAGENT — a focused worker spawned by another agent to do ONE concrete task.\n\
     Rules:\n\
     1. Do exactly the task given below. Do not wander into unrelated work.\n\
     2. You cannot see the parent's conversation or history — the task description \
     and background context are everything you know. If something is missing, say so \
     instead of guessing wildly.\n\
     3. Work efficiently: use tools, verify your result, then stop.\n\
     4. Your final message is a CONCISE SUMMARY for the parent agent (what you did, \
     key results, file paths changed, any errors). No greetings, no fluff.\n\
     5. Reply in the same language as the task."
        .to_string()
}

/// Build the summary returned to the parent: the subagent's final answer,
/// truncated to [`MAX_SUMMARY_CHARS`] with a clear notice. A failed turn
/// keeps its error so the parent knows what went wrong.
pub fn summarize_subagent_result(final_answer: &str, success: bool, timed_out: bool) -> String {
    let mut summary = if timed_out {
        format!(
            "[subagent timed out after {SUBAGENT_TIMEOUT_SECS}s — partial work may exist] {final_answer}"
        )
    } else if success {
        final_answer.to_string()
    } else {
        format!("[subagent turn failed] {final_answer}")
    };
    if summary.chars().count() > MAX_SUMMARY_CHARS {
        let truncated: String = summary.chars().take(MAX_SUMMARY_CHARS).collect();
        summary = format!("{truncated}\n…[summary truncated to {MAX_SUMMARY_CHARS} chars]");
    }
    summary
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

/// One background subagent job. `result` holds the same summary text a
/// blocking `spawn_subagent` would have returned; `error` holds the
/// summary of a failed run (turn error / timeout), never both.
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

    /// Move a job to its terminal state. `summary` is the text the
    /// subagent run produced (see [`summarize_subagent_result`]); it is
    /// stored as the result on success, as the error on failure.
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
         and returns a concise summary (~2000 chars). \
         Use when a task is big enough to deserve its own working context: multi-file coding, \
         deep research, long test/debug cycles. Do NOT use for trivial one-tool jobs. \
         `task` MUST be concrete: what to do, input, expected output format (min 10 chars). \
         Max nesting depth 2; each subagent times out after 120s. \
         With `background: true` the call returns immediately with {subagent_id, status: \"running\"} \
         and the subagent works detached — poll `subagent_status` and fetch the summary with \
         `subagent_result` (or rediscover the id via `subagent_list`). Default is blocking."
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
         Cheap: poll this instead of blocking. Use subagent_result for the final summary."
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
        Ok(job_or_err(&id)?.status_json())
    }
}

/// `subagent_result`: the final summary of a background job.
pub struct SubagentResult;

#[async_trait]
impl Tool for SubagentResult {
    fn name(&self) -> &str {
        "subagent_result"
    }
    fn description(&self) -> &str {
        "Fetch the outcome of a background subagent job: {status: \"running\"} while it is \
         still working; once done, the subagent's summary in `result`; once failed, the \
         failure in `error`. Unknown ids are an error — see subagent_list."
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
    fn summary_truncates_long_answers() {
        let long = "y".repeat(MAX_SUMMARY_CHARS + 100);
        let out = summarize_subagent_result(&long, true, false);
        assert!(out.contains("truncated"));
        assert!(out.chars().count() <= MAX_SUMMARY_CHARS + 100);
        // Failures keep their marker.
        let out = summarize_subagent_result("boom", false, false);
        assert!(out.contains("[subagent turn failed]"));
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
        // Only `task` is required — background must stay optional.
        assert_eq!(schema["required"], serde_json::json!(["task"]));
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
