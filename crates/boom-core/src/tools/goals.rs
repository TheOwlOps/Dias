//! Per-bot durable goals — the "objective the bot keeps pursuing
//! across conversations" layer (audit P2: core had per-turn plans
//! and per-fact memory, but no durable objective concept).
//!
//! Goals live at `$BOOM_HOME/goals.json`:
//! `{ "<bot_id>": [ {id, title, detail, status, steps, notes,
//! created_at, updated_at}, ... ] }` — the full history per bot,
//! newest goals appended last. A bot has AT MOST ONE `active` goal
//! in v1: `goal_set` refuses while another goal is active, so the
//! bot must close the current one out (`goal_progress` with
//! status done/dropped) before taking on a new objective. The
//! active goal is injected into the bot's system context at the
//! start of every turn (see `resolve_bot_context`), which is what
//! makes it survive across turns and sessions instead of dying
//! with the conversation that created it.
//!
//! Bot identity comes from the per-turn `BOT_FACTORY_CONTEXT`
//! (same as the memory tools) — outside a bot turn the tools
//! refuse to run rather than guessing whose goal it is.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::groups::bot_factory::BOT_FACTORY_CONTEXT;
use crate::server::state::boom_home_dir;
use super::{opt_str, req_str, schema_of, Tool, ToolError};

pub const MAX_GOAL_TITLE_CHARS: usize = 200;
pub const MAX_GOAL_DETAIL_CHARS: usize = 1_000;
pub const MAX_GOAL_STEPS: usize = 20;
pub const MAX_STEP_CHARS: usize = 200;
pub const MAX_GOAL_NOTES: usize = 10;
pub const MAX_NOTE_CHARS: usize = 300;
const PROMPT_BLOCK_CHARS: usize = 1_600;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GoalStep {
    pub text: String,
    pub done: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GoalNote {
    pub text: String,
    pub at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BotGoal {
    pub id: String,
    pub title: String,
    pub detail: String,
    /// One of `active` | `done` | `dropped`.
    pub status: String,
    pub steps: Vec<GoalStep>,
    /// Progress notes, oldest first, capped at [`MAX_GOAL_NOTES`].
    #[serde(default)]
    pub notes: Vec<GoalNote>,
    pub created_at: i64,
    pub updated_at: i64,
}

type GoalFile = HashMap<String, Vec<BotGoal>>;

fn goals_path() -> PathBuf {
    boom_home_dir().join("goals.json")
}

fn load_all_at(path: &Path) -> GoalFile {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_all_at(path: &Path, data: &GoalFile) -> Result<(), ToolError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_string_pretty(data)
        .map_err(|e| ToolError::Other(format!("goal encode: {e}")))?;
    std::fs::write(path, body)?;
    Ok(())
}

static GOAL_COUNTER: AtomicU64 = AtomicU64::new(0);

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Compact local-time label, e.g. "2026-10-22 14:03" — the same
/// format the memory prompt block prefixes facts with.
fn time_label(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|utc| {
            utc.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "????-??-?? ??:??".to_string())
}

pub(crate) fn goals_at(path: &Path, bot_id: &str) -> Vec<BotGoal> {
    load_all_at(path).remove(bot_id).unwrap_or_default()
}

pub(crate) fn active_goal_at(path: &Path, bot_id: &str) -> Option<BotGoal> {
    goals_at(path, bot_id)
        .into_iter()
        .find(|g| g.status == "active")
}

/// Normalize a raw step-text list: trim, drop empties, cap each
/// step's length, enforce the step-count bound.
fn normalize_step_texts(raw: &[String]) -> Result<Vec<GoalStep>, ToolError> {
    let texts: Vec<&str> = raw
        .iter()
        .map(|s| s.trim())
        .filter(|t| !t.is_empty())
        .collect();
    if texts.len() > MAX_GOAL_STEPS {
        return Err(ToolError::InvalidArgs(format!(
            "too many steps (max {MAX_GOAL_STEPS})"
        )));
    }
    Ok(texts
        .into_iter()
        .map(|t| GoalStep {
            text: t.chars().take(MAX_STEP_CHARS).collect(),
            done: false,
        })
        .collect())
}

/// Create the bot's active goal. Fails while another goal is still
/// active — v1 keeps exactly one live objective per bot, so a new
/// goal can only replace a finished (done/dropped) one.
pub(crate) fn set_goal_at(
    path: &Path,
    bot_id: &str,
    title: &str,
    detail: &str,
    step_texts: &[String],
) -> Result<BotGoal, ToolError> {
    let title = title.trim();
    if title.is_empty() {
        return Err(ToolError::InvalidArgs("goal title is empty".to_string()));
    }
    if title.chars().count() > MAX_GOAL_TITLE_CHARS {
        return Err(ToolError::InvalidArgs(format!(
            "goal title is too long (max {MAX_GOAL_TITLE_CHARS} chars) — shorten it"
        )));
    }
    let detail: String = detail
        .trim()
        .chars()
        .take(MAX_GOAL_DETAIL_CHARS)
        .collect();
    let steps = normalize_step_texts(step_texts)?;
    let mut all = load_all_at(path);
    let goals = all.entry(bot_id.to_string()).or_default();
    if let Some(active) = goals.iter().find(|g| g.status == "active") {
        return Err(ToolError::Other(format!(
            "bot already has an active goal \"{}\" ({}) — close it first with \
             goal_progress (status \"done\" or \"dropped\"), then set the new goal",
            active.title, active.id
        )));
    }
    let n = GOAL_COUNTER.fetch_add(1, Ordering::Relaxed);
    let now = now_secs();
    let goal = BotGoal {
        id: format!("goal_{}_{}_{}", now, std::process::id(), n),
        title: title.to_string(),
        detail,
        status: "active".to_string(),
        steps,
        notes: Vec::new(),
        created_at: now,
        updated_at: now,
    };
    goals.push(goal.clone());
    save_all_at(path, &all)?;
    Ok(goal)
}

/// Apply one progress update to the bot's active goal: mark steps
/// done (1-based indices, as rendered in the prompt block), append
/// new steps, add a timestamped note, and/or close the goal out
/// (`done` / `dropped`). All indices are validated before anything
/// is saved, so a bad index never leaves a half-applied update.
#[allow(clippy::too_many_arguments)]
pub(crate) fn progress_at(
    path: &Path,
    bot_id: &str,
    done_steps: &[usize],
    new_step_texts: &[String],
    note: Option<&str>,
    status: Option<&str>,
) -> Result<BotGoal, ToolError> {
    let status = match status {
        None => None,
        Some("done") => Some("done"),
        Some("dropped") => Some("dropped"),
        Some("active") => None,
        Some(other) => {
            return Err(ToolError::InvalidArgs(format!(
                "status must be \"done\" or \"dropped\" (got \"{other}\")"
            )))
        }
    };
    let new_steps = normalize_step_texts(new_step_texts)?;
    let note = note.map(str::trim).filter(|t| !t.is_empty());
    if done_steps.is_empty() && new_steps.is_empty() && note.is_none() && status.is_none() {
        return Err(ToolError::InvalidArgs(
            "nothing to update: pass done_steps, add_steps, note, or status".to_string(),
        ));
    }
    let mut all = load_all_at(path);
    let goals = all.entry(bot_id.to_string()).or_default();
    let Some(goal) = goals.iter_mut().find(|g| g.status == "active") else {
        return Err(ToolError::Other(
            "bot has no active goal — set one with goal_set first".to_string(),
        ));
    };
    for &idx in done_steps {
        if idx == 0 || idx > goal.steps.len() {
            return Err(ToolError::InvalidArgs(format!(
                "done_steps index {idx} is out of range (goal has {} steps)",
                goal.steps.len()
            )));
        }
    }
    if goal.steps.len() + new_steps.len() > MAX_GOAL_STEPS {
        return Err(ToolError::InvalidArgs(format!(
            "goal would exceed the {MAX_GOAL_STEPS}-step cap (has {}, adding {})",
            goal.steps.len(),
            new_steps.len()
        )));
    }
    for &idx in done_steps {
        goal.steps[idx - 1].done = true;
    }
    goal.steps.extend(new_steps);
    if let Some(text) = note {
        goal.notes.push(GoalNote {
            text: text.chars().take(MAX_NOTE_CHARS).collect(),
            at: now_secs(),
        });
        // Keep only the most recent notes; the full audit trail is
        // the conversation history, not the goal record.
        let excess = goal.notes.len().saturating_sub(MAX_GOAL_NOTES);
        if excess > 0 {
            goal.notes.drain(..excess);
        }
    }
    if let Some(s) = status {
        goal.status = s.to_string();
    }
    goal.updated_at = now_secs();
    let updated = goal.clone();
    save_all_at(path, &all)?;
    Ok(updated)
}

/// The system-prompt block injected at turn start (None when the
/// bot has no active goal). Compact by design: title, start label,
/// detail, the step checklist with done/open marks, and only the
/// LATEST progress note — the bot reads the full record with
/// goal_get when it needs history.
pub(crate) fn goal_prompt_block_at(path: &Path, bot_id: &str) -> Option<String> {
    let goal = active_goal_at(path, bot_id)?;
    let mut block = String::from(
        "## Mục tiêu đang theo đuổi\n\
         The durable goal you are pursuing across conversations. Keep making progress \
         toward it in this turn when relevant; mark steps with goal_progress as they \
         complete — do not abandon the goal silently or restart it from scratch:\n",
    );
    block.push_str(&format!(
        "- \"{}\" (bắt đầu {})\n",
        goal.title,
        time_label(goal.created_at)
    ));
    if !goal.detail.is_empty() {
        block.push_str(&format!("{}\n", goal.detail));
    }
    if !goal.steps.is_empty() {
        let done = goal.steps.iter().filter(|s| s.done).count();
        block.push_str(&format!("Các bước ({done}/{} xong):\n", goal.steps.len()));
        for (i, step) in goal.steps.iter().enumerate() {
            let mark = if step.done { "x" } else { " " };
            block.push_str(&format!("{}. [{}] {}\n", i + 1, mark, step.text));
        }
    }
    if let Some(note) = goal.notes.last() {
        block.push_str(&format!(
            "Ghi chú gần nhất [{}]: {}\n",
            time_label(note.at),
            note.text
        ));
    }
    // Same discipline as the memory block: if the goal itself is
    // huge, cut the block rather than blowing the prompt budget.
    let block: String = block.chars().take(PROMPT_BLOCK_CHARS).collect();
    Some(block.trim_end().to_string())
}

pub fn goal_prompt_block(bot_id: &str) -> Option<String> {
    goal_prompt_block_at(&goals_path(), bot_id)
}

fn current_bot_id() -> Result<String, ToolError> {
    BOT_FACTORY_CONTEXT
        .try_with(|ctx| ctx.requester_bot_id.clone())
        .map_err(|_| {
            ToolError::Other("goal tools only work inside a bot conversation".to_string())
        })
}

fn goal_json(g: &BotGoal) -> Value {
    let done = g.steps.iter().filter(|s| s.done).count();
    serde_json::json!({
        "id": g.id,
        "title": g.title,
        "detail": g.detail,
        "status": g.status,
        "steps": g.steps.iter().enumerate().map(|(i, s)| serde_json::json!({
            "n": i + 1,
            "text": s.text,
            "done": s.done,
        })).collect::<Vec<_>>(),
        "steps_done": done,
        "steps_total": g.steps.len(),
        "notes": g.notes.iter().map(|n| serde_json::json!({
            "text": n.text,
            "at": n.at,
            "label": time_label(n.at),
        })).collect::<Vec<_>>(),
        "created_at": g.created_at,
        "updated_at": g.updated_at,
    })
}

fn str_list(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

pub struct GoalSet;

#[async_trait]
impl Tool for GoalSet {
    fn name(&self) -> &str {
        "goal_set"
    }
    fn description(&self) -> &str {
        "Set YOUR durable goal: the objective you keep pursuing across conversations \
         with this user (a project to finish, a metric to reach, a body of work to \
         complete). The goal is shown to you at the start of every future conversation \
         until you close it, so it survives across sessions — unlike update_plan, which \
         is per-task and per-session. You may have only ONE active goal: if one is \
         already active this fails — close it first with goal_progress \
         (status done/dropped). Give a short title, optional detail, and the concrete \
         steps you intend to take."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("title", "string", "Short goal title (max 200 chars)"),
                (
                    "detail",
                    "string",
                    "Optional longer description: what success looks like, constraints",
                ),
                (
                    "steps",
                    "array",
                    "Optional concrete steps toward the goal (max 20, one line each)",
                ),
            ],
            &["title"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = current_bot_id()?;
        let title = req_str(&args, "title")?;
        let detail = opt_str(&args, "detail", "");
        let steps = str_list(&args, "steps");
        let goal = set_goal_at(&goals_path(), &bot_id, &title, detail, &steps)?;
        Ok(serde_json::json!({
            "saved": true,
            "goal": goal_json(&goal),
        }))
    }
}

pub struct GoalProgress;

#[async_trait]
impl Tool for GoalProgress {
    fn name(&self) -> &str {
        "goal_progress"
    }
    fn description(&self) -> &str {
        "Record progress on your active goal (set with goal_set). Mark steps done by \
         their 1-based numbers (as shown in your goal block / goal_get), append new \
         steps, add a short timestamped progress note, and/or close the goal out with \
         status \"done\" (achieved) or \"dropped\" (abandoned — say why in the note). \
         Call this whenever you complete a step, not just at the end: the record is \
         what future conversations see."
    }
    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "done_steps": {
                    "type": "array",
                    "description": "1-based numbers of steps now complete.",
                    "items": { "type": "integer" }
                },
                "add_steps": {
                    "type": "array",
                    "description": "New step texts to append (goal is capped at 20 steps total).",
                    "items": { "type": "string" }
                },
                "note": {
                    "type": "string",
                    "description": "Short progress note, stored with a timestamp."
                },
                "status": {
                    "type": "string",
                    "enum": ["done", "dropped"],
                    "description": "Close the goal out: done = achieved, dropped = abandoned."
                }
            },
            "required": [],
            "additionalProperties": false
        })
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = current_bot_id()?;
        let done_steps: Vec<usize> = args
            .get("done_steps")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_u64().map(|n| n as usize))
                    .collect()
            })
            .unwrap_or_default();
        let add_steps = str_list(&args, "add_steps");
        let note = args.get("note").and_then(Value::as_str);
        let status = args.get("status").and_then(Value::as_str);
        let goal = progress_at(
            &goals_path(),
            &bot_id,
            &done_steps,
            &add_steps,
            note,
            status,
        )?;
        Ok(serde_json::json!({
            "saved": true,
            "goal": goal_json(&goal),
        }))
    }
}

pub struct GoalGet;

#[async_trait]
impl Tool for GoalGet {
    fn name(&self) -> &str {
        "goal_get"
    }
    fn description(&self) -> &str {
        "Read your goal record: the currently active goal (full steps + all progress \
         notes) plus your finished goals, newest first. Your active goal is also \
         injected automatically at the start of every conversation in compact form — \
         use this when you need the full notes or the history."
    }
    fn schema(&self) -> Value {
        schema_of(&[], &[])
    }
    async fn execute(&self, _args: Value) -> Result<Value, ToolError> {
        let bot_id = current_bot_id()?;
        let all = goals_at(&goals_path(), &bot_id);
        let active = all.iter().find(|g| g.status == "active").map(goal_json);
        // History newest first: goals are appended chronologically,
        // so finished ones come out in reverse storage order.
        let history: Vec<Value> = all
            .iter()
            .filter(|g| g.status != "active")
            .rev()
            .map(goal_json)
            .collect();
        Ok(serde_json::json!({
            "active": active,
            "history": history,
            "history_count": history.len(),
        }))
    }
}

#[cfg(test)]
#[path = "goals_tests.rs"]
mod tests;
