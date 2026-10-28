//! `update_plan` — the agent publishes a step-by-step plan for the
//! task it is working on, and the chat UI renders it as a live
//! checklist (Claude Code / Grok style): the user watches what the
//! bot intends to do and how far along it is.
//!
//! Plans live at `$BOOM_HOME/plans.json`, keyed by session id:
//! `{ "<session_id>": { "steps": [{text, status}], "updated_at": N } }`.
//! The tool replaces the session's whole plan on each call — the
//! model re-sends the full list with updated statuses as it works.
//!
//! Plans are binding across turns, not just a display: the route
//! layer re-injects an unfinished plan at the start of the session's
//! next turn ([`open_plan_block`]), and the ReAct loop's plan gate
//! ([`plan_gate_note`]) confronts the model with still-open steps
//! once before accepting a final answer.
//!
//! Session + live progress sink come from the per-turn
//! [`PLAN_CONTEXT`] (set by the harness around every turn) — outside
//! a turn the tool refuses rather than guessing where the plan
//! belongs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc::UnboundedSender;

use crate::harness::types::TurnPhase;
use crate::server::state::boom_home_dir;
use super::{Tool, ToolError};

pub const MAX_PLAN_STEPS: usize = 20;
const MAX_STEP_CHARS: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlanStep {
    pub text: String,
    /// One of `pending` | `in_progress` | `blocked` | `done`.
    /// `blocked` = cannot be completed (missing input, external
    /// dependency); the step stays visible in the plan but is no
    /// longer actionable work for the turn-end gate.
    pub status: String,
    /// Why the step is blocked / could not be completed, when the
    /// model (or the end-of-turn settle) recorded a reason. Absent
    /// from the serialized shape when `None`, so plans written
    /// before this field existed — and steps that never carry a
    /// reason — serialize byte-identically to the old shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionPlan {
    pub steps: Vec<PlanStep>,
    pub updated_at: i64,
}

type PlanFile = HashMap<String, SessionPlan>;

/// Per-turn context for the plan tool: which session the plan
/// belongs to, and where to stream live updates.
#[derive(Clone)]
pub struct PlanContext {
    pub session_id: String,
    pub progress: Option<UnboundedSender<TurnPhase>>,
}

tokio::task_local! {
    pub static PLAN_CONTEXT: PlanContext;
}

fn plans_path() -> PathBuf {
    boom_home_dir().join("plans.json")
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn load_all_at(path: &Path) -> PlanFile {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_all_at(path: &Path, data: &PlanFile) -> Result<(), ToolError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_string_pretty(data)
        .map_err(|e| ToolError::Other(format!("plan encode: {e}")))?;
    std::fs::write(path, body)?;
    Ok(())
}

/// The stored plan for a session, if any.
pub fn load_plan(session_id: &str) -> Option<SessionPlan> {
    load_plan_at(&plans_path(), session_id)
}

pub fn load_plan_at(path: &Path, session_id: &str) -> Option<SessionPlan> {
    load_all_at(path).remove(session_id)
}

/// Validate + normalize raw steps from the model: 1..=20 steps, text
/// trimmed/capped, unknown statuses coerce to `pending`.
pub fn normalize_steps(raw: &Value) -> Result<Vec<PlanStep>, ToolError> {
    let arr = raw
        .as_array()
        .ok_or_else(|| ToolError::InvalidArgs("steps must be an array".into()))?;
    if arr.is_empty() {
        return Err(ToolError::InvalidArgs("steps must not be empty".into()));
    }
    if arr.len() > MAX_PLAN_STEPS {
        return Err(ToolError::InvalidArgs(format!(
            "too many steps (max {MAX_PLAN_STEPS})"
        )));
    }
    let mut steps = Vec::with_capacity(arr.len());
    for (i, item) in arr.iter().enumerate() {
        let text = item
            .get("text")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                ToolError::InvalidArgs(format!("steps[{i}].text is required"))
            })?;
        let status = match item.get("status").and_then(|v| v.as_str()) {
            Some("in_progress") => "in_progress",
            Some("blocked") => "blocked",
            Some("done") => "done",
            _ => "pending",
        };
        let error = item
            .get("error")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|t| t.chars().take(MAX_STEP_CHARS).collect::<String>());
        steps.push(PlanStep {
            text: text.chars().take(MAX_STEP_CHARS).collect(),
            status: status.to_string(),
            error,
        });
    }
    Ok(steps)
}

pub fn save_plan_at(path: &Path, session_id: &str, steps: Vec<PlanStep>) -> Result<SessionPlan, ToolError> {
    let mut all = load_all_at(path);
    let plan = SessionPlan {
        steps,
        updated_at: now_secs(),
    };
    all.insert(session_id.to_string(), plan.clone());
    save_all_at(path, &all)?;
    Ok(plan)
}

/// Steps that still need work: `pending` or `in_progress`. This is
/// what the turn-end plan gate confronts the model with. `blocked`
/// steps are deliberately NOT open here: the model already stopped
/// on them and disclosed them (that is what marking blocked means),
/// and they wait on the user or an external unblocking — nagging
/// about them every turn would train the model to never mark
/// anything blocked.
pub fn open_steps(plan: &SessionPlan) -> Vec<PlanStep> {
    plan.steps
        .iter()
        .filter(|s| s.status == "pending" || s.status == "in_progress")
        .cloned()
        .collect()
}

/// Steps not finished, `blocked` included. Kept as the broad
/// "not done yet" view of a plan; note the re-injection block and
/// the plan gate deliberately use the narrower [`open_steps`]
/// instead, so blocked steps are not re-presented as open work.
pub fn unfinished_steps(plan: &SessionPlan) -> Vec<PlanStep> {
    plan.steps
        .iter()
        .filter(|s| s.status != "done")
        .cloned()
        .collect()
}

/// Char budget for the re-injection block (step lines stop being
/// added once the block reaches it).
const PLAN_BLOCK_CHARS: usize = 1200;

/// The re-injection block for a session whose stored plan still has
/// open work: header + the open steps only (done steps are
/// summarized as a count), in prompt-prefix form — it ends with the
/// same `\n---\n\n` separator the history block uses, so route
/// handlers can concatenate it directly in front of the prompt.
/// `None` when the session has no plan or no open steps (zero
/// noise for plan-free sessions).
///
/// Only [`open_steps`] are re-injected: `blocked` steps are NOT open
/// work — the model already stopped on them and disclosed them, and
/// they wait on the user or an external unblocking. Re-injecting
/// them as open work every turn would resurrect work the session
/// has already given up on (and contradict the plan gate, which
/// also uses `open_steps`).
pub fn open_plan_block_at(path: &Path, session_id: &str) -> Option<String> {
    let plan = load_plan_at(path, session_id)?;
    let unfinished = open_steps(&plan);
    if unfinished.is_empty() {
        return None;
    }
    let done = plan.steps.iter().filter(|s| s.status == "done").count();
    let mut block = String::from(
        "## Kế hoạch đang mở của phiên này\n\
         A plan from an earlier turn in this session is not finished yet. \
         Continue from the unfinished steps below; update the plan with \
         update_plan as steps complete or get blocked — do not silently \
         restart the work or abandon the plan:\n",
    );
    for step in &unfinished {
        let line = format!("- [{}] {}\n", step.status, step.text);
        if block.chars().count() + line.chars().count() > PLAN_BLOCK_CHARS {
            break;
        }
        block.push_str(&line);
    }
    if done > 0 {
        block.push_str(&format!("({done}/{} bước đã xong)\n", plan.steps.len()));
    }
    block.push_str("\n---\n\n");
    Some(block)
}

/// Route-facing wrapper over [`open_plan_block_at`] on the real
/// store: the block, or an empty string when there is nothing to
/// re-inject.
pub fn open_plan_block(session_id: &str) -> String {
    open_plan_block_at(&plans_path(), session_id).unwrap_or_default()
}

/// The turn-end gate note for a session: lists the still-open steps
/// verbatim and forces the model to either finish them now or
/// disclose them by name in its final answer. `None` when the
/// session has no plan or no open steps — including the case where
/// the only unfinished steps are `blocked` (already confronted and
/// disclosed when they were marked).
pub fn plan_gate_note_at(path: &Path, session_id: &str) -> Option<String> {
    let plan = load_plan_at(path, session_id)?;
    let open = open_steps(&plan);
    if open.is_empty() {
        return None;
    }
    let mut note = String::from(
        "[System] Your plan for this session still has unfinished steps:\n",
    );
    for step in &open {
        note.push_str(&format!("- [{}] {}\n", step.status, step.text));
    }
    note.push_str(
        "Do not present this work as finished. Either (a) keep working NOW — \
         call the tools you need and update the plan with update_plan as the \
         open steps complete — then give your final answer; or (b) if you are \
         stopping here, your final answer MUST name each unfinished step above \
         and say why it is not done, and mark any step that cannot be completed \
         as \"blocked\" in the plan via update_plan. Never silently drop an \
         open step.",
    );
    Some(note)
}

/// The gate note on the real store (see [`plan_gate_note_at`]).
pub fn plan_gate_note(session_id: &str) -> Option<String> {
    plan_gate_note_at(&plans_path(), session_id)
}

/// The reason recorded on steps the end-of-turn settle blocks: the
/// turn ended before the step completed.
pub const SETTLE_ERROR: &str = "Lượt trả lời kết thúc trước khi bước này hoàn thành";

/// End-of-turn settle, in place: every step still `pending` or
/// `in_progress` becomes `blocked` with [`SETTLE_ERROR`] as its
/// reason — the turn is over, so the step is by definition not
/// being worked on any more, and leaving it "open" would make the
/// next turn's gate and re-injection treat a dead plan as live
/// work. `done` and already-`blocked` steps are untouched (a
/// blocked step's existing `error` is preserved verbatim), and a
/// transitioned step that already carries a model-supplied `error`
/// keeps it — the model's own reason is more specific than the
/// generic settle reason, which is only filled in when absent.
/// Returns whether any step changed.
pub fn settle_steps(steps: &mut [PlanStep]) -> bool {
    let mut changed = false;
    for step in steps.iter_mut() {
        if step.status == "pending" || step.status == "in_progress" {
            step.status = "blocked".to_string();
            if step.error.is_none() {
                step.error = Some(SETTLE_ERROR.to_string());
            }
            changed = true;
        }
    }
    changed
}

/// Settle the stored plan for a session at `path` and persist it
/// back when anything changed. Returns whether the plan changed
/// (false when there is no plan, nothing was open, or the write
/// failed).
pub fn settle_plan_at(path: &Path, session_id: &str) -> bool {
    let Some(mut plan) = load_plan_at(path, session_id) else {
        return false;
    };
    if !settle_steps(&mut plan.steps) {
        return false;
    }
    save_plan_at(path, session_id, plan.steps).is_ok()
}

/// Settle the stored plan for a session on the real store (see
/// [`settle_plan_at`]). Called by the chat route when a turn ends,
/// on both the JSON and SSE completion paths.
pub fn settle_plan(session_id: &str) -> bool {
    settle_plan_at(&plans_path(), session_id)
}

fn current_context() -> Result<PlanContext, ToolError> {
    PLAN_CONTEXT
        .try_with(|c| c.clone())
        .map_err(|_| ToolError::Other("update_plan is only available during a chat turn".into()))
}

pub struct UpdatePlan;

#[async_trait]
impl Tool for UpdatePlan {
    fn name(&self) -> &str {
        "update_plan"
    }
    fn description(&self) -> &str {
        "Publish your step-by-step plan for the current task so the user can follow along \
         in the chat. Call this at the START of any task with 3+ distinct steps, then call \
         it again as you work: mark each step in_progress when you begin it and done when \
         it finishes. Mark a step \"blocked\" when it cannot be completed (missing input, \
         external dependency) and say why in your reply. Always send the FULL list of \
         steps with their current statuses. Keep step texts short (one line each). \
         Do not use it for single-step or purely conversational replies. \
         The plan outlives the turn: unfinished steps are shown to you again at the \
         start of the next turn, and before a final answer is accepted the harness \
         checks the plan — if steps are still open you will be asked to finish them \
         or disclose them by name, so keep the statuses honest."
    }
    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "steps": {
                    "type": "array",
                    "description": "The full plan, in order.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "text": { "type": "string", "description": "One short step." },
                            "status": {
                                "type": "string",
                                "enum": ["pending", "in_progress", "blocked", "done"],
                                "description": "pending | in_progress | blocked (cannot be completed — say why in your reply) | done"
                            },
                            "error": {
                                "type": "string",
                                "description": "Why this step is blocked / could not be completed. Set it on blocked steps; omit it otherwise."
                            }
                        },
                        "required": ["text", "status"]
                    }
                }
            },
            "required": ["steps"]
        })
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let raw = args.get("steps").cloned().unwrap_or(Value::Null);
        let steps = normalize_steps(&raw)?;
        let ctx = current_context()?;
        let plan = save_plan_at(&plans_path(), &ctx.session_id, steps)?;
        // Stream the new plan to the UI as a phase event; the client
        // renders it as a live checklist card.
        if let Some(tx) = &ctx.progress {
            let detail = serde_json::to_string(&plan.steps).unwrap_or_default();
            let _ = tx.send(TurnPhase::with_detail("plan", &detail));
        }
        let done = plan.steps.iter().filter(|s| s.status == "done").count();
        Ok(serde_json::json!({
            "saved": true,
            "steps": plan.steps.len(),
            "done": done,
        }))
    }
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod plan_tests;
