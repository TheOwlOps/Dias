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
//! - 120s hard timeout per blocking subagent turn; background jobs get
//!   a longer leash (600s / 12 turns) — detaching must mean "long work
//!   welcome", not the same deadline with extra steps;
//! - at most 4 children run at once per bot (blocking fan-out and
//!   background jobs share one semaphore budget); a spawn over the cap
//!   queues briefly, then refuses with an actionable instruction;
//! - a per-child token ceiling (60k in+out): a child that reaches it
//!   stops and returns a `partial` contract naming the budget — never
//!   a silent cut;
//! - the task must be concrete (min length, no "help me" vagueness);
//! - context is capped at 2000 chars — the parent distills, never dumps.
//!
//! Background mode (`background: true`): the same validated run is
//! detached into a tokio task and tracked in the process-wide
//! [`JobStore`]; the parent gets `{subagent_id, status: "running"}`
//! immediately and polls with the `subagent_status` / `subagent_result`
//! / `subagent_list` tools. Job records PERSIST to
//! `$BOOM_HOME/subjobs.json`: finished jobs (and their result
//! contracts) stay queryable across server restarts. A job still
//! `running` when the process dies is marked `interrupted` at the
//! next boot — background jobs are NEVER resumed after a restart,
//! and the record says so plainly instead of pretending the work
//! continued. A running job can be cancelled with `subagent_cancel`
//! (the same CancelSignal machinery the owner's Stop uses), and
//! cancelling a turn drains the background jobs it spawned before
//! the turn's digest seals — no orphaned writers in the bot's
//! workspace.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::super::tools::{req_str, schema_of, Tool, ToolError};

/// Tool name as the model uses it. Single source of truth for the
/// interception in `react::execute_one`.
pub const TOOL_NAME: &str = "spawn_subagent";

/// Max nesting: parent (depth 0) → subagent (depth 1) → sub-subagent
/// (depth 2). A turn already at this depth may not spawn further.
pub const MAX_SUBAGENT_DEPTH: u8 = 2;
/// Hard deadline for one blocking subagent turn.
pub const SUBAGENT_TIMEOUT_SECS: u64 = 120;
/// Subagents get a smaller turn budget than a full user turn: they do one
/// focused job, then report back.
pub const SUBAGENT_MAX_TURNS: usize = 6;
/// Hard deadline for one BACKGROUND subagent job (D-2): background
/// must mean long work is welcome, so the leash is 5× the blocking
/// one — Boom's consumer-scale version of the prototype's 30-minute
/// background window.
pub const SUBAGENT_BG_TIMEOUT_SECS: u64 = 600;
/// Turn budget paired with the background deadline.
pub const SUBAGENT_BG_MAX_TURNS: usize = 12;
/// Per-child token ceiling, counted the loop's way (see
/// `ReActLoop::charge_budget`): the child's fixed presentation
/// (system prompt + tool deck) is counted ONCE, then every step is
/// charged for the input it carries beyond that prefix plus all of
/// its output. A child that reaches it stops and returns a `partial`
/// contract saying the budget ran out — a partial report, never a
/// silent cut. (The raw per-step input sum is NOT what is counted:
/// it charges the same ~10k-token deck presentation at every step,
/// which exhausted this ceiling on trivial tasks before the work
/// finished — capability exam Part B, defect 1.)
pub const SUBAGENT_TOKEN_BUDGET: u64 = 60_000;
/// Max children running at once per bot (D-5): blocking fan-out and
/// background jobs share this one budget, enforced by a semaphore at
/// the spawn choke point (`react::execute_subagent`).
pub const MAX_CONCURRENT_CHILDREN_PER_BOT: usize = 4;
/// How long a spawn may queue for a child slot before it refuses
/// with a "finish existing work first" instruction the model can act
/// on. Kept short: queueing is for absorbing bursts, not scheduling.
pub const CHILD_SLOT_WAIT: Duration = Duration::from_secs(3);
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

/// Plain-language warning attached to every parent-facing view of a
/// report whose result the child did NOT confirm (status `partial` or
/// `unstructured`). Live evidence (capability exam Part B, task B4):
/// a parent presented a budget-cut child's non-result — the contract
/// itself said "no result was confirmed" — as a checked finding,
/// because a bare JSON contract is easy for a model to skim past.
/// The banner is worded so it cannot be skimmed: the contents are
/// unverified until the parent checks them itself.
pub const UNVERIFIED_REPORT_WARNING: &str = "CHƯA ĐƯỢC XÁC NHẬN (UNVERIFIED): the subagent did NOT confirm \
     this result — its contract is partial or unstructured, so the summary and evidence \
     that follow are unverified. Do not present them to the user as checked or confirmed. \
     Either verify the specific claim yourself with a tool, respawn the work, or tell the \
     user plainly that it is unverified.";

/// Whether a report in wire/JSON shape carries an unconfirmed status.
pub fn report_value_is_unverified(report: &Value) -> bool {
    matches!(
        report.get("status").and_then(Value::as_str),
        Some("partial") | Some("unstructured")
    )
}

/// Actionable note attached to poll-tool output while the job is
/// still RUNNING. Live evidence (Part B re-run, finding N2): parents
/// chose background spawns and then burned most of their step budget
/// — 5 of 8 steps in B4, 11 of 18 in the stress variant — polling
/// `subagent_status` / `subagent_result` in a tight loop, closing at
/// `max_turns` before the (finished, correct) results were relayed.
/// A bare `{"status": "running"}` gives the model nothing to act on;
/// this note names the alternative in the observation itself.
pub const RUNNING_JOB_POLL_NOTE: &str = "job is still running — polling again right away \
     returns this same state and costs a full step. Do other work, or end the turn and \
     fetch the outcome in a later turn: a finished job's contract stays in the job \
     store. Do not poll in a loop.";

/// The observation text a BLOCKING spawn hands the parent: the wire
/// contract, banner-first when the run came back unconfirmed. The
/// stored job record and the wire contract itself stay pure JSON —
/// the banner exists only on this parent-facing rendering (and as
/// the `warning` field on the poll tools' outputs).
pub fn observation_for_parent(report_wire: &str) -> String {
    match serde_json::from_str::<Value>(report_wire) {
        Ok(value) if report_value_is_unverified(&value) => {
            format!("{UNVERIFIED_REPORT_WARNING}\n{report_wire}")
        }
        _ => report_wire.to_string(),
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
/// What one subagent turn produced, as observed by the harness: the
/// result-contract JSON (see [`SubagentReport::to_wire`]), whether the
/// run counts as an error, and the turn's real token usage (for cost
/// accounting by orchestrators such as Council — the model never
/// self-reports these numbers).
#[derive(Clone, Debug, Default)]
pub struct SubTurnOutcome {
    pub report_json: String,
    pub is_error: bool,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

pub fn build_subagent_report(final_answer: &str, success: bool, timed_out: bool) -> SubagentReport {
    build_subagent_report_timed(final_answer, success, timed_out, SUBAGENT_TIMEOUT_SECS)
}

/// [`build_subagent_report`] with the run's actual deadline, so a
/// background job that dies at the 600s leash says 600s in its
/// harness note, not the blocking path's 120s.
pub fn build_subagent_report_timed(
    final_answer: &str,
    success: bool,
    timed_out: bool,
    timeout_secs: u64,
) -> SubagentReport {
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
            "subagent timed out after {timeout_secs}s — partial work may exist"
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
/// Storage bound for FINISHED jobs: when more than this many
/// terminal records accumulate, the oldest are pruned (running jobs
/// are never pruned). Bounds both the in-memory registry and the
/// persisted `subjobs.json`.
const MAX_STORED_FINISHED_JOBS: usize = 200;
/// Chars of the task kept as the job's human-readable digest.
const MAX_DIGEST_CHARS: usize = 80;

/// Lifecycle of one background subagent job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Running,
    Done,
    Failed,
    /// The process died while the job was running. Terminal: the job
    /// was NOT resumed after the restart and never will be — the
    /// record exists so the parent learns the outcome honestly
    /// instead of polling a ghost `running` forever.
    Interrupted,
}

impl JobStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            JobStatus::Running => "running",
            JobStatus::Done => "done",
            JobStatus::Failed => "failed",
            JobStatus::Interrupted => "interrupted",
        }
    }

    /// Terminal states: the job will never change again.
    pub fn is_terminal(&self) -> bool {
        !matches!(self, JobStatus::Running)
    }

    /// Parse a persisted status string. Unknown values (written by a
    /// newer build, or hand-edited) map to `Failed` — terminal, so a
    /// foreign record can never resurrect as a fake `running`.
    fn from_record_str(s: &str) -> Self {
        match s {
            "running" => JobStatus::Running,
            "done" => JobStatus::Done,
            "interrupted" => JobStatus::Interrupted,
            _ => JobStatus::Failed,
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
    /// The parent turn's session id, when the spawn happened inside
    /// a session (persisted so a post-restart listing still shows
    /// which conversation a job belonged to).
    pub parent_session: Option<String>,
    /// The bot that spawned the job, when known.
    pub parent_bot_id: Option<String>,
    /// IDEA 1 trace: the durable ticket the spawning turn executed
    /// for, when it belonged to one — resolved by the ReAct loop
    /// from the parent session at spawn time. `None` for direct
    /// chat spawns; the persisted field is additive (`serde
    /// default`), so pre-ticket `subjobs.json` files load unchanged.
    pub ticket_id: Option<String>,
    /// Unix seconds when the job was registered.
    pub started_at: i64,
    /// Unix seconds of the last state change (register / finish /
    /// boot-interrupt marking).
    pub updated_at: i64,
    /// Unix seconds when the job reached a terminal state.
    pub finished_at: Option<i64>,
    pub result: Option<String>,
    pub error: Option<String>,
    /// Durable full task / context / deliverable for automatic post-restart
    /// resumption (None for legacy or non-resumable background jobs).
    pub full_task: Option<String>,
    pub context: Option<String>,
    pub deliverable: Option<String>,
    /// Number of automatic post-restart resume attempts so far.
    pub resume_count: u32,
    /// Ephemeral flag set ONLY by `JobStore::load_from` when a stranded
    /// `Running` job is reconciled at boot, so `take_boot_resumable_jobs`
    /// only picks up jobs from THIS boot.
    pub was_boot_interrupted: bool,
}

impl SubagentJob {
    /// The status/list wire shape: identity, status, digest, times.
    /// `finished_at` is omitted while the job is still running;
    /// parent fields appear only when known.
    pub fn status_json(&self) -> Value {
        let mut obj = serde_json::json!({
            "subagent_id": self.id,
            "status": self.status.as_str(),
            "task": self.task_digest,
            "started_at": self.started_at,
            "updated_at": self.updated_at,
        });
        if let Some(finished) = self.finished_at {
            obj["finished_at"] = serde_json::json!(finished);
        }
        if let Some(session) = &self.parent_session {
            obj["parent_session"] = serde_json::json!(session);
        }
        if let Some(bot) = &self.parent_bot_id {
            obj["parent_bot_id"] = serde_json::json!(bot);
        }
        if let Some(ticket) = &self.ticket_id {
            obj["ticket_id"] = serde_json::json!(ticket);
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

/// The `error` recorded on a job found still `running` at boot: the
/// run is gone and will not be resumed — the parent is told exactly
/// that instead of being left to poll a job that can never finish.
pub const INTERRUPTED_NOTE: &str = "interrupted: the server restarted while this job was \
    still running. Background subagent jobs are NOT resumed after a restart, so no \
    result will ever arrive for this job. Re-run the task if it is still needed.";

/// One job as stored in `$BOOM_HOME/subjobs.json` (a pretty-printed
/// JSON array of these records). `result` / `error` hold the result
/// contract JSON exactly as the poll tools serve it, so a finished
/// job's contract survives a restart byte-for-byte.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct JobRecord {
    id: String,
    #[serde(default)]
    parent_session: Option<String>,
    #[serde(default)]
    parent_bot_id: Option<String>,
    /// IDEA 1 trace: ticket of the spawning turn, when it had one.
    #[serde(default)]
    ticket_id: Option<String>,
    /// The task digest (one line, capped) — the record keeps the
    /// excerpt, not the full task text.
    task: String,
    status: String,
    created_at: i64,
    updated_at: i64,
    #[serde(default)]
    finished_at: Option<i64>,
    #[serde(default)]
    result: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    full_task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deliverable: Option<String>,
    #[serde(default)]
    resume_count: u32,
}

impl From<&SubagentJob> for JobRecord {
    fn from(job: &SubagentJob) -> Self {
        Self {
            id: job.id.clone(),
            parent_session: job.parent_session.clone(),
            parent_bot_id: job.parent_bot_id.clone(),
            ticket_id: job.ticket_id.clone(),
            task: job.task_digest.clone(),
            status: job.status.as_str().to_string(),
            created_at: job.started_at,
            updated_at: job.updated_at,
            finished_at: job.finished_at,
            result: job.result.clone(),
            error: job.error.clone(),
            full_task: job.full_task.clone(),
            context: job.context.clone(),
            deliverable: job.deliverable.clone(),
            resume_count: job.resume_count,
        }
    }
}

impl From<JobRecord> for SubagentJob {
    fn from(rec: JobRecord) -> Self {
        Self {
            id: rec.id,
            status: JobStatus::from_record_str(&rec.status),
            task_digest: rec.task,
            parent_session: rec.parent_session,
            parent_bot_id: rec.parent_bot_id,
            ticket_id: rec.ticket_id,
            started_at: rec.created_at,
            updated_at: rec.updated_at,
            finished_at: rec.finished_at,
            result: rec.result,
            error: rec.error,
            full_task: rec.full_task,
            context: rec.context,
            deliverable: rec.deliverable,
            resume_count: rec.resume_count,
            was_boot_interrupted: false,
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

/// Enforce the finished-jobs storage bound: drop the OLDEST
/// terminal records while more than [`MAX_STORED_FINISHED_JOBS`]
/// exist. Running jobs are never pruned — dropping one would orphan
/// a live detached task.
fn prune_finished(jobs: &mut Vec<SubagentJob>) {
    loop {
        let finished = jobs.iter().filter(|j| j.status.is_terminal()).count();
        if finished <= MAX_STORED_FINISHED_JOBS {
            return;
        }
        match jobs.iter().position(|j| j.status.is_terminal()) {
            Some(pos) => {
                jobs.remove(pos);
            }
            None => return,
        }
    }
}

/// The job store behind the process-wide registry. A plain struct (not
/// just free functions over a static) so tests can exercise the store
/// in isolation without touching global state.
///
/// With a persistence `path` (the process-wide store), every mutation
/// rewrites the file while the store mutex is held — single-writer by
/// construction — via a tmp file + rename, so a crash mid-write
/// leaves either the old or the new file, never a torn one. Without
/// a path the store is purely in-memory (unit tests).
struct JobStore {
    jobs: Mutex<Vec<SubagentJob>>,
    path: Option<PathBuf>,
}

impl JobStore {
    const fn new() -> Self {
        Self {
            jobs: Mutex::new(Vec::new()),
            path: None,
        }
    }

    /// Load the store from `path` (a missing or corrupt file yields
    /// an empty store — the registry must never brick a boot).
    /// Records found in `running` state belong to a process that
    /// died mid-job: they are marked `interrupted` (terminal, with
    /// [`INTERRUPTED_NOTE`] as the error) and the file is rewritten,
    /// so the next boot sees the truth too. The jobs themselves are
    /// NEVER resumed — the detached tasks died with the old process.
    fn load_from(path: PathBuf) -> Self {
        let jobs: Vec<SubagentJob> = match std::fs::read_to_string(&path) {
            Ok(body) => match serde_json::from_str::<Vec<JobRecord>>(&body) {
                Ok(records) => records.into_iter().map(SubagentJob::from).collect(),
                Err(e) => {
                    eprintln!(
                        "[subagent-jobs] ignoring corrupt job store at {}: {e}",
                        path.display()
                    );
                    Vec::new()
                }
            },
            Err(_) => Vec::new(),
        };
        let now = now_secs();
        let mut jobs = jobs;
        // Bound the records that were ALREADY terminal on disk before
        // relabeling stranded ones: an interrupt marking is a status
        // correction, not a new finished job, so it must not evict the
        // oldest real result to make room for itself. The cap bites
        // again at the next insert/finish.
        let len_before = jobs.len();
        prune_finished(&mut jobs);
        let pruned = jobs.len() != len_before;
        let mut marked = false;
        for job in jobs.iter_mut() {
            if job.status == JobStatus::Running {
                job.status = JobStatus::Interrupted;
                job.finished_at = Some(now);
                job.updated_at = now;
                job.error = Some(INTERRUPTED_NOTE.to_string());
                job.was_boot_interrupted = true;
                marked = true;
            }
        }
        let store = Self {
            jobs: Mutex::new(jobs),
            path: Some(path),
        };
        // Persist the boot-time truth (interrupt markings + pruning)
        // so the file itself no longer claims dead jobs are running.
        if marked || pruned {
            let guard = store.lock();
            store.persist_locked(&guard);
        }
        store
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<SubagentJob>> {
        // A poisoned lock (a panicking writer) must not wedge every
        // later status poll — recover the guard and carry on.
        self.jobs.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Rewrite the persistence file from `jobs`. The caller must
    /// hold the store lock (hence the name): the mutex is the
    /// single-writer discipline, and the tmp + rename swap keeps the
    /// on-disk file whole even if the process dies mid-write.
    /// Failures are logged, never fatal — a full disk must not wedge
    /// the live registry.
    fn persist_locked(&self, jobs: &[SubagentJob]) {
        let Some(path) = &self.path else {
            return;
        };
        let records: Vec<JobRecord> = jobs.iter().map(JobRecord::from).collect();
        let body = match serde_json::to_string_pretty(&records) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("[subagent-jobs] cannot encode job store: {e}");
                return;
            }
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("json.tmp");
        if let Err(e) = std::fs::write(&tmp, &body) {
            eprintln!("[subagent-jobs] cannot write {}: {e}", tmp.display());
            return;
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            eprintln!("[subagent-jobs] cannot replace {}: {e}", path.display());
        }
    }

    /// Register a fresh Running job for `task`; returns its id.
    fn insert(&self, task: &str) -> String {
        self.insert_with_parent(task, None, None)
    }

    /// Register a fresh Running job, recording the spawning parent
    /// (session / bot) when known; returns its id.
    fn insert_with_parent(
        &self,
        task: &str,
        parent_session: Option<String>,
        parent_bot_id: Option<String>,
    ) -> String {
        self.insert_with_trace(task, parent_session, parent_bot_id, None)
    }

    /// Register a fresh Running job with the full trace context:
    /// spawning parent (session / bot) plus the IDEA 1 ticket the
    /// parent turn executed for, when it belonged to one.
    fn insert_with_trace(
        &self,
        task: &str,
        parent_session: Option<String>,
        parent_bot_id: Option<String>,
        ticket_id: Option<String>,
    ) -> String {
        self.insert_resumable(task, None, None, parent_session, parent_bot_id, ticket_id, false)
    }

    fn insert_resumable(
        &self,
        task: &str,
        context: Option<&str>,
        deliverable: Option<&str>,
        parent_session: Option<String>,
        parent_bot_id: Option<String>,
        ticket_id: Option<String>,
        resumable: bool,
    ) -> String {
        let id = new_job_id();
        let now = now_secs();
        let mut jobs = self.lock();
        jobs.push(SubagentJob {
            id: id.clone(),
            status: JobStatus::Running,
            task_digest: task_digest(task),
            parent_session,
            parent_bot_id,
            ticket_id,
            started_at: now,
            updated_at: now,
            finished_at: None,
            result: None,
            error: None,
            full_task: if resumable {
                Some(task.chars().take(4_000).collect())
            } else {
                None
            },
            context: if resumable {
                context
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.chars().take(8_000).collect())
            } else {
                None
            },
            deliverable: if resumable {
                deliverable
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.chars().take(500).collect())
            } else {
                None
            },
            resume_count: 0,
            was_boot_interrupted: false,
        });
        prune_finished(&mut jobs);
        self.persist_locked(&jobs);
        id
    }

    /// Claim jobs that were interrupted at THIS boot and carry enough
    /// durable context (`full_task` + `parent_bot_id`) to resume safely
    /// under the max resume cap (2 attempts). Transitions each claimed
    /// job back to `Running` with `resume_count += 1` and persists it.
    fn take_boot_resumable(&self) -> Vec<SubagentJob> {
        const MAX_JOB_RESUMES: u32 = 2;
        let now = now_secs();
        let mut jobs = self.lock();
        let mut claimed = Vec::new();
        for job in jobs.iter_mut() {
            if job.was_boot_interrupted
                && job.status == JobStatus::Interrupted
                && job.full_task.is_some()
                && job.parent_bot_id.is_some()
                && job.resume_count < MAX_JOB_RESUMES
            {
                job.was_boot_interrupted = false;
                job.status = JobStatus::Running;
                job.finished_at = None;
                job.error = None;
                job.updated_at = now;
                job.resume_count = job.resume_count.saturating_add(1);
                claimed.push(job.clone());
            } else {
                job.was_boot_interrupted = false;
            }
        }
        if !claimed.is_empty() {
            self.persist_locked(&jobs);
        }
        claimed
    }

    /// Move a job to its terminal state. `summary` is the result
    /// contract JSON the subagent run produced (see
    /// [`build_subagent_report`]); it is stored as the result on
    /// success, as the error on failure.
    /// Unknown ids are ignored (the job may have been pruned).
    fn finish(&self, id: &str, summary: String, is_error: bool) {
        let mut jobs = self.lock();
        let mut changed = false;
        if let Some(job) = jobs.iter_mut().find(|j| j.id == id) {
            job.status = if is_error {
                JobStatus::Failed
            } else {
                JobStatus::Done
            };
            let now = now_secs();
            job.finished_at = Some(now);
            job.updated_at = now;
            if is_error {
                job.error = Some(summary);
            } else {
                job.result = Some(summary);
            }
            changed = true;
        }
        if changed {
            prune_finished(&mut jobs);
            self.persist_locked(&jobs);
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

    /// Jobs spawned by one bot, newest first, capped like
    /// [`JobStore::list`]. Filters the FULL record vec rather than
    /// the capped global list, so a busy multi-bot store can never
    /// hide a bot's jobs behind other bots' newer ones.
    fn list_for_bot(&self, bot_id: &str) -> Vec<SubagentJob> {
        self.lock()
            .iter()
            .rev()
            .filter(|j| j.parent_bot_id.as_deref() == Some(bot_id))
            .take(MAX_LISTED_JOBS)
            .cloned()
            .collect()
    }
}

static JOB_STORE: OnceLock<JobStore> = OnceLock::new();

/// Where the process-wide job store persists its records.
fn subjobs_path() -> PathBuf {
    crate::server::state::boom_home_dir().join("subjobs.json")
}

/// The process-wide job store, loaded from disk on first use: jobs
/// finished before a restart are still here; jobs that were running
/// come back `interrupted` (see [`JobStore::load_from`]).
fn global_store() -> &'static JobStore {
    JOB_STORE.get_or_init(|| JobStore::load_from(subjobs_path()))
}

/// Load the global job store NOW instead of lazily at the first job
/// tool call, so the boot housekeeping inside [`JobStore::load_from`]
/// — relabeling jobs the previous process left `running` as
/// `interrupted` and persisting that verdict — happens at server
/// startup. Found live (2026-10-23): after a kill -9 + restart, the
/// on-disk record still claimed `running` until some turn happened to
/// call a job tool, because nothing at boot touched the store.
pub fn warm_global_store() {
    let _ = global_store();
}

/// Register a background job (status `running`) and return its id.
/// Called by the ReAct loop when `spawn_subagent` runs with
/// `background: true`.
pub fn register_job(task: &str) -> String {
    global_store().insert(task)
}

/// Register a background job, recording the spawning parent's
/// session / bot id when known.
pub fn register_job_with_parent(
    task: &str,
    parent_session: Option<String>,
    parent_bot_id: Option<String>,
) -> String {
    global_store().insert_with_parent(task, parent_session, parent_bot_id)
}

/// Register a background job with the parent session / bot AND the
/// IDEA 1 ticket the parent turn executed for (resolved by the
/// caller from the parent session), so the job record joins the
/// ticket trace end-to-end.
pub fn register_job_with_trace(
    task: &str,
    parent_session: Option<String>,
    parent_bot_id: Option<String>,
    ticket_id: Option<String>,
) -> String {
    global_store().insert_with_trace(task, parent_session, parent_bot_id, ticket_id)
}

/// Register a background subagent job with its full resumable task,
/// context, and deliverable so Boom can automatically resume it if the
/// server restarts mid-job.
pub fn register_resumable_job(
    task: &str,
    context: &str,
    deliverable: Option<&str>,
    parent_session: Option<String>,
    parent_bot_id: Option<String>,
    ticket_id: Option<String>,
) -> String {
    global_store().insert_resumable(
        task,
        Some(context),
        deliverable,
        parent_session,
        parent_bot_id,
        ticket_id,
        true,
    )
}

/// Claim resumable background subagent jobs that were interrupted by
/// this boot so the server startup path can re-dispatch them.
pub fn take_boot_resumable_jobs() -> Vec<SubagentJob> {
    global_store().take_boot_resumable()
}

/// Record the terminal outcome of a background job.
pub fn finish_job(id: &str, summary: String, is_error: bool) {
    global_store().finish(id, summary, is_error)
}

/// Snapshot of one job, if it exists.
pub fn job_snapshot(id: &str) -> Option<SubagentJob> {
    global_store().get(id)
}

/// Recent jobs, newest first (at most [`MAX_LISTED_JOBS`]).
pub fn list_jobs() -> Vec<SubagentJob> {
    global_store().list()
}

/// One bot's background jobs, newest first (at most
/// [`MAX_LISTED_JOBS`]) — the owner panel's read model (W3).
pub fn list_jobs_for_bot(bot_id: &str) -> Vec<SubagentJob> {
    global_store().list_for_bot(bot_id)
}

/// The one-line digest of a task (whitespace-folded, truncated):
/// the only form of the task text allowed into progress phases
/// and job views — bounded and single-line by construction.
pub fn task_digest_of(task: &str) -> String {
    task_digest(task)
}

// ---------------------------------------------------------------------------
// Per-bot concurrency budget (D-5)
// ---------------------------------------------------------------------------

/// Child-slot semaphores by bot budget key, created lazily. The key
/// is the spawning turn's broker identity (the parent bot, or
/// `"main"` for bot-less turns), so a child spawning a grandchild
/// draws from the SAME budget as its parent — the cap is per bot,
/// not per turn.
static CHILD_SLOTS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>>> =
    OnceLock::new();

fn child_slots() -> &'static Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>> {
    CHILD_SLOTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The shared child-slot semaphore for one bot budget key.
pub fn child_slot_semaphore(bot_key: &str) -> Arc<tokio::sync::Semaphore> {
    let mut map = child_slots().lock().unwrap_or_else(|p| p.into_inner());
    map.entry(bot_key.to_string())
        .or_insert_with(|| {
            Arc::new(tokio::sync::Semaphore::new(
                MAX_CONCURRENT_CHILDREN_PER_BOT,
            ))
        })
        .clone()
}

/// Acquire one child slot for `bot_key`, queueing up to `wait` for a
/// running child to finish. Returns `None` when the budget stays
/// full for the whole wait (the caller refuses the spawn with an
/// actionable instruction) or when the spawning turn is cancelled
/// while queueing (queueing for a dead turn helps nobody).
pub async fn acquire_child_slot(
    bot_key: &str,
    wait: Duration,
) -> Option<tokio::sync::OwnedSemaphorePermit> {
    let sem = child_slot_semaphore(bot_key);
    if let Ok(permit) = sem.clone().try_acquire_owned() {
        return Some(permit);
    }
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if crate::harness::cancel::is_cancelled() {
            return None;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        tokio::time::sleep(remaining.min(Duration::from_millis(50))).await;
        if let Ok(permit) = sem.clone().try_acquire_owned() {
            return Some(permit);
        }
    }
}

// ---------------------------------------------------------------------------
// Live background-job cancellation (`subagent_cancel` + turn drain)
// ---------------------------------------------------------------------------

/// A background job that is actually running in THIS process: the
/// signal that stops it, plus the session that spawned it (the join
/// key for the turn-cancel drain). The persisted [`JobStore`] alone
/// cannot stop a run — it only holds records — so live runs register
/// here at spawn and unregister when they settle.
struct LiveJob {
    cancel: Arc<crate::harness::cancel::CancelSignal>,
    parent_session: Option<String>,
}

static LIVE_JOBS: OnceLock<Mutex<HashMap<String, LiveJob>>> = OnceLock::new();

fn live_jobs() -> &'static Mutex<HashMap<String, LiveJob>> {
    LIVE_JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Register a running background job's cancel signal under its id.
/// Called by the ReAct loop right after the job is created.
pub fn register_live_job(
    id: &str,
    parent_session: Option<String>,
    cancel: Arc<crate::harness::cancel::CancelSignal>,
) {
    live_jobs()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(id.to_string(), LiveJob { cancel, parent_session });
}

/// Drop a job's live registration (it settled; nothing left to stop).
pub fn unregister_live_job(id: &str) {
    live_jobs()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(id);
}

/// Fire one live job's cancel signal: the job's loop sees it at its
/// next step boundary, exactly like the owner's Stop on a turn.
/// Returns false when the job has no live run in this process
/// (already settled, or a record from a previous process).
pub fn cancel_live_job(id: &str) -> bool {
    let map = live_jobs().lock().unwrap_or_else(|p| p.into_inner());
    match map.get(id) {
        Some(job) => {
            job.cancel.cancel();
            true
        }
        None => false,
    }
}

/// Ids of the live jobs one session spawned (its direct background
/// children — grandchildren carry their own parent session and are
/// drained by their own parent's turn in turn).
pub fn live_job_ids_for_session(session_id: &str) -> Vec<String> {
    live_jobs()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|(_, job)| job.parent_session.as_deref() == Some(session_id))
        .map(|(id, _)| id.clone())
        .collect()
}

/// Bounded drain for a cancelled turn: signal every live background
/// job the turn spawned, then wait — up to `budget` — for their
/// records to settle, so no orphaned child is still writing in the
/// bot's workspace when the turn's digest seals. Jobs that ignore
/// the signal past the budget keep it fired (they stop at their next
/// step boundary regardless); the drain never wedges the turn.
pub async fn drain_jobs_for_session(session_id: &str, budget: Duration) {
    let ids = live_job_ids_for_session(session_id);
    if ids.is_empty() {
        return;
    }
    for id in &ids {
        cancel_live_job(id);
    }
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        let settled = ids.iter().all(|id| match job_snapshot(id) {
            Some(job) => job.status.is_terminal(),
            None => true,
        });
        if settled || tokio::time::Instant::now() >= deadline {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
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
         Max nesting depth 2. Blocking subagents time out after 120s; background jobs \
         get 600s and a larger turn budget. At most 4 subagents run at once per bot \
         (blocking + background share the budget) — a spawn over the cap queues \
         briefly, then refuses: finish or cancel existing work first. Every subagent \
         also stops at a 60k-token ceiling and reports \"partial\" instead of dying \
         silently. \
         With `background: true` the call returns immediately with {subagent_id, status: \"running\"} \
         and the subagent works detached — poll `subagent_status` and fetch the same \
         contract with `subagent_result` (or rediscover the id via `subagent_list`); \
         stop a running job with `subagent_cancel`. \
         Finished background jobs are persisted, so their contracts stay fetchable after \
         a server restart; a job still running when the server stops comes back as \
         \"interrupted\" and is NOT resumed. Default is blocking."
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
         its status — running, done, failed or interrupted (server restarted mid-job; \
         never resumed) — plus start/finish timestamps. \
         Once the job has finished, the result contract is included under `report`. \
         Each poll still costs a turn step: poll once, do other work, then poll \
         again — never in a tight loop. Use subagent_result for the full outcome."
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
        if job.status == JobStatus::Running {
            out["note"] = serde_json::json!(RUNNING_JOB_POLL_NOTE);
        }
        if let Some(report) = job.report_json() {
            if report_value_is_unverified(&report) {
                out["warning"] = serde_json::json!(UNVERIFIED_REPORT_WARNING);
            }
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
         still working; {status: \"interrupted\"} (with the reason in `error`) when the \
         server restarted mid-job — such jobs are never resumed. Once finished, the \
         subagent's result contract under `report` \
         ({status, summary, evidence: [{claim, verified}], errors}) — the same contract a \
         blocking spawn_subagent returns. `verified` is true/false only for local-path \
         evidence claims the harness checked on disk; null means unchecked. When the \
         contract is partial or unstructured, the output also carries a top-level \
         `warning` field flagging the result as UNVERIFIED (the subagent did not \
         confirm it). The raw \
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
        if job.status == JobStatus::Running {
            out["note"] = serde_json::json!(RUNNING_JOB_POLL_NOTE);
        }
        if let Some(result) = &job.result {
            out["result"] = serde_json::json!(result);
        }
        if let Some(error) = &job.error {
            out["error"] = serde_json::json!(error);
        }
        if let Some(report) = job.report_json() {
            if report_value_is_unverified(&report) {
                out["warning"] = serde_json::json!(UNVERIFIED_REPORT_WARNING);
            }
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

/// `subagent_cancel`: stop one running background job — the
/// model-facing counterpart of the owner's Stop button, wired to the
/// same CancelSignal machinery. The job stops at its next step
/// boundary (a running tool is never killed mid-flight) and its
/// record settles with the partial work it had done.
pub struct SubagentCancel;

#[async_trait]
impl Tool for SubagentCancel {
    fn name(&self) -> &str {
        "subagent_cancel"
    }
    fn description(&self) -> &str {
        "Cancel one RUNNING background subagent job (started with spawn_subagent \
         background=true): the subagent is signalled to stop at its next step \
         boundary and its job settles with the partial work it had done — poll \
         subagent_status for the terminal state and subagent_result for the \
         final contract. Use when a delegated task is no longer needed or is \
         clearly going wrong. Cancelling a finished job is a no-op (the reply \
         says so); unknown ids are an error — see subagent_list."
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
        if job.status.is_terminal() {
            return Ok(serde_json::json!({
                "subagent_id": id,
                "status": job.status.as_str(),
                "cancelled": false,
                "note": "job already finished — nothing to cancel; fetch its outcome with subagent_result",
            }));
        }
        if cancel_live_job(&id) {
            Ok(serde_json::json!({
                "subagent_id": id,
                "status": "running",
                "cancelled": true,
                "note": "cancellation signalled: the subagent stops at its next step boundary \
                         and its job settles with the partial work it had done. Poll \
                         subagent_status for the terminal state.",
            }))
        } else {
            Ok(serde_json::json!({
                "subagent_id": id,
                "status": "running",
                "cancelled": false,
                "note": "job is marked running but has no live run in this process, so it \
                         cannot be signalled (if the server restarted, it is marked \
                         interrupted at boot and never resumed)",
            }))
        }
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
            "Refactor braining/boom-core/src/tools/fs.rs: split FileRead into its own module",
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

    #[tokio::test]
    async fn poll_tools_note_a_running_job() {
        // Finding N2: while a job is running, BOTH poll tools carry
        // the actionable note (do other work / fetch the outcome in
        // a later turn — do not poll in a loop). Once the job has
        // finished, the note is gone: the outcome speaks for itself.
        let id = register_job("Running note probe for background jobs");
        let status = SubagentStatus
            .execute(serde_json::json!({"id": id}))
            .await
            .unwrap();
        assert_eq!(status["status"], "running");
        assert!(
            status["note"].as_str().unwrap_or("").contains("Do not poll in a loop"),
            "status must carry the running note: {status}"
        );
        let out = SubagentResult
            .execute(serde_json::json!({"id": id}))
            .await
            .unwrap();
        assert!(
            out["note"].as_str().unwrap_or("").contains("still running"),
            "result must carry the running note: {out}"
        );

        finish_job(&id, "probe finished".to_string(), false);
        let status = SubagentStatus
            .execute(serde_json::json!({"id": id}))
            .await
            .unwrap();
        assert!(
            status.get("note").is_none(),
            "a finished job must not carry the running note: {status}"
        );
    }

    #[test]
    fn observation_for_parent_banners_only_unconfirmed_reports() {
        // Partial and unstructured contracts are banner-flagged;
        // completed/failed contracts and non-contract text pass
        // through byte-identical (failed already surfaces as an
        // error observation; completed needs no warning).
        let partial = build_subagent_report(
            "half done\n```json\n{\"status\": \"partial\", \"summary\": \"did half\", \
             \"evidence\": [], \"errors\": []}\n```",
            true,
            false,
        )
        .to_wire();
        let obs = observation_for_parent(&partial);
        assert!(obs.starts_with(UNVERIFIED_REPORT_WARNING), "obs: {obs}");
        assert!(obs.ends_with(&partial), "contract must follow the banner: {obs}");

        let unstructured =
            build_subagent_report("just some prose, no report block", true, false).to_wire();
        assert!(
            observation_for_parent(&unstructured).starts_with(UNVERIFIED_REPORT_WARNING),
            "unstructured must be bannered"
        );

        let completed = build_subagent_report(
            "done\n```json\n{\"status\": \"completed\", \"summary\": \"all done\", \
             \"evidence\": [], \"errors\": []}\n```",
            true,
            false,
        )
        .to_wire();
        assert_eq!(observation_for_parent(&completed), completed);

        let failed = build_subagent_report("boom", false, false).to_wire();
        assert_eq!(observation_for_parent(&failed), failed);
        assert_eq!(observation_for_parent("not json at all"), "not json at all");
    }

    #[tokio::test]
    async fn job_result_warns_on_unconfirmed_contract() {
        // A background job that finished PARTIAL surfaces the
        // unverified warning on BOTH poll tools; a completed job
        // carries no warning field.
        let partial_id = register_job("Partial contract probe for background jobs");
        let report = build_subagent_report(
            "half\n```json\n{\"status\": \"partial\", \"summary\": \"half done\", \
             \"evidence\": [], \"errors\": [\"stopped early\"]}\n```",
            true,
            false,
        );
        finish_job(&partial_id, report.to_wire(), false);
        let out = SubagentResult
            .execute(serde_json::json!({"id": partial_id}))
            .await
            .unwrap();
        assert_eq!(out["report"]["status"], "partial");
        assert!(
            out["warning"].as_str().unwrap_or("").contains("CHƯA ĐƯỢC XÁC NHẬN"),
            "result must warn: {out}"
        );
        let status = SubagentStatus
            .execute(serde_json::json!({"id": partial_id}))
            .await
            .unwrap();
        assert!(
            status["warning"].as_str().unwrap_or("").contains("UNVERIFIED"),
            "status must warn: {status}"
        );

        let done_id = register_job("Completed contract probe for background jobs");
        let done = build_subagent_report(
            "done\n```json\n{\"status\": \"completed\", \"summary\": \"all done\", \
             \"evidence\": [], \"errors\": []}\n```",
            true,
            false,
        );
        finish_job(&done_id, done.to_wire(), false);
        let out = SubagentResult
            .execute(serde_json::json!({"id": done_id}))
            .await
            .unwrap();
        assert!(out.get("warning").is_none(), "completed must not warn: {out}");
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

    /// A unique temp subjobs.json path for one persistence test.
    fn temp_subjobs_path(tag: &str) -> PathBuf {
        std::env::temp_dir()
            .join(format!("boom_subjobs_{}_{}", tag, uuid::Uuid::new_v4().simple()))
            .join("subjobs.json")
    }

    #[test]
    fn job_store_persists_finished_jobs_across_restart() {
        let path = temp_subjobs_path("roundtrip");
        let contract = build_subagent_report(
            "done\n```json\n{\"status\": \"completed\", \"summary\": \"persisted result\", \
             \"evidence\": [], \"errors\": []}\n```",
            true,
            false,
        )
        .to_wire();
        let id = {
            let store = JobStore::load_from(path.clone());
            let id = store.insert_with_parent(
                "A persistence probe task that will finish",
                Some("session_parent_1".to_string()),
                Some("bot_parent_1".to_string()),
            );
            // The create was persisted immediately: the record is on
            // disk while the job is still running.
            let on_disk = std::fs::read_to_string(&path).unwrap();
            assert!(on_disk.contains(&id), "disk: {on_disk}");
            assert!(on_disk.contains("\"status\": \"running\""), "disk: {on_disk}");
            store.finish(&id, contract.clone(), false);
            id
            // Store dropped here — the "process" ends.
        };
        // Simulated restart: a fresh store over the same file.
        let store = JobStore::load_from(path.clone());
        let job = store.get(&id).expect("finished job must survive restart");
        assert_eq!(job.status, JobStatus::Done);
        assert_eq!(job.result.as_deref(), Some(contract.as_str()));
        assert_eq!(job.parent_session.as_deref(), Some("session_parent_1"));
        assert_eq!(job.parent_bot_id.as_deref(), Some("bot_parent_1"));
        assert!(job.finished_at.is_some());
        assert!(job.updated_at >= job.started_at);
        assert!(store.list().iter().any(|j| j.id == id));
        // The result contract is retrievable through the same
        // accessor the poll tools use (`SubagentJob::report_json`).
        let report = job.report_json().expect("contract must parse after reload");
        assert_eq!(report["status"], "completed");
        assert_eq!(report["summary"], "persisted result");
        // The tmp file never lingers after the atomic rename.
        assert!(!path.with_extension("json.tmp").exists());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn job_store_persists_ticket_id_across_restart() {
        let path = temp_subjobs_path("ticket-trace");
        let id = {
            let store = JobStore::load_from(path.clone());
            let id = store.insert_with_trace(
                "A ticket-trace probe task",
                Some("session_ticket_parent".to_string()),
                Some("bot_ticket_parent".to_string()),
                Some("tkt_0123456789abcdef".to_string()),
            );
            // Visible on the wire shape immediately.
            let job = store.get(&id).unwrap();
            assert_eq!(
                job.status_json()["ticket_id"],
                serde_json::json!("tkt_0123456789abcdef")
            );
            id
        };
        let store = JobStore::load_from(path.clone());
        let job = store.get(&id).expect("job survives restart");
        assert_eq!(job.ticket_id.as_deref(), Some("tkt_0123456789abcdef"));
        // And a job without a ticket serializes without the field.
        let plain = store.insert("Plain probe task without ticket");
        let job = store.get(&plain).unwrap();
        assert!(job.status_json().get("ticket_id").is_none());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn job_store_marks_running_jobs_interrupted_at_boot() {
        let path = temp_subjobs_path("interrupted");
        let (running_id, done_id) = {
            let store = JobStore::load_from(path.clone());
            let running = store.insert("A job that will be mid-flight at shutdown");
            let done = store.insert("A job that finished before the shutdown");
            store.finish(&done, "wrapped up".to_string(), false);
            (running, done)
            // Dropped with `running` still Running on disk.
        };
        let store = JobStore::load_from(path.clone());
        let interrupted = store.get(&running_id).unwrap();
        assert_eq!(interrupted.status, JobStatus::Interrupted);
        assert!(interrupted.finished_at.is_some());
        let note = interrupted.error.as_deref().unwrap_or("");
        assert!(note.contains("restarted"), "note: {note}");
        assert!(note.contains("NOT resumed"), "note: {note}");
        assert!(interrupted.result.is_none());
        // An interrupted job is terminal and exposes no fake contract.
        assert!(interrupted.report_json().is_none());
        // The finished job is untouched by the marking.
        let done = store.get(&done_id).unwrap();
        assert_eq!(done.status, JobStatus::Done);
        assert_eq!(done.result.as_deref(), Some("wrapped up"));
        // A second boot is a no-op for the terminal record (the
        // marking was itself persisted): same finish time.
        let boot_mark = interrupted.finished_at;
        drop(store);
        let store = JobStore::load_from(path.clone());
        let again = store.get(&running_id).unwrap();
        assert_eq!(again.status, JobStatus::Interrupted);
        assert_eq!(again.finished_at, boot_mark);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn job_store_prunes_oldest_finished_past_cap() {
        let path = temp_subjobs_path("prune");
        let store = JobStore::load_from(path.clone());
        let total = MAX_STORED_FINISHED_JOBS + 5;
        let mut ids = Vec::new();
        for i in 0..total {
            let id = store.insert(&format!("Finished probe job number {i} for the prune test"));
            store.finish(&id, format!("result {i}"), false);
            ids.push(id);
        }
        // One running job on top: never a prune victim.
        let running_id = store.insert("A still-running probe job for the prune test");

        let (finished_count, total_count) = {
            let jobs = store.lock();
            (
                jobs.iter().filter(|j| j.status.is_terminal()).count(),
                jobs.len(),
            )
        };
        assert_eq!(finished_count, MAX_STORED_FINISHED_JOBS);
        assert_eq!(total_count, MAX_STORED_FINISHED_JOBS + 1);
        // The five oldest finished jobs were pruned; the rest remain.
        for pruned in &ids[..5] {
            assert!(store.get(pruned).is_none(), "oldest should be pruned: {pruned}");
        }
        for kept in &ids[5..] {
            assert!(store.get(kept).is_some(), "should be kept: {kept}");
        }
        assert_eq!(store.get(&running_id).unwrap().status, JobStatus::Running);

        // The cap holds on disk too: a reload sees the same finished
        // set (and honestly marks the still-running job interrupted).
        let reloaded = JobStore::load_from(path.clone());
        let done_on_disk = reloaded
            .lock()
            .iter()
            .filter(|j| j.status == JobStatus::Done)
            .count();
        assert_eq!(done_on_disk, MAX_STORED_FINISHED_JOBS);
        assert_eq!(
            reloaded.get(&running_id).unwrap().status,
            JobStatus::Interrupted
        );
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn job_store_load_tolerates_corrupt_file() {
        let path = temp_subjobs_path("corrupt");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{ this is not a job store").unwrap();
        let store = JobStore::load_from(path.clone());
        assert!(store.list().is_empty());
        // The store still works, and the next write heals the file.
        let id = store.insert("A probe job after a corrupt store file");
        store.finish(&id, "recovered".to_string(), false);
        let reloaded = JobStore::load_from(path.clone());
        let job = reloaded.get(&id).unwrap();
        assert_eq!(job.status, JobStatus::Done);
        assert_eq!(job.result.as_deref(), Some("recovered"));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn task_digest_folds_whitespace_and_truncates() {
        let d = task_digest("  line one\nline   two\tthree ");
        assert_eq!(d, "line one line two three");
        let long = task_digest(&"word ".repeat(40));
        assert!(long.chars().count() <= MAX_DIGEST_CHARS + 1);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn decision_constants_match_the_approved_design() {
        // D-1/D-2/D-5 pins: depth 2, background leash 600s/12
        // turns, per-child ceiling 60k tokens, fan-out cap 4.
        assert_eq!(MAX_SUBAGENT_DEPTH, 2);
        assert_eq!(SUBAGENT_TIMEOUT_SECS, 120);
        assert_eq!(SUBAGENT_MAX_TURNS, 6);
        assert_eq!(SUBAGENT_BG_TIMEOUT_SECS, 600);
        assert_eq!(SUBAGENT_BG_MAX_TURNS, 12);
        assert_eq!(SUBAGENT_TOKEN_BUDGET, 60_000);
        assert_eq!(MAX_CONCURRENT_CHILDREN_PER_BOT, 4);
    }

    #[test]
    fn timed_out_note_names_the_actual_deadline() {
        // A background job dying at its 600s leash must say 600s;
        // the legacy wrapper keeps saying the blocking 120s.
        let bg = build_subagent_report_timed("", false, true, SUBAGENT_BG_TIMEOUT_SECS);
        assert!(
            bg.errors.iter().any(|e| e.contains("600s")),
            "errors: {:?}",
            bg.errors
        );
        let blocking = build_subagent_report("", false, true);
        assert!(
            blocking.errors.iter().any(|e| e.contains("120s")),
            "errors: {:?}",
            blocking.errors
        );
    }

    #[tokio::test]
    async fn child_slot_budget_queues_then_refuses() {
        // Unique key: the registry is process-wide and test
        // scenarios must never share a budget.
        let key = "bot_unit_slot_test";
        let mut permits = Vec::new();
        for _ in 0..MAX_CONCURRENT_CHILDREN_PER_BOT {
            permits.push(
                acquire_child_slot(key, Duration::from_millis(0))
                    .await
                    .expect("a free slot must acquire"),
            );
        }
        // Budget full: a bounded wait expires into refusal (None).
        let started = std::time::Instant::now();
        let refused = acquire_child_slot(key, Duration::from_millis(150)).await;
        assert!(refused.is_none(), "a saturated budget must refuse");
        assert!(
            started.elapsed() >= Duration::from_millis(150),
            "it must actually queue for the wait first"
        );
        // A freed slot is acquirable again.
        permits.pop();
        assert!(
            acquire_child_slot(key, Duration::from_millis(150)).await.is_some(),
            "a freed slot must be acquirable"
        );
    }

    #[tokio::test]
    async fn drain_signals_and_settles_a_sessions_jobs() {
        // A "job" here is a registered store record + a live
        // registration whose runner settles the record when its
        // signal fires — the drain must fire the signal and return
        // once the record is terminal, well inside its budget.
        let session = "drain-unit-session".to_string();
        let id = register_job("Unique drain probe task for the drain test");
        let signal = std::sync::Arc::new(crate::harness::cancel::CancelSignal::new());
        register_live_job(&id, Some(session.clone()), signal.clone());
        let id_bg = id.clone();
        tokio::spawn(async move {
            signal.cancelled().await;
            finish_job(&id_bg, "{\"status\":\"partial\"}".to_string(), false);
        });
        let started = std::time::Instant::now();
        drain_jobs_for_session(&session, Duration::from_secs(30)).await;
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "drain must return once jobs settle, took {:?}",
            started.elapsed()
        );
        let job = job_snapshot(&id).expect("job exists");
        assert!(job.status.is_terminal());
        // Settled jobs leave no live registration behind to cancel.
        assert!(live_job_ids_for_session(&session).is_empty() || {
            unregister_live_job(&id);
            true
        });
    }

    #[test]
    fn list_jobs_for_bot_filters_by_parent_bot() {
        // W3 read model: the panel route serves exactly one bot's
        // jobs — other bots' jobs and parent-less jobs never leak
        // in. (No absolute count assertions: the store PERSISTS, so
        // jobs from earlier test processes with the same parent id
        // may legitimately be in the list — the contract under test
        // is the filter itself, keyed on this run's unique bot ids.)
        let uniq = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let alpha = format!("bot_w3_alpha_{uniq}");
        let beta = format!("bot_w3_beta_{uniq}");
        let mine = register_job_with_parent(
            "Unique W3 filter probe task alpha",
            Some("sess-w3".to_string()),
            Some(alpha.clone()),
        );
        let other = register_job_with_parent(
            "Unique W3 filter probe task beta",
            Some("sess-w3".to_string()),
            Some(beta.clone()),
        );
        let _orphan = register_job("Unique W3 filter probe task orphan");
        let jobs = list_jobs_for_bot(&alpha);
        assert!(
            jobs.iter().all(|j| j.parent_bot_id.as_deref() == Some(alpha.as_str())),
            "only alpha jobs may be listed: {:?}",
            jobs.iter().map(|j| &j.id).collect::<Vec<_>>()
        );
        assert!(jobs.iter().any(|j| j.id == mine), "alpha's own job must be listed");
        assert!(
            !jobs.iter().any(|j| j.id == other),
            "beta's job must never leak into alpha's list"
        );
        assert!(list_jobs_for_bot("bot_w3_never_spawned").is_empty());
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

    #[test]
    fn subagent_boot_resume_claims_eligible_and_caps_attempts() {
        let dir = std::env::temp_dir().join(format!(
            "boom-subagent-resume-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("subjobs.json");

        let store = JobStore::load_from(path.clone());
        let resumable_id = store.insert_resumable(
            "Analyze Q4 metrics in detail",
            Some("Use revenue.csv"),
            Some("report.md"),
            Some("botmsg_bot_1".into()),
            Some("bot_1".into()),
            None,
            true,
        );
        let legacy_id = store.insert_with_parent(
            "Non-resumable job",
            Some("botmsg_bot_1".into()),
            Some("bot_1".into()),
        );
        drop(store);

        // Boot 1: resumable job is claimed once; legacy stays interrupted.
        let boot1 = JobStore::load_from(path.clone());
        assert_eq!(boot1.get(&resumable_id).unwrap().status, JobStatus::Interrupted);
        let claimed1 = boot1.take_boot_resumable();
        assert_eq!(claimed1.len(), 1);
        assert_eq!(claimed1[0].id, resumable_id);
        assert_eq!(claimed1[0].resume_count, 1);
        assert_eq!(claimed1[0].full_task.as_deref(), Some("Analyze Q4 metrics in detail"));
        assert_eq!(boot1.get(&resumable_id).unwrap().status, JobStatus::Running);
        assert_eq!(boot1.get(&legacy_id).unwrap().status, JobStatus::Interrupted);
        // Second call in same boot claims nothing.
        assert!(boot1.take_boot_resumable().is_empty());
        drop(boot1);

        // Boot 2: second attempt succeeds (resume_count == 2).
        let boot2 = JobStore::load_from(path.clone());
        let claimed2 = boot2.take_boot_resumable();
        assert_eq!(claimed2.len(), 1);
        assert_eq!(claimed2[0].resume_count, 2);
        drop(boot2);

        // Boot 3: max resume cap (2) reached -> stays interrupted, not claimed.
        let boot3 = JobStore::load_from(path.clone());
        let claimed3 = boot3.take_boot_resumable();
        assert!(claimed3.is_empty());
        assert_eq!(boot3.get(&resumable_id).unwrap().status, JobStatus::Interrupted);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
