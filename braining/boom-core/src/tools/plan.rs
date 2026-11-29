//! `update_plan` — the agent publishes a step-by-step plan for the
//! task it is working on, and the chat UI renders it as a live
//! checklist: the user watches what the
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
//!
//! Diagram convention (Q2): a plan of 3+ steps whose order or
//! branching matters MAY be accompanied in the bot's reply by one
//! compact ```mermaid flowchart of the same steps — the standing
//! rule lives in `SHARED_TURN_POLICY` ("Process diagrams") and this
//! tool's description points at it. The diagram is presentation
//! only: the plan record stays the structured step list, diagrams
//! are never stored in it, and a diagram is not evidence (the F2
//! source discipline is unchanged).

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
    /// One of `pending` | `in_progress` | `blocked` | `done` as
    /// published by the model — plus `failed`, which only the
    /// harness records: the end-of-turn settle flips an
    /// `in_progress` step carrying a recorded failure reason to
    /// `failed` (see [`settle_steps`]). `blocked` = cannot be
    /// completed (missing input, external dependency); the step
    /// stays visible in the plan but is no longer actionable work
    /// for the turn-end gate. `failed` is terminal in the same way:
    /// it is neither open work for the gate nor re-injected.
    pub status: String,
    /// Why the step failed / is blocked, when a reason was recorded
    /// — by the model, by the harness when a tool call fails on the
    /// in-progress step ([`note_step_failure`]), or by the
    /// end-of-turn settle. Absent from the serialized shape when
    /// `None`, so plans written before this field existed — and
    /// steps that never carry a reason — serialize byte-identically
    /// to the old shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Parallel-chat ownership (design §2.2): the TurnPool
    /// `turn_id` of the turn that published this step, stamped at
    /// publish time in [`save_plan_at`] from the turn-meta
    /// task-local. The end-of-turn settle only settles steps its own
    /// turn owns (plus unowned steps when it is the last turn
    /// flying), so a finishing turn can no longer settle a parallel
    /// sibling's in-progress work. Absent from the serialized shape
    /// when `None`, so pre-pool plans serialize byte-identically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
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

/// Serializes every load→mutate→save cycle on the plans store
/// (store-race audit V3). `plans.json` is ONE global file keyed by
/// session_id; two sessions of the same bot (1:1 ∥ group ∥ DM
/// worker) publishing plans in overlapping turns each load the
/// same snapshot, and the last save drops the other session's
/// plan at the whole-file level. The guard lives in the two
/// innermost mutators (`save_plan_at` / `move_plan_at`) only:
/// `settle_plan_at` and `note_step_failure_at` funnel into
/// `save_plan_at` and must not wrap it, or a plain Mutex would
/// deadlock. Their pre-load outside the guard is safe for the
/// audited loss class: they replace only their OWN session's key,
/// and same-key replace is the store's intended semantics.
static STORE_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn store_write_lock() -> std::sync::MutexGuard<'static, ()> {
    STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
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
            turn_id: None,
        });
    }
    Ok(steps)
}

/// Move the plan stored under `from` to `to` (session-scoping
/// migration): only when `to` has no plan and `from` has one —
/// the same claim semantics as the session-history claim, so a
/// legacy plan is adopted by exactly one scoped session and
/// never copied to two. Returns whether the move happened.
pub fn move_plan_at(path: &Path, from: &str, to: &str) -> bool {
    if from == to {
        return false;
    }
    let _guard = store_write_lock();
    let mut all = load_all_at(path);
    if all.contains_key(to) {
        return false;
    }
    let Some(plan) = all.remove(from) else {
        return false;
    };
    all.insert(to.to_string(), plan);
    save_all_at(path, &all).is_ok()
}

/// Route-facing wrapper over [`move_plan_at`] on the real store.
pub fn move_plan(from: &str, to: &str) -> bool {
    move_plan_at(&plans_path(), from, to)
}

/// Store-facing wrapper over [`save_plan_at`] on the real store
/// (P3: the plan-approval gate replaces a plan with the owner's
/// edited steps through here).
pub fn save_plan(session_id: &str, steps: Vec<PlanStep>) -> Result<SessionPlan, ToolError> {
    save_plan_at(&plans_path(), session_id, steps)
}

pub fn save_plan_at(path: &Path, session_id: &str, steps: Vec<PlanStep>) -> Result<SessionPlan, ToolError> {
    save_plan_at_inner(path, session_id, steps, true)
}

/// `save_plan_at` with explicit ownership stamping control.
///
/// Publish paths (the `update_plan` tool, the plan-gate edit) stamp
/// every still-open step that has no owner with the CURRENT turn's
/// `turn_id` (from the turn-meta task-local), so the end-of-turn
/// settle can tell whose steps are whose among parallel turns.
/// Internal re-saves that must not claim steps for the calling turn
/// — settle and failure-note paths — pass `stamp = false`.
fn save_plan_at_inner(
    path: &Path,
    session_id: &str,
    mut steps: Vec<PlanStep>,
    stamp: bool,
) -> Result<SessionPlan, ToolError> {
    if stamp {
        if let Some(turn_id) = crate::server::turn_pool::current_turn_id() {
            for step in steps.iter_mut() {
                if step.turn_id.is_none()
                    && (step.status == "pending" || step.status == "in_progress")
                {
                    step.turn_id = Some(turn_id.clone());
                }
            }
        }
    }
    let _guard = store_write_lock();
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

/// End-of-turn settle, in place. The turn is over, so a step still
/// open is by definition not being worked on any more, and leaving
/// it "open" would make the next turn's gate and re-injection treat
/// a dead plan as live work. Open steps settle by what the record
/// says about them:
///
/// - An `in_progress` step carrying a recorded failure reason
///   (model-supplied, or the harness's tool-failure note) becomes
///   `failed`, keeping that reason verbatim — the step WAS being
///   worked on and something on it demonstrably went wrong, so
///   calling it merely "blocked" would hide the outcome.
/// - Any other `pending`/`in_progress` step becomes `blocked` with
///   [`SETTLE_ERROR`] as its reason — unless it already carries a
///   model-supplied `error`, which is preserved verbatim (the
///   model's own reason is more specific than the generic settle
///   reason, which is only filled in when absent).
///
/// `done`, already-`blocked` and already-`failed` steps are
/// untouched. Returns whether any step changed.
pub fn settle_steps(steps: &mut [PlanStep]) -> bool {
    let mut changed = false;
    for step in steps.iter_mut() {
        if step.status == "in_progress" && step.error.is_some() {
            step.status = "failed".to_string();
            changed = true;
        } else if step.status == "pending" || step.status == "in_progress" {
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
    save_plan_at_inner(path, session_id, plan.steps, false).is_ok()
}

/// Per-turn settle for parallel turns (design §2.2): settle ONLY
/// the steps the finishing turn owns (`turn_id` match), in place —
/// plan order is untouched. Steps owned by a sibling turn still
/// flying are never touched. Unowned steps (published before the
/// pool, or by a surface without turn-meta) are settled only when
/// `settle_unowned` holds — the caller passes it when this turn is
/// the LAST one flying for the conversation, so the fallback keeps
/// the pre-pool behaviour for the final settler instead of leaking
/// open steps forever.
pub fn settle_plan_for_turn_at(
    path: &Path,
    session_id: &str,
    turn_id: &str,
    settle_unowned: bool,
) -> bool {
    let Some(mut plan) = load_plan_at(path, session_id) else {
        return false;
    };
    let mut selected: Vec<PlanStep> = plan
        .steps
        .iter()
        .filter(|s| {
            s.turn_id.as_deref() == Some(turn_id)
                || (settle_unowned && s.turn_id.is_none())
        })
        .cloned()
        .collect();
    if !settle_steps(&mut selected) {
        return false;
    }
    // Write the settled copies back into their original slots:
    // selection preserved order, so a linear walk reassigns them.
    let mut iter = selected.into_iter();
    for step in plan.steps.iter_mut() {
        let is_selected = step.turn_id.as_deref() == Some(turn_id)
            || (settle_unowned && step.turn_id.is_none());
        if is_selected {
            if let Some(settled) = iter.next() {
                *step = settled;
            }
        }
    }
    save_plan_at_inner(path, session_id, plan.steps, false).is_ok()
}

/// [`settle_plan_for_turn_at`] on the real store.
pub fn settle_plan_for_turn(session_id: &str, turn_id: &str, settle_unowned: bool) -> bool {
    settle_plan_for_turn_at(&plans_path(), session_id, turn_id, settle_unowned)
}

/// Settle the stored plan for a session on the real store (see
/// [`settle_plan_at`]). Called by the chat route when a turn ends,
/// on both the JSON and SSE completion paths.
pub fn settle_plan(session_id: &str) -> bool {
    settle_plan_at(&plans_path(), session_id)
}

/// Collapse a raw tool observation into the one-line reason recorded
/// on a step: observations are raw tool output (multi-line, possibly
/// long), so whitespace is collapsed and the result capped at the
/// step-text budget. The tool name prefixes the reason unless the
/// observation already names the tool (the common `Error: tool
/// '<name>' …` shape) — a bare output like "HTTP 403" must still
/// say WHICH call failed.
fn failure_reason(tool_name: &str, observation: &str) -> String {
    let one_line = observation.split_whitespace().collect::<Vec<_>>().join(" ");
    let reason = if one_line.is_empty() {
        format!("{tool_name}: tool call failed")
    } else if one_line.contains(tool_name) {
        one_line
    } else {
        format!("{tool_name}: {one_line}")
    };
    reason.chars().take(MAX_STEP_CHARS).collect()
}

/// Record a harness-observed tool failure on the session's current
/// in-progress step at `path`: the step's `error` becomes the
/// failure reason, and the updated plan is persisted. This is what
/// lets the plan card tell the truth about a step whose tool failed
/// (e.g. a search) instead of leaving its outcome to whatever status
/// the model happens to publish next.
///
/// Deliberately conservative:
/// - No plan, or no step in progress → nothing is recorded (a
///   failure outside any step has no honest home on the plan).
/// - Only the FIRST failure on the step is kept — it is usually the
///   root cause; later noise (retries of the same call) must not
///   bury it.
/// - The step's STATUS is not touched: the model may still recover
///   (retry, another approach) and publish the step done — its next
///   `update_plan` replaces the whole plan, note included, which is
///   exactly right when the step ultimately succeeded. The failure
///   becomes the step's settled outcome only if the turn ends with
///   the step still in progress (see [`settle_steps`]).
///
/// Returns whether a failure was recorded.
pub fn note_step_failure_at(
    path: &Path,
    session_id: &str,
    tool_name: &str,
    observation: &str,
) -> bool {
    let Some(mut plan) = load_plan_at(path, session_id) else {
        return false;
    };
    let Some(step) = plan.steps.iter_mut().find(|s| s.status == "in_progress") else {
        return false;
    };
    if step.error.is_some() {
        return false;
    }
    step.error = Some(failure_reason(tool_name, observation));
    save_plan_at_inner(path, session_id, plan.steps, false).is_ok()
}

/// [`note_step_failure_at`] on the real store, for the ReAct loop:
/// resolves the per-turn [`PLAN_CONTEXT`] itself (a no-op outside a
/// plan context) and streams the updated plan to the UI, so the
/// failure note appears on the live card as soon as it is known —
/// not only after the turn settles. Returns whether a failure was
/// recorded.
pub fn note_step_failure(tool_name: &str, observation: &str) -> bool {
    let Ok(ctx) = PLAN_CONTEXT.try_with(|c| c.clone()) else {
        return false;
    };
    if !note_step_failure_at(&plans_path(), &ctx.session_id, tool_name, observation) {
        return false;
    }
    if let Some(tx) = &ctx.progress {
        if let Some(plan) = load_plan(&ctx.session_id) {
            let detail = serde_json::to_string(&plan.steps).unwrap_or_default();
            let _ = tx.send(TurnPhase::with_detail("plan", &detail));
        }
    }
    true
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
         When the plan has 3+ steps and the order or branching between them matters, \
         you may accompany your reply with ONE compact ```mermaid flowchart of the \
         same steps (the turn policy's process-diagram convention); skip it when the \
         checklist alone already makes the flow obvious. \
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
