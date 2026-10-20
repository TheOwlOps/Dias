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
    /// One of `pending` | `in_progress` | `done`.
    pub status: String,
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
            Some("done") => "done",
            _ => "pending",
        };
        steps.push(PlanStep {
            text: text.chars().take(MAX_STEP_CHARS).collect(),
            status: status.to_string(),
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
         it finishes. Always send the FULL list of steps with their current statuses. \
         Keep step texts short (one line each). Do not use it for single-step or purely \
         conversational replies."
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
                                "enum": ["pending", "in_progress", "done"],
                                "description": "pending | in_progress | done"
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
