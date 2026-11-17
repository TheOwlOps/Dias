//! Routine drafts (Wave 3): chat-first routine creation, core side.
//!
//! When an owner asks a bot in chat to set up a routine, the bot
//! stages a DRAFT with the `routine_draft` tool instead of creating
//! a live job: nothing is scheduled until the owner reviews the
//! draft in the desktop Routines editor and saves it (saving goes
//! through the ordinary cron create route, which is where webhook
//! secrets are generated — drafts therefore never carry webhook
//! triggers). Drafts persist at `$BOOM_HOME/routine-drafts.json`
//! (owner-only, atomic writes, in the style of the tickets/crons
//! stores), have no expiry, and are capped at
//! [`MAX_DRAFTS_PER_BOT`] per bot.
//!
//! HTTP surface (owner routes, token-gated like every `/api/bots`
//! route): `GET /api/bots/{id}/routine-drafts` lists one bot's
//! drafts, `DELETE /api/bots/{id}/routine-drafts/{draft_id}`
//! discards one. There is deliberately NO HTTP create — the tool
//! writes in-process.

use std::path::Path;
use std::sync::Mutex;

use axum::{extract::Path as AxumPath, Json};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::state::boom_home_dir;
use super::ApiError;
use crate::tools::cron::{CronSchedule, CronTrigger};
use crate::tools::ToolError;

/// Maximum staged drafts per bot; the tool refuses beyond this and
/// tells the bot to ask the owner to clear drafts.
pub const MAX_DRAFTS_PER_BOT: usize = 10;

/// Serializes read-modify-write cycles on `routine-drafts.json`.
static FILE_LOCK: Mutex<()> = Mutex::new(());

/// One staged routine draft. `schedule` / `trigger` use the SAME
/// JSON shapes as the create-job body (the `tools::cron` types), so
/// the editor can hand them straight to the create route on save.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RoutineDraft {
    /// `draft_` + 16 hex chars.
    pub id: String,
    pub bot_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<CronSchedule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<CronTrigger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver_to: Option<String>,
    /// Epoch seconds.
    pub created_at: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct DraftFile {
    #[serde(default)]
    drafts: Vec<RoutineDraft>,
}

fn load_drafts_at(path: &Path) -> Vec<RoutineDraft> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<DraftFile>(&s).ok())
        .map(|f| f.drafts)
        .unwrap_or_default()
}

/// Owner-only atomic save (drafts carry routine prompts; keep the
/// file 0600 like the other BOOM_HOME stores).
fn save_drafts_at(path: &Path, drafts: &[RoutineDraft]) -> Result<(), ToolError> {
    // A torn/corrupt drafts file loads as empty; quarantine the
    // corrupt original BEFORE this save overwrites it (tickets.json
    // F6 pattern) instead of silently destroying it.
    if let Ok(existing) = std::fs::read_to_string(path) {
        if serde_json::from_str::<DraftFile>(&existing).is_err() {
            super::state::quarantine_corrupt_file(path, "routine-drafts");
        }
    }
    let body = serde_json::to_string_pretty(&DraftFile {
        drafts: drafts.to_vec(),
    })
    .map_err(|e| ToolError::Other(format!("routine draft encode: {e}")))?;
    let (Some(dir), Some(name)) = (
        path.parent(),
        path.file_name().map(|n| n.to_string_lossy().into_owned()),
    ) else {
        return Err(ToolError::Other(format!(
            "routine draft store path has no parent/name: {}",
            path.display()
        )));
    };
    super::state::atomic_write_secret(dir, &name, &body)
        .map_err(|e| ToolError::Other(format!("routine draft save: {e}")))?;
    Ok(())
}

fn new_draft_id() -> String {
    let uuid = uuid::Uuid::new_v4().simple().to_string();
    format!("draft_{}", &uuid[..16])
}

/// All drafts for one bot, oldest first.
pub fn list_drafts_at(home: &Path, bot_id: &str) -> Vec<RoutineDraft> {
    load_drafts_at(&home.join("routine-drafts.json"))
        .into_iter()
        .filter(|d| d.bot_id == bot_id)
        .collect()
}

/// Stage a draft. Enforces the per-bot cap under the file lock.
#[allow(clippy::too_many_arguments)]
pub fn add_draft_at(
    home: &Path,
    bot_id: &str,
    name: Option<&str>,
    prompt: &str,
    schedule: Option<CronSchedule>,
    trigger: Option<CronTrigger>,
    deliver_to: Option<String>,
    now: i64,
) -> Result<RoutineDraft, ToolError> {
    let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = home.join("routine-drafts.json");
    let mut drafts = load_drafts_at(&path);
    let count = drafts.iter().filter(|d| d.bot_id == bot_id).count();
    if count >= MAX_DRAFTS_PER_BOT {
        return Err(ToolError::InvalidArgs(format!(
            "bot '{bot_id}' already has {count} staged routine drafts \
             (max {MAX_DRAFTS_PER_BOT}) — ask the owner to review and \
             clear some drafts in the Routines editor first"
        )));
    }
    let draft = RoutineDraft {
        id: new_draft_id(),
        bot_id: bot_id.to_string(),
        name: name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        prompt: prompt.to_string(),
        schedule,
        trigger,
        deliver_to,
        created_at: now,
    };
    drafts.push(draft.clone());
    save_drafts_at(&path, &drafts)?;
    Ok(draft)
}

/// Discard EVERY draft of one bot (the bot itself is being
/// deleted — its staged drafts must not linger for a bot that no
/// longer exists). Returns how many drafts were removed.
pub fn remove_drafts_for_bot_at(
    home: &Path,
    bot_id: &str,
) -> Result<usize, ToolError> {
    let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = home.join("routine-drafts.json");
    let mut drafts = load_drafts_at(&path);
    let before = drafts.len();
    drafts.retain(|d| d.bot_id != bot_id);
    let removed = before - drafts.len();
    if removed > 0 {
        save_drafts_at(&path, &drafts)?;
    }
    Ok(removed)
}

/// Discard one draft of one bot. `Ok(false)` when no such draft
/// exists FOR THAT BOT (drafts are bot-scoped on every surface).
pub fn remove_draft_at(
    home: &Path,
    bot_id: &str,
    draft_id: &str,
) -> Result<bool, ToolError> {
    let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = home.join("routine-drafts.json");
    let mut drafts = load_drafts_at(&path);
    let before = drafts.len();
    drafts.retain(|d| !(d.id == draft_id && d.bot_id == bot_id));
    if drafts.len() == before {
        return Ok(false);
    }
    save_drafts_at(&path, &drafts)?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// Owner endpoints
// ---------------------------------------------------------------------------

/// `GET /api/bots/{id}/routine-drafts` → `{drafts: [...]}` — that
/// bot's staged drafts only.
pub async fn list_bot_routine_drafts(AxumPath(bot_id): AxumPath<String>) -> Json<Value> {
    let drafts = list_drafts_at(&boom_home_dir(), &bot_id);
    Json(json!({ "bot_id": bot_id, "drafts": drafts }))
}

/// `DELETE /api/bots/{id}/routine-drafts/{draft_id}` → `{ok: true}`;
/// unknown (or another bot's) draft → 404.
pub async fn delete_bot_routine_draft(
    AxumPath((bot_id, draft_id)): AxumPath<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let removed = remove_draft_at(&boom_home_dir(), &bot_id, &draft_id)
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    if !removed {
        return Err(ApiError::not_found(format!(
            "unknown routine draft: {draft_id}"
        )));
    }
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
#[path = "routine_drafts_tests.rs"]
mod routine_drafts_tests;
