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
    /// Evidence pointer for a completed step (P4, 2026-11-14): a
    /// file path, URL, or tool-result reference produced by the
    /// run that did the work. `None` on steps completed before
    /// evidence existed — and on any step whose completion claim
    /// has not been backed yet; the finalize gate in the harness
    /// bounces a turn once when a step IT claimed done carries no
    /// evidence. Old goals.json files have no such field and load
    /// unchanged (`serde(default)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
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

/// Serializes every load→mutate→save cycle on the goals store
/// (store-race audit V2). `goals.json` is ONE global file keyed by
/// bot_id; a Goal Runner continuation for bot A, an owner turn of
/// bot B, and the owner clicking pause/notes in the Goal panel are
/// concurrent writers on it, and unlocked writers each load the
/// same snapshot — the last save silently drops another bot's goal
/// or progress record. Every mutator below takes the guard for its
/// whole read-modify-write; mutators never call each other, so a
/// plain Mutex cannot deadlock here.
static STORE_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn store_write_lock() -> std::sync::MutexGuard<'static, ()> {
    STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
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
            evidence: None,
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
    let _guard = store_write_lock();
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

/// Longest evidence pointer kept on a step.
pub const MAX_EVIDENCE_CHARS: usize = 300;

/// Apply one progress update to the bot's active goal: mark steps
/// done (1-based indices, as rendered in the prompt block), attach
/// evidence pointers to steps (P4 — an evidence-only call is a
/// valid update: it is how a bounced turn backs a claim it already
/// made), append new steps, add a timestamped note, and/or close
/// the goal out (`done` / `dropped`). All indices are validated
/// before anything is saved, so a bad index never leaves a
/// half-applied update.
#[allow(clippy::too_many_arguments)]
pub(crate) fn progress_at(
    path: &Path,
    bot_id: &str,
    done_steps: &[usize],
    new_step_texts: &[String],
    note: Option<&str>,
    status: Option<&str>,
    evidence: &[(usize, String)],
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
    // Evidence pairs: trim pointers, reject blanks — an empty
    // pointer backs nothing.
    let mut evidence_pairs: Vec<(usize, String)> = Vec::with_capacity(evidence.len());
    for (idx, pointer) in evidence {
        let pointer = pointer.trim();
        if pointer.is_empty() {
            return Err(ToolError::InvalidArgs(
                "evidence pointer is empty — pass the file path, URL, or result \
                 reference that proves the step"
                    .to_string(),
            ));
        }
        evidence_pairs.push((
            *idx,
            pointer.chars().take(MAX_EVIDENCE_CHARS).collect(),
        ));
    }
    if done_steps.is_empty()
        && new_steps.is_empty()
        && note.is_none()
        && status.is_none()
        && evidence_pairs.is_empty()
    {
        return Err(ToolError::InvalidArgs(
            "nothing to update: pass done_steps, add_steps, note, status, or evidence"
                .to_string(),
        ));
    }
    let _guard = store_write_lock();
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
    for (idx, _) in &evidence_pairs {
        if *idx == 0 || *idx > goal.steps.len() {
            return Err(ToolError::InvalidArgs(format!(
                "evidence index {idx} is out of range (goal has {} steps)",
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
    for (idx, pointer) in &evidence_pairs {
        goal.steps[idx - 1].evidence = Some(pointer.clone());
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
            match &step.evidence {
                Some(ev) => block.push_str(&format!(
                    "{}. [{}] {} [evidence: {}]\n",
                    i + 1,
                    mark,
                    step.text,
                    ev
                )),
                None => block.push_str(&format!("{}. [{}] {}\n", i + 1, mark, step.text)),
            }
        }
        block.push_str(
            "Khi đánh dấu một bước là xong bằng goal_progress, luôn kèm evidence: \
             đường dẫn file, URL, hoặc kết quả tool của lượt này chứng minh bước đó \
             (a step marked done without an evidence pointer will be bounced back).\n",
        );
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

/// 1-based numbers of steps marked done that carry no evidence
/// pointer yet (P4) — surfaced in the goal_progress result so the
/// model can back its claims in the same turn it made them.
pub(crate) fn steps_missing_evidence(g: &BotGoal) -> Vec<usize> {
    g.steps
        .iter()
        .enumerate()
        .filter(|(_, s)| s.done && s.evidence.as_deref().map(str::trim).unwrap_or("").is_empty())
        .map(|(i, _)| i + 1)
        .collect()
}

/// The bot's LIVE goal for owner surfaces (P6): the newest goal
/// that is `active` or `paused`. Closed goals (`done`/`dropped`)
/// are history, not the live objective.
pub(crate) fn live_goal_at(path: &Path, bot_id: &str) -> Option<BotGoal> {
    goals_at(path, bot_id)
        .into_iter()
        .rev()
        .find(|g| g.status == "active" || g.status == "paused")
}

fn live_goal_mut<'a>(goals: &'a mut [BotGoal]) -> Option<&'a mut BotGoal> {
    goals
        .iter_mut()
        .rev()
        .find(|g| g.status == "active" || g.status == "paused")
}

/// Owner action (P6): pause or resume the live goal. A paused
/// goal leaves the prompt block and the Goal Runner's sights (it
/// is not `active`), but nothing is deleted — resume restores it
/// exactly. Refused when another goal is already active on
/// resume (the one-active-goal rule still holds).
pub(crate) fn set_goal_paused_at(
    path: &Path,
    bot_id: &str,
    paused: bool,
) -> Result<BotGoal, ToolError> {
    let _guard = store_write_lock();
    let mut all = load_all_at(path);
    let goals = all.entry(bot_id.to_string()).or_default();
    if !paused {
        if goals.iter().any(|g| g.status == "active") {
            return Err(ToolError::Other(
                "another goal is already active for this bot".to_string(),
            ));
        }
    }
    let Some(goal) = live_goal_mut(goals) else {
        return Err(ToolError::Other(
            "bot has no live goal to pause or resume".to_string(),
        ));
    };
    let was_paused = goal.status == "paused";
    goal.status = if paused { "paused" } else { "active" }.to_string();
    goal.updated_at = now_secs();
    let updated = goal.clone();
    save_all_at(path, &all)?;
    if !paused && was_paused {
        // Resuming is the owner saying "try again": clear the
        // Goal Runner's SOFT repeat-guard blocks (challenge cap
        // + no-progress cap) for this bot. Denied-payment
        // records are not soft blocks — they stand until the
        // owner clears the specific record. The runner store
        // lives beside goals.json (same Boom home).
        if let Some(home) = path.parent() {
            crate::server::goal_runner::clear_soft_blocks_at(home, bot_id);
        }
    }
    Ok(updated)
}

/// Owner action (P6): drop the live goal — the same terminal
/// `dropped` status the tool path uses, so the record stays in
/// history with its steps and notes.
pub(crate) fn drop_goal_at(path: &Path, bot_id: &str) -> Result<BotGoal, ToolError> {
    let _guard = store_write_lock();
    let mut all = load_all_at(path);
    let goals = all.entry(bot_id.to_string()).or_default();
    let Some(goal) = live_goal_mut(goals) else {
        return Err(ToolError::Other("bot has no live goal to drop".to_string()));
    };
    goal.status = "dropped".to_string();
    goal.updated_at = now_secs();
    let updated = goal.clone();
    save_all_at(path, &all)?;
    Ok(updated)
}

/// Owner action (P6): replace the live goal's notes with the
/// edited list (plain texts; each is stamped now, capped like
/// tool-written notes, oldest dropped past the cap).
pub(crate) fn set_goal_notes_at(
    path: &Path,
    bot_id: &str,
    notes: &[String],
) -> Result<BotGoal, ToolError> {
    let _guard = store_write_lock();
    let mut all = load_all_at(path);
    let goals = all.entry(bot_id.to_string()).or_default();
    let Some(goal) = live_goal_mut(goals) else {
        return Err(ToolError::Other("bot has no live goal to edit".to_string()));
    };
    let now = now_secs();
    let mut kept: Vec<GoalNote> = notes
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .map(|t| GoalNote {
            text: t.chars().take(MAX_NOTE_CHARS).collect(),
            at: now,
        })
        .collect();
    let excess = kept.len().saturating_sub(MAX_GOAL_NOTES);
    if excess > 0 {
        kept.drain(..excess);
    }
    goal.notes = kept;
    goal.updated_at = now;
    let updated = goal.clone();
    save_all_at(path, &all)?;
    Ok(updated)
}

pub(crate) fn goal_json(g: &BotGoal) -> Value {
    let done = g.steps.iter().filter(|s| s.done).count();
    serde_json::json!({
        "id": g.id,
        "title": g.title,
        "detail": g.detail,
        "status": g.status,
        "steps": g.steps.iter().enumerate().map(|(i, s)| {
            let mut step = serde_json::json!({
                "n": i + 1,
                "text": s.text,
                "done": s.done,
            });
            if let Some(ev) = &s.evidence {
                step["evidence"] = Value::String(ev.clone());
            }
            step
        }).collect::<Vec<_>>(),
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
         their 1-based numbers (as shown in your goal block / goal_get) — and back \
         every step you mark done with an `evidence` pointer: a file path you wrote, \
         a URL you opened, or a tool result from THIS run that proves the step \
         happened. A completion claim without evidence is bounced back at the end \
         of the turn. Append new steps, add a short timestamped progress note, \
         and/or close the goal out with status \"done\" (achieved) or \"dropped\" \
         (abandoned — say why in the note). Call this whenever you complete a step, \
         not just at the end: the record is what future conversations see."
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
                "evidence": {
                    "type": "array",
                    "description": "Evidence pointers backing completed steps: one entry per step, {\"step\": <1-based number>, \"pointer\": \"<file path, URL, or tool-result reference produced this run>\"}. Required for steps you mark done; may also be sent alone to back a step marked done earlier.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "step": { "type": "integer" },
                            "pointer": { "type": "string" }
                        },
                        "required": ["step", "pointer"],
                        "additionalProperties": false
                    }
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
        let evidence: Vec<(usize, String)> = args
            .get("evidence")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| {
                        let step = v.get("step").and_then(Value::as_u64)? as usize;
                        let pointer = v.get("pointer").and_then(Value::as_str)?;
                        Some((step, pointer.to_string()))
                    })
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
            &evidence,
        )?;
        let mut out = serde_json::json!({
            "saved": true,
            "goal": goal_json(&goal),
        });
        let missing = steps_missing_evidence(&goal);
        if !missing.is_empty() {
            out["steps_missing_evidence"] = serde_json::json!(missing);
            out["evidence_warning"] = Value::String(format!(
                "steps {missing:?} are marked done without an evidence pointer — \
                 call goal_progress again with `evidence` for them (a file path, \
                 URL, or tool result from this run), or the completion claim will \
                 be bounced at the end of the turn"
            ));
        }
        Ok(out)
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
         notes) plus your finished goals, newest first. Also returns your Goal Runner \
         journal summary (whether the continuation engine is enabled for you, its \
         most recent run, and any live pause) so you can report what the engine has \
         been doing on your goal, your Goal Runner budget for today (the \
         configured daily turn/token budgets, what was used, what remains, \
         and how much of today's spend fell inside a long run), and your \
         most recent shift reports — the durable \
         per-run summaries of your autonomous runs (Goal Runner continuations and \
         work-until-done runs): tokens spent, steps closed with their evidence, \
         steps still open, anything parked waiting for the owner, and approvals \
         the owner denied. Your active goal is also \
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
        // The Goal Runner's journal for THIS bot (goal_runner.json):
        // whether the continuation engine is on, its most recent
        // run, and any live pause. The journal is the only record
        // of the engine's own turns — without it in this view, the
        // bot could report its goal's steps but never what the
        // engine itself did between conversations.
        let runner_store = crate::server::goal_runner::load_store();
        // Today's budget, computed by the Goal Runner's one
        // budget path — the same view the owner route returns,
        // for THIS bot (identity from the turn context above).
        let budget = crate::server::goal_runner::budget_view(&bot_id);
        let goal_runner = serde_json::json!({
            "enabled": runner_store.config_for(&bot_id).enabled,
            "budget": budget.clone(),
            "last_run": runner_store.last_run(&bot_id).map(|r| serde_json::json!({
                "goal_title": r.goal_title,
                "status": r.status,
                "started_at": r.started_at,
                "ended_at": r.ended_at,
                "outcome": r.outcome,
            })),
            "pause": runner_store.pauses.get(&bot_id).map(|p| serde_json::json!({
                "reason": p.reason,
                "since": p.since,
                "goal_title": p.goal_title,
            })),
        });
        // This bot's own shift reports (newest first, capped):
        // the durable summaries of its closed autonomous runs.
        // Identity comes from the turn context like everything
        // else in this tool — a bot only ever reads its own.
        let shift_reports = crate::server::shift_reports::list_for_bot(&bot_id, 5);
        Ok(serde_json::json!({
            "active": active,
            "history": history,
            "history_count": history.len(),
            "goal_runner": goal_runner,
            "budget": budget,
            "shift_reports": shift_reports,
        }))
    }
}

#[cfg(test)]
#[path = "goals_tests.rs"]
mod tests;
