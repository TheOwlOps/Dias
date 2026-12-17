//! Per-bot standing brief — the AGENTS.md-style file a bot keeps for
//! itself: its role, standing instructions, and conventions settled
//! with the user.
//!
//! The brief lives at `$DIAS_HOME/bots/<bot_id>/BRIEF.md` — the same
//! per-bot directory family as the browser pool's on-disk profiles.
//! When the file exists, its content is injected into every turn's
//! system context (see `resolve_bot_context`) under a labeled header,
//! so the brief steers behavior across sessions instead of having to
//! be re-explained each conversation.
//!
//! File tools cannot write it: they are rooted at the process working
//! directory (`tools_root`), which does not cover `$DIAS_HOME`. So
//! the bot maintains its brief through the `bot_brief` tool below.
//! Users can also edit the file directly — injection re-reads it
//! every turn.
//!
//! Bot identity comes from the per-turn `BOT_FACTORY_CONTEXT` (set by
//! the turn routes around every bot turn), exactly like the memory
//! tools — outside a bot turn the tool refuses to run rather than
//! guessing whose brief it is.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::Value;
use sha1::{Digest, Sha1};

use crate::groups::bot_factory::BOT_FACTORY_CONTEXT;
use crate::server::state::dias_home_dir;
use super::{opt_str, req_str, schema_of, Tool, ToolError};

/// Max brief size, in chars. The write path enforces it, so what a
/// bot saves is exactly what gets injected; the inject path caps
/// again defensively (a hand-edited file may be longer) and marks
/// the truncation visibly instead of silently dropping the tail.
pub const MAX_BRIEF_CHARS: usize = 4_000;

/// Directory name for a bot under `$DIAS_HOME/bots/`. Mirrors the
/// browser sidecar's `sanitizeBotId` exactly, so `BRIEF.md` lands in
/// the same per-bot directory as the bot's browser profile:
/// filename-safe ids pass through unchanged; anything else has runs
/// of unsafe chars collapsed to `_`, leading dots stripped, and —
/// when the result differs from the original (or is empty) — a short
/// sha1 suffix of the original id, so two distinct ids never share
/// a directory and no id can traverse out of `bots/`.
fn bot_dir_name(bot_id: &str) -> String {
    let mut cleaned = String::with_capacity(bot_id.len());
    let mut in_unsafe_run = false;
    for c in bot_id.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            cleaned.push(c);
            in_unsafe_run = false;
        } else if !in_unsafe_run {
            cleaned.push('_');
            in_unsafe_run = true;
        }
    }
    let cleaned = cleaned.trim_start_matches('.').to_string();
    if !cleaned.is_empty() && cleaned == bot_id {
        return cleaned;
    }
    let hash = format!("{:x}", Sha1::digest(bot_id.as_bytes()));
    if cleaned.is_empty() {
        format!("bot-{}", &hash[..8])
    } else {
        format!("{}-{}", cleaned, &hash[..8])
    }
}

pub(crate) fn brief_path_at(home: &Path, bot_id: &str) -> PathBuf {
    home.join("bots").join(bot_dir_name(bot_id)).join("BRIEF.md")
}

/// The brief text stored at `path`: `None` when the file is missing,
/// unreadable, or blank (a whitespace-only brief steers nothing).
pub(crate) fn read_brief_at(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub(crate) fn write_brief_at(path: &Path, content: &str) -> Result<(), ToolError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, content)?;
    Ok(())
}

/// Remove the brief file; `Ok(false)` when there was nothing to clear.
pub(crate) fn clear_brief_at(path: &Path) -> Result<bool, ToolError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(ToolError::Io(e)),
    }
}

/// Cap `content` at [`MAX_BRIEF_CHARS`] on a char boundary; the bool
/// reports whether anything was cut.
fn cap_brief(content: &str) -> (String, bool) {
    if content.chars().count() <= MAX_BRIEF_CHARS {
        (content.to_string(), false)
    } else {
        (
            content.chars().take(MAX_BRIEF_CHARS).collect(),
            true,
        )
    }
}

/// The system-prompt block injected at turn start (None when the bot
/// has no brief). The header labels the file as the bot's own
/// standing instructions — maintained by the bot itself via
/// `bot_brief`, or edited by the user on disk.
pub(crate) fn brief_prompt_block_at(home: &Path, bot_id: &str) -> Option<String> {
    let content = read_brief_at(&brief_path_at(home, bot_id))?;
    let (body, truncated) = cap_brief(&content);
    let mut block = String::from(
        "## Brief thường trực của bot này (BRIEF.md)\n\
         Standing instructions you maintain for yourself in BRIEF.md — your role, \
         conventions, and how you work with this user. Follow them in every turn; \
         when they change, update the file with the bot_brief tool instead of \
         just saying you will.\n",
    );
    block.push_str(&body);
    if truncated {
        block.push_str(
            "\n[… brief truncated — BRIEF.md is longer than 4000 chars; \
             the rest is not shown. Condense it with bot_brief …]",
        );
    }
    Some(block)
}

pub fn brief_prompt_block(bot_id: &str) -> Option<String> {
    brief_prompt_block_at(&dias_home_dir(), bot_id)
}

fn current_bot_id() -> Result<String, ToolError> {
    BOT_FACTORY_CONTEXT
        .try_with(|ctx| ctx.requester_bot_id.clone())
        .map_err(|_| {
            ToolError::Other(
                "bot_brief only works inside a bot conversation".to_string(),
            )
        })
}

/// The `bot_brief` tool's logic with home + identity resolved — the
/// `Tool` impl below is a thin wrapper over this (the same `_at`
/// shape as the memory tools) so tests drive the roundtrip directly.
pub(crate) fn run_bot_brief(
    home: &Path,
    bot_id: &str,
    args: &Value,
) -> Result<Value, ToolError> {
    let action = req_str(args, "action")?;
    let path = brief_path_at(home, bot_id);
    match action.as_str() {
        "get" => Ok(match read_brief_at(&path) {
            Some(content) => serde_json::json!({
                "exists": true,
                "content": content,
                "chars": content.chars().count(),
            }),
            None => serde_json::json!({
                "exists": false,
                "content": "",
                "chars": 0,
            }),
        }),
        "set" => {
            let content = opt_str(args, "content", "").trim().to_string();
            if content.is_empty() {
                let cleared = clear_brief_at(&path)?;
                return Ok(serde_json::json!({ "saved": false, "cleared": cleared }));
            }
            let chars = content.chars().count();
            if chars > MAX_BRIEF_CHARS {
                return Err(ToolError::InvalidArgs(format!(
                    "brief is too long ({chars} chars, max {MAX_BRIEF_CHARS}) — \
                     a brief is standing instructions, not a document; condense it"
                )));
            }
            write_brief_at(&path, &content)?;
            Ok(serde_json::json!({ "saved": true, "chars": chars }))
        }
        other => Err(ToolError::InvalidArgs(format!(
            "unknown action '{other}' — use \"get\" or \"set\""
        ))),
    }
}

// ---------------------------------------------------------------------------
// Tool
// ---------------------------------------------------------------------------

pub struct BotBrief;

#[async_trait]
impl Tool for BotBrief {
    fn name(&self) -> &str {
        "bot_brief"
    }
    fn description(&self) -> &str {
        "Read or rewrite YOUR standing brief (BRIEF.md): your role, standing \
         instructions and conventions for working with this user. The brief is \
         injected into your context at the start of every conversation, across \
         sessions — keep it short (max 4000 chars), current and self-contained. \
         action \"get\" returns the current brief; action \"set\" replaces it \
         with `content` (empty content clears it). Update it when your role or \
         the user's standing instructions change — do not just say you will."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "action",
                    "string",
                    "\"get\" to read your current brief, \"set\" to replace it",
                ),
                (
                    "content",
                    "string",
                    "The full new brief text (set only; empty clears the brief)",
                ),
            ],
            &["action"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = current_bot_id()?;
        run_bot_brief(&dias_home_dir(), &bot_id, &args)
    }
}

#[cfg(test)]
#[path = "brief_tests.rs"]
mod tests;
