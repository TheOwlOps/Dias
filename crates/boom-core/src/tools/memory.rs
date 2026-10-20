//! Per-bot long-term memory — the Claude/Grok-Bot-style "the bot
//! remembers you across sessions" feature.
//!
//! Facts live at `$BOOM_HOME/bot_memory.json`:
//! `{ "<bot_id>": [ {id, text, created_at}, ... ] }`. Bots save facts
//! with `remember_fact`, read them with `recall_facts`, drop stale
//! ones with `forget_fact`; the newest facts are also injected into
//! the bot's system context at the start of every turn (see
//! `resolve_bot_context`), so memory actually shapes replies instead
//! of sitting in a drawer. Users can inspect/clear a bot's memory via
//! `GET|DELETE /api/bots/{id}/memory...`.
//!
//! Bot identity comes from the per-turn `BOT_FACTORY_CONTEXT` (set by
//! the turn routes around every bot turn) — outside a bot turn the
//! tools refuse to run rather than guessing whose memory it is.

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

pub const MAX_FACTS_PER_BOT: usize = 100;
const MAX_FACT_CHARS: usize = 500;
const PROMPT_FACTS: usize = 30;
const PROMPT_BLOCK_CHARS: usize = 2_400;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryFact {
    pub id: String,
    pub text: String,
    pub created_at: i64,
}

type MemoryFile = HashMap<String, Vec<MemoryFact>>;

fn memory_path() -> PathBuf {
    boom_home_dir().join("bot_memory.json")
}

fn load_all_at(path: &Path) -> MemoryFile {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_all_at(path: &Path, data: &MemoryFile) -> Result<(), ToolError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_string_pretty(data)
        .map_err(|e| ToolError::Other(format!("memory encode: {e}")))?;
    std::fs::write(path, body)?;
    Ok(())
}

static FACT_COUNTER: AtomicU64 = AtomicU64::new(0);

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn facts_at(path: &Path, bot_id: &str) -> Vec<MemoryFact> {
    load_all_at(path).remove(bot_id).unwrap_or_default()
}

pub(crate) fn add_fact_at(path: &Path, bot_id: &str, text: &str) -> Result<MemoryFact, ToolError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(ToolError::InvalidArgs("fact text is empty".to_string()));
    }
    if text.chars().count() > MAX_FACT_CHARS {
        return Err(ToolError::InvalidArgs(format!(
            "fact is too long (max {MAX_FACT_CHARS} chars) — summarize it"
        )));
    }
    let mut all = load_all_at(path);
    let facts = all.entry(bot_id.to_string()).or_default();
    if let Some(existing) = facts.iter().find(|f| f.text == text) {
        return Ok(existing.clone());
    }
    if facts.len() >= MAX_FACTS_PER_BOT {
        return Err(ToolError::Other(format!(
            "memory is full ({MAX_FACTS_PER_BOT} facts) — forget stale facts with forget_fact first"
        )));
    }
    let n = FACT_COUNTER.fetch_add(1, Ordering::Relaxed);
    let fact = MemoryFact {
        id: format!("mem_{}_{}_{}", now_secs(), std::process::id(), n),
        text: text.to_string(),
        created_at: now_secs(),
    };
    facts.push(fact.clone());
    save_all_at(path, &all)?;
    Ok(fact)
}

pub(crate) fn remove_fact_at(path: &Path, bot_id: &str, fact_id: &str) -> Result<bool, ToolError> {
    let mut all = load_all_at(path);
    let Some(facts) = all.get_mut(bot_id) else {
        return Ok(false);
    };
    let before = facts.len();
    facts.retain(|f| f.id != fact_id);
    let removed = facts.len() != before;
    if removed {
        save_all_at(path, &all)?;
    }
    Ok(removed)
}

/// The system-prompt block injected at turn start (None when the bot
/// has no facts yet).
pub(crate) fn memory_prompt_block_at(path: &Path, bot_id: &str) -> Option<String> {
    let facts = facts_at(path, bot_id);
    if facts.is_empty() {
        return None;
    }
    let mut block = String::from(
        "## Your long-term memory\nFacts you saved about this user and your work together \
         in earlier conversations. Use them naturally; update them with remember_fact / \
         forget_fact when they change:\n",
    );
    for fact in facts.iter().rev().take(PROMPT_FACTS) {
        let line = format!("- {}\n", fact.text);
        if block.chars().count() + line.chars().count() > PROMPT_BLOCK_CHARS {
            break;
        }
        block.push_str(&line);
    }
    Some(block.trim_end().to_string())
}

pub fn facts_for(bot_id: &str) -> Vec<MemoryFact> {
    facts_at(&memory_path(), bot_id)
}

pub fn remove_fact(bot_id: &str, fact_id: &str) -> Result<bool, ToolError> {
    remove_fact_at(&memory_path(), bot_id, fact_id)
}

/// Injected when a bot has no facts yet, so it knows the memory
/// tools exist and when to reach for them (without this, models
/// happily *promise* to remember and never call the tool).
pub const MEMORY_EMPTY_HINT: &str = "## Your long-term memory\nYou have memory tools \
    (remember_fact, recall_facts, forget_fact). When the user tells you durable facts \
    about themselves — name, preferences, projects, decisions, how they like things \
    done — save them with remember_fact so future conversations remember. Do not just \
    say you will remember: call the tool.";

pub fn memory_prompt_block(bot_id: &str) -> Option<String> {
    memory_prompt_block_at(&memory_path(), bot_id)
}

fn current_bot_id() -> Result<String, ToolError> {
    BOT_FACTORY_CONTEXT
        .try_with(|ctx| ctx.requester_bot_id.clone())
        .map_err(|_| {
            ToolError::Other(
                "memory tools only work inside a bot conversation".to_string(),
            )
        })
}

fn fact_json(f: &MemoryFact) -> Value {
    serde_json::json!({ "id": f.id, "text": f.text, "created_at": f.created_at })
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

pub struct RememberFact;

#[async_trait]
impl Tool for RememberFact {
    fn name(&self) -> &str {
        "remember_fact"
    }
    fn description(&self) -> &str {
        "Save one durable fact to YOUR long-term memory for this user (preferences, names, \
         projects, decisions, how they like things done). The fact is shown to you at the \
         start of every future conversation, across sessions. Save facts worth remembering \
         — not transcripts or one-off details. One fact per call, short and self-contained."
    }
    fn schema(&self) -> Value {
        schema_of(&[("text", "string", "The fact to remember")], &["text"])
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = current_bot_id()?;
        let text = req_str(&args, "text")?;
        let fact = add_fact_at(&memory_path(), &bot_id, &text)?;
        Ok(serde_json::json!({
            "saved": true,
            "fact": fact_json(&fact),
            "total": facts_for(&bot_id).len(),
        }))
    }
}

pub struct RecallFacts;

#[async_trait]
impl Tool for RecallFacts {
    fn name(&self) -> &str {
        "recall_facts"
    }
    fn description(&self) -> &str {
        "List the facts in your long-term memory (optionally filtered by a `query` \
         substring). Your newest facts are also injected automatically at the start of \
         every conversation — use this when you need the full list or a specific detail."
    }
    fn schema(&self) -> Value {
        schema_of(&[("query", "string", "Optional substring filter")], &[])
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = current_bot_id()?;
        let query = opt_str(&args, "query", "").to_lowercase();
        let facts: Vec<Value> = facts_for(&bot_id)
            .iter()
            .filter(|f| query.is_empty() || f.text.to_lowercase().contains(&query))
            .map(fact_json)
            .collect();
        Ok(serde_json::json!({ "count": facts.len(), "facts": facts }))
    }
}

pub struct ForgetFact;

#[async_trait]
impl Tool for ForgetFact {
    fn name(&self) -> &str {
        "forget_fact"
    }
    fn description(&self) -> &str {
        "Delete one fact from your long-term memory by its id (from recall_facts) — use \
         when a fact is wrong, outdated, or the user asks you to forget it."
    }
    fn schema(&self) -> Value {
        schema_of(&[("id", "string", "Fact id from recall_facts")], &["id"])
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = current_bot_id()?;
        let id = req_str(&args, "id")?;
        let removed = remove_fact(&bot_id, &id)?;
        Ok(serde_json::json!({ "removed": removed }))
    }
}

#[cfg(test)]
#[path = "memory_tests.rs"]
mod tests;
