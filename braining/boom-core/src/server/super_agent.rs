//! Super Agent: one per-bot profile flag that applies (or removes)
//! a whole package of autonomy settings at once.
//!
//! A bot's record carries `super_agent: Option<bool>` (see
//! [`super::state::Bot`]): `Some(true)` = Super is on, `Some(false)`
//! = the owner turned it off, `None` = a legacy bot that predates
//! the profile. New bots are born Super (both storage backends set
//! the flag at creation), and the boot migration
//! ([`migrate_super_agents_at_boot`]) upgrades every legacy bot
//! exactly once — a bot that already carries `Some(_)` is never
//! touched again, so an owner's `Some(false)` survives every boot.
//!
//! Applying Super ON sets, as one package:
//! - the bot record's `proactive_enabled` override to `true`
//!   (Proactive Messages ride the profile; the owner's per-bot
//!   override still wins afterwards — see
//!   `server::proactive::effective_enabled`);
//! - the bot record's `initiative_enabled` override to `true`
//!   (Initiative-lite stays suggestion-only — the override only
//!   lets its cards surface for this bot);
//! - the Goal Runner config's `enabled` to `true`, leaving the
//!   budgets and quiet hours exactly as configured (a fresh config
//!   materializes the standing defaults: 24 continuation turns and
//!   500_000 ledger tokens per day — Super never widens them);
//! - the bot's `external_agent_ids` to every agent id currently in
//!   the owner's agent book.
//!
//! Applying Super OFF removes the same package consistently: Goal
//! Runner `enabled = false` (budgets and quiet hours kept),
//! `initiative_enabled = Some(false)`,
//! `proactive_enabled = Some(false)`, `external_agent_ids = []`.
//!
//! The bot record is the profile's source of truth: the bot patch
//! lands first, the Goal Runner config second.

use std::path::Path;

use serde::Serialize;
use serde_json::{json, Value};

use super::goal_runner::{self, RunnerConfigPatch};
use super::state::{boom_home_dir, AppState, Bot, Storage, StorageError};

/// The applied Super Agent package, as read back after a change —
/// the shape the `PUT /api/bots/{id}/super-agent` route returns.
#[derive(Debug, Clone, Serialize)]
pub struct SuperAgentView {
    /// The profile flag itself (`Bot::super_agent`).
    pub enabled: bool,
    /// The bot's Proactive Messages override after the package
    /// landed (`Bot::proactive_enabled`).
    pub proactive_enabled: bool,
    /// The Goal Runner's live `enabled` for this bot.
    pub goal_runner_enabled: bool,
    /// The bot's effective Initiative override (`false` when unset).
    pub initiative_enabled: bool,
    /// External agent ids this bot may dispatch to.
    pub external_agent_ids: Vec<String>,
}

/// Every agent id in the owner's agent book at `home`
/// (`$BOOM_HOME/external_agents.json` — the same store
/// `tools::agent_run::agent_book_store` resolves for the real home;
/// this fn takes `home` explicitly so tests can point it at a temp
/// home).
///
/// The list includes agents currently disabled in the book: the
/// grant is about roster membership, and `boom_agents::authorize`
/// still refuses a book-disabled agent at dispatch time, so
/// re-enabling an agent in the book restores a Super bot's access
/// without re-applying the profile.
pub fn registered_agent_ids_at(home: &Path) -> Vec<String> {
    let store = boom_agents::JsonFileStore::new(home.join("external_agents.json"));
    boom_agents::load_agents(&store)
        .into_iter()
        .map(|a| a.id)
        .collect()
}

/// Apply the Super Agent package to one bot against explicit
/// storage + home (the testable core of [`set_super_agent`]).
///
/// `agent_ids` is the grant list used when `enabled` is true (the
/// caller resolves it from the agent book at `home`); it is ignored
/// when turning Super off. Unknown bot → `StorageError::NotFound`.
pub fn apply_super_agent_at(
    storage: &dyn Storage,
    home: &Path,
    bot_id: &str,
    enabled: bool,
    agent_ids: &[String],
) -> Result<(Bot, SuperAgentView), StorageError> {
    if storage.get_bot(bot_id).is_none() {
        return Err(StorageError::NotFound(format!(
            "bot not found: '{bot_id}'"
        )));
    }
    // One patch for the whole record side of the package.
    let granted: Vec<String> = if enabled {
        agent_ids.to_vec()
    } else {
        Vec::new()
    };
    let patch_value = json!({
        "super_agent": enabled,
        "initiative_enabled": enabled,
        "proactive_enabled": enabled,
        "external_agent_ids": granted,
    });
    let Value::Object(patch) = patch_value else {
        unreachable!("json! object literal is an object")
    };
    let bot = storage.update_bot(bot_id, &patch)?;
    // The Goal Runner side: flip `enabled` only — budgets and
    // quiet hours already configured stay exactly as they are.
    goal_runner::update_config_at(
        home,
        bot_id,
        RunnerConfigPatch {
            enabled: Some(enabled),
            ..Default::default()
        },
    );
    let view = SuperAgentView {
        enabled: bot.super_agent.unwrap_or(enabled),
        proactive_enabled: bot.proactive_enabled.unwrap_or(enabled),
        goal_runner_enabled: goal_runner::load_store_at(home)
            .config_for(bot_id)
            .enabled,
        initiative_enabled: bot.initiative_enabled.unwrap_or(false),
        external_agent_ids: bot.external_agent_ids.clone(),
    };
    Ok((bot, view))
}

/// [`apply_super_agent_at`] against the live home: the grant list
/// is every agent id in the owner's book right now.
pub fn set_super_agent(
    state: &AppState,
    bot_id: &str,
    enabled: bool,
) -> Result<(Bot, SuperAgentView), StorageError> {
    let home = boom_home_dir();
    let agent_ids = registered_agent_ids_at(&home);
    apply_super_agent_at(state.storage.as_ref(), &home, bot_id, enabled, &agent_ids)
}

/// Boot migration against an explicit home: every bot whose
/// `super_agent` is still `None` (a legacy bot) is upgraded to
/// Super. Bots already carrying `Some(_)` are skipped entirely —
/// `Some(false)` is the owner's decision and is respected forever.
/// A failure on one bot is logged and the migration moves on: it
/// must never take the boot down with it.
pub fn migrate_super_agents_at(state: &AppState, home: &Path) {
    let agent_ids = registered_agent_ids_at(home);
    let mut upgraded = 0usize;
    for bot in state.storage.list_bots() {
        if bot.super_agent.is_some() {
            continue;
        }
        match apply_super_agent_at(state.storage.as_ref(), home, &bot.id, true, &agent_ids) {
            Ok(_) => {
                upgraded += 1;
                eprintln!(
                    "[boom-core] super-agent migration: bot '{}' ({}) upgraded to Super Agent \
                     (goal runner on with default budgets, initiative on, dispatch granted \
                     to {} registered external agent(s))",
                    bot.id,
                    bot.name,
                    agent_ids.len()
                );
            }
            Err(e) => {
                eprintln!(
                    "[boom-core] super-agent migration: bot '{}' ({}) failed: {e:?}",
                    bot.id, bot.name
                );
            }
        }
    }
    if upgraded > 0 {
        eprintln!(
            "[boom-core] super-agent migration: {upgraded} bot(s) upgraded to Super Agent"
        );
    }
}

/// Boot migration against the live home. Called only from the real
/// serve paths (see `server::serve_on_port` / `spawn_server`),
/// never from `AppState` construction, so tests building states
/// freely never trigger it.
pub fn migrate_super_agents_at_boot(state: &AppState) {
    migrate_super_agents_at(state, &boom_home_dir());
}

#[cfg(test)]
#[path = "super_agent_tests.rs"]
mod tests;
