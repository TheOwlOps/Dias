//! Tests for the Super Agent profile: the boot migration of
//! legacy bots, its idempotence (an owner's OFF is forever), the
//! OFF path preserving configured Goal Runner budgets, and the
//! born-Super defaults of a freshly created bot.

use super::*;
use crate::server::defaults::MemoryStorage;
use crate::server::goal_runner::{self, RunnerConfigPatch};
use crate::server::state::NewBot;
use std::sync::Arc;

fn temp_home(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dias-super-agent-test-{}-{}",
        std::process::id(),
        tag
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// AppState on a fresh in-memory storage (the production
/// `with_defaults` wiring, with the storage swapped for
/// MemoryStorage so tests never touch the real home DB).
fn test_state() -> AppState {
    let mut state = AppState::with_defaults();
    state.storage = Arc::new(MemoryStorage::new());
    state
}

fn new_bot(state: &AppState, name: &str) -> Bot {
    state
        .storage
        .create_bot(NewBot {
            name: name.to_string(),
            description: String::new(),
            system_prompt: format!("You are {name}."),
            avatar_emoji: "🤖".to_string(),
            avatar_variant: None,
            avatar_color: None,
            allowed_tools: None,
            denied_tools: None,
            channel_bindings: None,
            skill_names: Vec::new(),
            provider_id: None,
            model: None,
            template_key: None,
        })
        .unwrap()
}

/// Put a bot back into the legacy (pre-Super) state: no profile
/// flag, no Initiative override, no agent grants.
fn make_legacy(state: &AppState, bot_id: &str) {
    let patch_value = json!({
        "super_agent": null,
        "initiative_enabled": null,
        "external_agent_ids": [],
    });
    let Value::Object(patch) = patch_value else {
        unreachable!()
    };
    let bot = state.storage.update_bot(bot_id, &patch).unwrap();
    assert_eq!(bot.super_agent, None);
    assert_eq!(bot.initiative_enabled, None);
}

/// Register one agent in the book at `home`; returns its id.
fn seed_agent_book(home: &Path) -> String {
    let store = dias_agents::JsonFileStore::new(home.join("external_agents.json"));
    let agent = dias_agents::create_agent(
        &store,
        &dias_agents::AgentDraft {
            label: Some("Claude Code".to_string()),
            command: Some("claude".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    agent.id
}

#[test]
fn migration_upgrades_legacy_bot_with_defaults_and_book_grants() {
    let home = temp_home("migrate");
    let agent_id = seed_agent_book(&home);
    let state = test_state();
    let bot = new_bot(&state, "Legacy");
    make_legacy(&state, &bot.id);

    migrate_super_agents_at(&state, &home);

    let bot = state.storage.get_bot(&bot.id).unwrap();
    assert_eq!(bot.super_agent, Some(true));
    assert_eq!(bot.initiative_enabled, Some(true));
    assert_eq!(bot.external_agent_ids, vec![agent_id]);
    // Goal Runner on, with the standing default budgets — the
    // migration never widens them.
    let config = goal_runner::load_store_at(&home).config_for(&bot.id);
    assert!(config.enabled);
    assert_eq!(config.daily_turn_budget, 24);
    assert_eq!(config.daily_token_budget, 500_000);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn migration_is_idempotent_and_respects_owner_off() {
    let home = temp_home("idempotent");
    seed_agent_book(&home);
    let state = test_state();
    let legacy = new_bot(&state, "Legacy");
    make_legacy(&state, &legacy.id);
    let opted_out = new_bot(&state, "OptedOut");
    // The owner turned Super OFF for this one: flag Some(false),
    // Goal Runner disabled.
    apply_super_agent_at(
        state.storage.as_ref(),
        &home,
        &opted_out.id,
        false,
        &[],
    )
    .unwrap();

    migrate_super_agents_at(&state, &home);
    let after_first = state.storage.get_bot(&legacy.id).unwrap();
    assert_eq!(after_first.super_agent, Some(true));

    // Second run changes nothing at all.
    migrate_super_agents_at(&state, &home);
    let after_second = state.storage.get_bot(&legacy.id).unwrap();
    assert_eq!(after_second.super_agent, Some(true));
    assert_eq!(after_second.initiative_enabled, Some(true));
    assert_eq!(
        after_second.external_agent_ids,
        after_first.external_agent_ids
    );
    assert!(goal_runner::load_store_at(&home)
        .config_for(&legacy.id)
        .enabled);

    // The opted-out bot is untouched: still OFF everywhere.
    let off = state.storage.get_bot(&opted_out.id).unwrap();
    assert_eq!(off.super_agent, Some(false));
    assert_eq!(off.initiative_enabled, Some(false));
    assert!(off.external_agent_ids.is_empty());
    assert!(!goal_runner::load_store_at(&home)
        .config_for(&opted_out.id)
        .enabled);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn turning_super_off_keeps_configured_goal_runner_budgets() {
    let home = temp_home("off");
    let agent_id = seed_agent_book(&home);
    let state = test_state();
    let bot = new_bot(&state, "Worker");

    // ON first (with the book's grant), then a custom budget the
    // owner set in the Goal panel.
    let (_, view) = apply_super_agent_at(
        state.storage.as_ref(),
        &home,
        &bot.id,
        true,
        &[agent_id.clone()],
    )
    .unwrap();
    assert!(view.enabled);
    assert!(view.goal_runner_enabled);
    assert_eq!(view.external_agent_ids, vec![agent_id.clone()]);
    goal_runner::update_config_at(
        &home,
        &bot.id,
        RunnerConfigPatch {
            daily_turn_budget: Some(7),
            ..Default::default()
        },
    );

    // OFF: the package is removed, the custom budget survives.
    let (bot, view) = apply_super_agent_at(
        state.storage.as_ref(),
        &home,
        &bot.id,
        false,
        &[agent_id],
    )
    .unwrap();
    assert_eq!(bot.super_agent, Some(false));
    assert_eq!(bot.initiative_enabled, Some(false));
    assert!(bot.external_agent_ids.is_empty());
    assert!(!view.enabled);
    assert!(!view.goal_runner_enabled);
    assert!(!view.initiative_enabled);
    assert!(view.external_agent_ids.is_empty());
    let config = goal_runner::load_store_at(&home).config_for(&bot.id);
    assert!(!config.enabled);
    assert_eq!(config.daily_turn_budget, 7, "custom budget must survive OFF");
    assert_eq!(config.daily_token_budget, 500_000);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn new_bot_is_born_super() {
    let state = test_state();
    let bot = new_bot(&state, "Fresh");
    assert_eq!(bot.super_agent, Some(true));
    assert_eq!(bot.initiative_enabled, Some(true));
}

#[test]
fn apply_to_unknown_bot_is_not_found() {
    let home = temp_home("notfound");
    let state = test_state();
    let err = apply_super_agent_at(state.storage.as_ref(), &home, "bot_nope", true, &[])
        .unwrap_err();
    assert!(
        matches!(err, StorageError::NotFound(_)),
        "expected NotFound, got {err:?}"
    );
    let _ = std::fs::remove_dir_all(&home);
}
