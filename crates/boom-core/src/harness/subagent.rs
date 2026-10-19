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
         Max nesting depth 2; each subagent times out after 120s."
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
}
