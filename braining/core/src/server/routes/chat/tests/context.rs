use super::*;

#[tokio::test]
async fn resolve_bot_context_carries_computer_block_unless_browser_tools_denied() {
    let _home = TempHome::set().await;
    let state = test_state(Arc::new(PromptCaptureHarness {
        prompts: Arc::new(StdMutex::new(Vec::new())),
    }));
    // Default bot, no profile on disk yet: the block rides the
    // assembled prompt and truthfully says "not used yet".
    let bot = new_computer_test_bot(&state, "Surfer", None);
    let (prompt, _tools) = { let c = resolve_bot_context(&state, Some(&bot.id), None).unwrap(); (c.system_prompt, c.tools) };
    let prompt = prompt.expect("assembled prompt");
    assert!(prompt.contains("## Your virtual computer"), "got: {prompt}");
    assert!(
        prompt.contains("You have not used this computer yet"),
        "got: {prompt}"
    );
    // A saved profile on disk flips the block to prior use and
    // names the saved-session sites from storage-state.json.
    let dir = crate::tools::browser::bot_profile_dir(&bot.id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("storage-state.json"),
        r#"{"cookies":[{"domain":".example.com"}]}"#,
    )
    .unwrap();
    let (prompt, _tools) = { let c = resolve_bot_context(&state, Some(&bot.id), None).unwrap(); (c.system_prompt, c.tools) };
    let prompt = prompt.expect("assembled prompt");
    assert!(
        prompt.contains("You have used this computer before"),
        "got: {prompt}"
    );
    assert!(prompt.contains("Saved sessions: example.com."), "got: {prompt}");
    // A bot denied EVERY browser tool gets no computer block.
    let denied_all: Vec<String> = crate::tools::browser::BROWSER_TOOL_NAMES
        .iter()
        .map(|s| s.to_string())
        .collect();
    let bot2 = new_computer_test_bot(&state, "NoBrowser", Some(denied_all));
    let (prompt, _tools) = { let c = resolve_bot_context(&state, Some(&bot2.id), None).unwrap(); (c.system_prompt, c.tools) };
    let prompt = prompt.unwrap_or_default();
    assert!(
        !prompt.contains("## Your virtual computer"),
        "denied-all bot must not get the block, got: {prompt}"
    );
}

fn new_listed_test_bot(
    state: &AppState,
    name: &str,
    allowed: Option<Vec<String>>,
    denied: Option<Vec<String>>,
) -> crate::server::state::Bot {
    state
        .storage
        .create_bot(crate::server::state::NewBot {
            name: name.to_string(),
            description: String::new(),
            system_prompt: format!("You are {name}."),
            avatar_emoji: "🤖".to_string(),
            avatar_variant: None,
            avatar_color: None,
            allowed_tools: allowed,
            denied_tools: denied,
            channel_bindings: None,
            skill_names: Vec::new(),
            provider_id: None,
            model: None,
            template_key: None,
        })
        .unwrap()
}

/// Owner rule (2026-11-09): a bot carrying a legacy curated
/// `allowed_tools` list (e.g. an old template bot with a handful
/// of tools) resolves to the FULL toolset — the stored list is
/// inert, no data migration needed. The schema layer must then
/// include the delegation tools, which is what guarantees
/// `spawn_subagent` for every bot (and, by inheritance of the
/// parent's schemas, for its subagent children).
#[tokio::test]
async fn resolve_bot_context_legacy_allowlist_no_longer_gates() {
    let _home = TempHome::set().await;
    let state = test_state(Arc::new(PromptCaptureHarness {
        prompts: Arc::new(StdMutex::new(Vec::new())),
    }));
    let bot = new_listed_test_bot(
        &state,
        "LegacyTiny",
        Some(vec!["web_search".to_string()]),
        None,
    );
    let (_prompt, tools) = { let c = resolve_bot_context(&state, Some(&bot.id), None).unwrap(); (c.system_prompt, c.tools) };
    assert!(
        matches!(tools, BotTools::All),
        "legacy allowlist must not gate, got {tools:?}"
    );
    let reg = crate::tools::ToolRegistry::with_builtins();
    let schemas = crate::wiring::schemas_for_registry(&reg, &tools);
    let names: Vec<&str> = schemas.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names.len(),
        reg.tool_names().len(),
        "full registry must be presented (before deck deferral)"
    );
    for expected in ["spawn_subagent", "shell_run", "web_search", "ssh_exec"] {
        assert!(
            names.contains(&expected),
            "formerly-restricted bot must have '{expected}'"
        );
    }
}

/// The one restriction that survives the all-tools rule is the
/// owner's deliberate opt-out: `denied_tools` still subtracts,
/// even on a bot that also carries a legacy allowlist.
#[tokio::test]
async fn resolve_bot_context_denied_still_subtracts_with_legacy_list() {
    let _home = TempHome::set().await;
    let state = test_state(Arc::new(PromptCaptureHarness {
        prompts: Arc::new(StdMutex::new(Vec::new())),
    }));
    let bot = new_listed_test_bot(
        &state,
        "LegacyDenied",
        Some(vec!["web_search".to_string()]),
        Some(vec!["shell_run".to_string()]),
    );
    let (_prompt, tools) = { let c = resolve_bot_context(&state, Some(&bot.id), None).unwrap(); (c.system_prompt, c.tools) };
    match &tools {
        BotTools::DenyOnly(list) => {
            assert_eq!(list, &vec!["shell_run".to_string()]);
        }
        other => panic!("denied bot must resolve DenyOnly, got {other:?}"),
    }
    let reg = crate::tools::ToolRegistry::with_builtins();
    let schemas = crate::wiring::schemas_for_registry(&reg, &tools);
    let names: Vec<&str> = schemas.iter().map(|s| s.name.as_str()).collect();
    assert!(!names.contains(&"shell_run"), "denied tool must be absent");
    assert!(
        names.contains(&"spawn_subagent"),
        "everything not denied stays, including delegation"
    );
}

#[tokio::test]
async fn resolve_bot_context_no_bot_yields_base_prompt_and_shared_policy() {
    let _home = TempHome::set().await;
    let state = test_state(Arc::new(PromptCaptureHarness {
        prompts: Arc::new(StdMutex::new(Vec::new())),
    }));
    // Both spellings of "no bot" (absent and empty id) must yield
    // a real system prompt — regression pin for the defect where
    // this path returned None and the turn ran with no system
    // context at all.
    for bot_id in [None, Some("")] {
        let (prompt, tools) = { let c = resolve_bot_context(&state, bot_id, None).unwrap(); (c.system_prompt, c.tools) };
        assert!(matches!(tools, BotTools::All), "no-bot tools stay All");
        let prompt = prompt.expect("no-bot turn must have a system prompt");
        assert!(prompt.contains(NO_BOT_BASE_PROMPT), "got: {prompt}");
        assert!(prompt.contains("main chat"), "got: {prompt}");
        // The shared policy rides along: verification + citation,
        // no invented capability limits, completion honesty.
        assert!(prompt.contains(SHARED_TURN_POLICY), "got: {prompt}");
        assert!(prompt.contains("web_search"), "got: {prompt}");
        assert!(prompt.contains("cite the sources"), "got: {prompt}");
        assert!(prompt.contains("Completion honesty"), "got: {prompt}");
    }
}

#[test]
fn shared_turn_policy_carries_delegation_guidance() {
    // Subagent design W1: every turn's standing policy must nudge
    // delegation — a concrete brief, `deliverable` for anything
    // consequential, and judging the child by its returned
    // contract (evidence) instead of re-doing its work.
    assert!(SHARED_TURN_POLICY.contains("spawn_subagent"), "{SHARED_TURN_POLICY}");
    assert!(SHARED_TURN_POLICY.contains("concrete brief"), "{SHARED_TURN_POLICY}");
    assert!(SHARED_TURN_POLICY.contains("deliverable"), "{SHARED_TURN_POLICY}");
    assert!(SHARED_TURN_POLICY.contains("returned contract"), "{SHARED_TURN_POLICY}");
    assert!(SHARED_TURN_POLICY.contains("read its evidence instead"), "{SHARED_TURN_POLICY}");
}

#[test]
fn shared_turn_policy_carries_process_diagram_convention() {
    // Q2: a plan of 3+ steps (or an explanation of how a finished
    // multi-step run flowed) MAY carry one compact mermaid
    // flowchart; short plans and ordinary conversation never do,
    // and a diagram illustrates process — it is not evidence and
    // never replaces citations (F2 discipline untouched).
    assert!(SHARED_TURN_POLICY.contains("Process diagrams"), "{SHARED_TURN_POLICY}");
    assert!(SHARED_TURN_POLICY.contains("```mermaid"), "{SHARED_TURN_POLICY}");
    assert!(SHARED_TURN_POLICY.contains("3 or more steps"), "{SHARED_TURN_POLICY}");
    assert!(SHARED_TURN_POLICY.contains("finished multi-step run"), "{SHARED_TURN_POLICY}");
    assert!(SHARED_TURN_POLICY.contains("it is not evidence"), "{SHARED_TURN_POLICY}");
    assert!(SHARED_TURN_POLICY.contains("Never diagram a short plan"), "{SHARED_TURN_POLICY}");
    // The convention lives in the shared policy (plus the plan
    // tool's own description) — not in the no-bot base prompt or
    // any other surface.
    assert!(!NO_BOT_BASE_PROMPT.contains("Process diagrams"));
}

#[test]
fn shared_turn_policy_carries_part_b_honesty_and_deliverable_rules() {
    // Capability exam Part B fallout (B1 + B4): a parent presented
    // a partial subagent contract as a confirmed finding; a
    // research turn burned its budget on search retries, never
    // wrote its named report file, and cited a page for a claim
    // the page does not contain. The standing policy now carries
    // the four counter-rules verbatim.
    assert!(SHARED_TURN_POLICY.contains("Subagent honesty"), "{SHARED_TURN_POLICY}");
    assert!(SHARED_TURN_POLICY.contains("CHƯA ĐƯỢC XÁC NHẬN"), "{SHARED_TURN_POLICY}");
    assert!(SHARED_TURN_POLICY.contains("did NOT confirm its result"), "{SHARED_TURN_POLICY}");
    assert!(SHARED_TURN_POLICY.contains("Deliverable files first"), "{SHARED_TURN_POLICY}");
    assert!(SHARED_TURN_POLICY.contains("first draft to that file"), "{SHARED_TURN_POLICY}");
    assert!(SHARED_TURN_POLICY.contains("Search discipline"), "{SHARED_TURN_POLICY}");
    assert!(SHARED_TURN_POLICY.contains("two searches in a row"), "{SHARED_TURN_POLICY}");
    assert!(SHARED_TURN_POLICY.contains("Citation honesty"), "{SHARED_TURN_POLICY}");
    assert!(SHARED_TURN_POLICY.contains("labelled unverified"), "{SHARED_TURN_POLICY}");
}

#[test]
fn shared_turn_policy_carries_background_polling_discipline() {
    // Part B re-run, finding N2: parents burned most of their
    // step budget polling background children in a tight loop
    // and closed at max_turns without relaying finished results.
    // The standing policy now names the discipline explicitly.
    assert!(
        SHARED_TURN_POLICY.contains("Background delegation discipline"),
        "{SHARED_TURN_POLICY}"
    );
    assert!(
        SHARED_TURN_POLICY.contains("do not burn your turn polling"),
        "{SHARED_TURN_POLICY}"
    );
    assert!(
        SHARED_TURN_POLICY.contains("never back-to-back"),
        "{SHARED_TURN_POLICY}"
    );
}

#[tokio::test]
async fn resolve_bot_context_carries_user_location_block() {
    let _home = TempHome::set().await;
    let state = test_state(Arc::new(PromptCaptureHarness {
        prompts: Arc::new(StdMutex::new(Vec::new())),
    }));
    let bot = new_computer_test_bot(&state, "Locator", None);
    // Unset: the block instructs ask-once + save + proceed.
    let (prompt, _tools) = { let c = resolve_bot_context(&state, Some(&bot.id), None).unwrap(); (c.system_prompt, c.tools) };
    let prompt = prompt.expect("assembled prompt");
    assert!(prompt.contains("NOT set yet"), "got: {prompt}");
    assert!(prompt.contains("set_user_location"), "got: {prompt}");
    // Set: the stored address rides every turn, for this bot AND
    // for a bot-less main-chat turn (user-level, not per-bot).
    state
        .storage
        .set_user_location(Some("123 Nguyễn Huệ, Quận 1, TP.HCM"))
        .unwrap();
    let (prompt, _tools) = { let c = resolve_bot_context(&state, Some(&bot.id), None).unwrap(); (c.system_prompt, c.tools) };
    let prompt = prompt.expect("assembled prompt");
    assert!(prompt.contains("123 Nguyễn Huệ, Quận 1, TP.HCM"), "got: {prompt}");
    assert!(
        prompt.contains("do NOT ask for their location again"),
        "got: {prompt}"
    );
    let (prompt, _tools) = { let c = resolve_bot_context(&state, None, None).unwrap(); (c.system_prompt, c.tools) };
    let prompt = prompt.expect("no-bot prompt");
    assert!(prompt.contains("123 Nguyễn Huệ, Quận 1, TP.HCM"), "got: {prompt}");
    // Clearing returns to the ask-once instruction.
    state.storage.set_user_location(None).unwrap();
    assert!(state.storage.user_location().is_none());
    let (prompt, _tools) = { let c = resolve_bot_context(&state, Some(&bot.id), None).unwrap(); (c.system_prompt, c.tools) };
    assert!(prompt.unwrap().contains("NOT set yet"));
    // Auto-detected record (no stated location): the block carries
    // it WITH source + accuracy labels, for bot and bot-less turns.
    state
        .storage
        .set_user_location_auto(Some(&crate::storage::UserLocationAuto {
            label: Some("Ho Chi Minh City, Vietnam".to_string()),
            lat: Some(10.762622),
            lon: Some(106.660172),
            source: "auto-ip".to_string(),
            accuracy_m: None,
            accuracy_label: crate::tools::geolocate::IP_ACCURACY_LABEL.to_string(),
            detected_at: crate::server::state::now_epoch(),
        }))
        .unwrap();
    let (prompt, _tools) = { let c = resolve_bot_context(&state, Some(&bot.id), None).unwrap(); (c.system_prompt, c.tools) };
    let prompt = prompt.expect("assembled prompt");
    assert!(prompt.contains("auto-detected"), "got: {prompt}");
    assert!(prompt.contains("Ho Chi Minh City, Vietnam"), "got: {prompt}");
    assert!(prompt.contains("auto-ip"), "got: {prompt}");
    assert!(
        prompt.contains("coarse (city-level, from IP — not a street address)"),
        "got: {prompt}"
    );
    let (prompt, _tools) = { let c = resolve_bot_context(&state, None, None).unwrap(); (c.system_prompt, c.tools) };
    let prompt = prompt.expect("no-bot prompt");
    assert!(prompt.contains("auto-detected"), "got: {prompt}");
    assert!(prompt.contains("Ho Chi Minh City, Vietnam"), "got: {prompt}");
    // A stated location overrides the auto block completely.
    state
        .storage
        .set_user_location(Some("45 Lê Lợi, Quận 1"))
        .unwrap();
    let (prompt, _tools) = { let c = resolve_bot_context(&state, Some(&bot.id), None).unwrap(); (c.system_prompt, c.tools) };
    let prompt = prompt.expect("assembled prompt");
    assert!(prompt.contains("45 Lê Lợi, Quận 1"), "got: {prompt}");
    assert!(!prompt.contains("auto-detected"), "got: {prompt}");
    assert!(!prompt.contains("Ho Chi Minh City, Vietnam"), "got: {prompt}");
    state.storage.set_user_location(None).unwrap();
    state.storage.set_user_location_auto(None).unwrap();
}

#[tokio::test]
async fn resolve_bot_context_hides_auto_location_when_auto_disabled() {
    // Regression pin (rig scenario (c) @18571fe): with automatic
    // detection OFF and a stored auto record present, the direct
    // `get_current_location` tool correctly returned
    // found:false / auto_enabled:false, yet every turn's system
    // prompt still carried the stored auto value as a usable
    // anchor, because `resolve_bot_context` never consulted
    // `user_location_auto_enabled()`. The toggle must gate the
    // PROMPT path exactly like it gates the tool: the stored
    // record stays on disk (re-enabling must revive it) but must
    // not be USED while off. Manual location is unaffected.
    let _home = TempHome::set().await;
    let state = test_state(Arc::new(PromptCaptureHarness {
        prompts: Arc::new(StdMutex::new(Vec::new())),
    }));
    let bot = new_computer_test_bot(&state, "ToggleGate", None);
    state
        .storage
        .set_user_location_auto(Some(&crate::storage::UserLocationAuto {
            label: Some(
                "Phường Bến Nghé, Quận 1, Thành phố Hồ Chí Minh".to_string(),
            ),
            lat: Some(10.7731),
            lon: Some(106.704),
            source: "auto-os".to_string(),
            accuracy_m: Some(50.0),
            accuracy_label: "operating-system location".to_string(),
            detected_at: crate::server::state::now_epoch(),
        }))
        .unwrap();
    state
        .storage
        .set_user_location_auto_enabled(false)
        .unwrap();
    assert!(!state.storage.user_location_auto_enabled());
    // OFF + stored auto + no manual: BOTH a bot turn and a
    // bot-less turn must fall back to the not-set branch — no
    // auto label, no source, no coordinates anywhere.
    for bot_arg in [Some(bot.id.as_str()), None] {
        let (prompt, _tools) = { let c = resolve_bot_context(&state, bot_arg, None).unwrap(); (c.system_prompt, c.tools) };
        let prompt = prompt.expect("assembled prompt");
        assert!(prompt.contains("NOT set yet"), "got: {prompt}");
        assert!(
            prompt.contains("FIRST call get_current_location"),
            "got: {prompt}"
        );
        assert!(prompt.contains("ask ONCE"), "got: {prompt}");
        assert!(!prompt.contains("Bến Nghé"), "got: {prompt}");
        // The auto BLOCK (its header + "auto-detected one:"
        // phrasing) must be gone — the bare words "auto-detected"
        // legitimately appear inside the not-set text itself
        // ("none has been auto-detected yet"), so pin the block's
        // distinctive strings, not the word.
        assert!(
            !prompt.contains("location — auto-detected"),
            "got: {prompt}"
        );
        assert!(
            !prompt.contains("auto-detected one:"),
            "got: {prompt}"
        );
        assert!(!prompt.contains("auto-os"), "got: {prompt}");
        assert!(!prompt.contains("10.7731"), "got: {prompt}");
    }
    // The record itself must survive the OFF turns untouched —
    // gating USE, never deleting the stored detection.
    assert!(
        state.storage.user_location_auto().is_some(),
        "stored auto record must not be deleted by the gate"
    );
    // Manual location is NOT gated by the auto toggle: set +
    // enabled=false still injects the manual block (bot branch).
    state
        .storage
        .set_user_location(Some("123 Nguyễn Huệ, Quận 1, TP.HCM"))
        .unwrap();
    let (prompt, _tools) = { let c = resolve_bot_context(&state, Some(&bot.id), None).unwrap(); (c.system_prompt, c.tools) };
    let prompt = prompt.expect("assembled prompt");
    assert!(prompt.contains("123 Nguyễn Huệ, Quận 1, TP.HCM"), "got: {prompt}");
    assert!(
        prompt.contains("do NOT ask for their location again"),
        "got: {prompt}"
    );
    assert!(!prompt.contains("Bến Nghé"), "got: {prompt}");
    state.storage.set_user_location(None).unwrap();
    // Re-enabling revives the stored record in the prompt,
    // exactly as before the fix (bot and bot-less branches).
    state
        .storage
        .set_user_location_auto_enabled(true)
        .unwrap();
    for bot_arg in [Some(bot.id.as_str()), None] {
        let (prompt, _tools) = { let c = resolve_bot_context(&state, bot_arg, None).unwrap(); (c.system_prompt, c.tools) };
        let prompt = prompt.expect("assembled prompt");
        assert!(prompt.contains("auto-detected"), "got: {prompt}");
        assert!(prompt.contains("Bến Nghé"), "got: {prompt}");
        assert!(prompt.contains("auto-os"), "got: {prompt}");
    }
    state.storage.set_user_location_auto(None).unwrap();
}

#[tokio::test]
async fn resolve_bot_context_flags_stale_auto_location() {
    // Freshness pin (companion to the OFF-gate regression above):
    // the stored auto record reaches every turn's prompt through
    // this one assembly point, and an OLD record (> 24 h — the
    // cascade's AUTO_LOCATION_FRESH_SECS) must arrive flagged
    // STALE with a refresh-first instruction, mirroring how the
    // `get_current_location` tool serves it only with
    // `stale:true`. A stale record presented as fresh would let
    // the bot anchor "nearest" searches on where the user was
    // days ago. A fresh record must carry no stale marker.
    let _home = TempHome::set().await;
    let state = test_state(Arc::new(PromptCaptureHarness {
        prompts: Arc::new(StdMutex::new(Vec::new())),
    }));
    let bot = new_computer_test_bot(&state, "StaleGate", None);
    let seed = |detected_at: i64| crate::storage::UserLocationAuto {
        label: Some("Phường Bến Nghé, Quận 1, Thành phố Hồ Chí Minh".to_string()),
        lat: Some(10.7731),
        lon: Some(106.704),
        source: "auto-os".to_string(),
        accuracy_m: Some(50.0),
        accuracy_label: "operating-system location".to_string(),
        detected_at,
    };
    // 25 h old: stale in BOTH the bot and the bot-less branch.
    state
        .storage
        .set_user_location_auto(Some(&seed(
            crate::server::state::now_epoch() - 25 * 3600,
        )))
        .unwrap();
    for bot_arg in [Some(bot.id.as_str()), None] {
        let (prompt, _tools) = { let c = resolve_bot_context(&state, bot_arg, None).unwrap(); (c.system_prompt, c.tools) };
        let prompt = prompt.expect("assembled prompt");
        assert!(prompt.contains("auto-detected"), "got: {prompt}");
        assert!(prompt.contains("Bến Nghé"), "got: {prompt}");
        assert!(prompt.contains("STALE"), "got: {prompt}");
        assert!(
            prompt.contains("over 24 hours old"),
            "got: {prompt}"
        );
        assert!(
            prompt.contains("FIRST call get_current_location"),
            "got: {prompt}"
        );
    }
    // Fresh (just now): same record, NO stale marker anywhere.
    state
        .storage
        .set_user_location_auto(Some(&seed(crate::server::state::now_epoch())))
        .unwrap();
    for bot_arg in [Some(bot.id.as_str()), None] {
        let (prompt, _tools) = { let c = resolve_bot_context(&state, bot_arg, None).unwrap(); (c.system_prompt, c.tools) };
        let prompt = prompt.expect("assembled prompt");
        assert!(prompt.contains("auto-detected"), "got: {prompt}");
        assert!(prompt.contains("Bến Nghé"), "got: {prompt}");
        assert!(!prompt.contains("STALE"), "got: {prompt}");
    }
    state.storage.set_user_location_auto(None).unwrap();
}

#[tokio::test]
async fn resolve_bot_context_bot_prompt_keeps_structure_and_gains_shared_policy() {
    let _home = TempHome::set().await;
    let state = test_state(Arc::new(PromptCaptureHarness {
        prompts: Arc::new(StdMutex::new(Vec::new())),
    }));
    let bot = new_computer_test_bot(&state, "Policy", None);
    let (prompt, _tools) = { let c = resolve_bot_context(&state, Some(&bot.id), None).unwrap(); (c.system_prompt, c.tools) };
    let prompt = prompt.expect("assembled prompt");
    // Bot structure: the bot's own prompt still leads and its
    // blocks still ride along — the base no-bot prompt must NOT
    // leak in. Seating is cache order (see compose_system_prompt):
    // the shared policy sits in the stable region ahead of the
    // volatile tail, and the fresh clock line closes the prompt.
    assert!(prompt.starts_with("You are Policy."), "got: {prompt}");
    assert!(prompt.contains("## Your virtual computer"), "got: {prompt}");
    assert!(!prompt.contains(NO_BOT_BASE_PROMPT), "got: {prompt}");
    let policy_at = prompt.find("TURN POLICY (always)").expect("policy present");
    let clock_at = prompt
        .find("CURRENT LOCAL DATE AND TIME")
        .expect("clock present");
    assert!(policy_at < clock_at, "policy must precede the volatile tail: {prompt}");
    let last_block = prompt.rsplit("\n\n").next().unwrap();
    assert!(
        last_block.starts_with("CURRENT LOCAL DATE AND TIME"),
        "clock line must be the last block, got: {last_block}"
    );
}

fn sample_sections() -> SystemPromptSections {
    SystemPromptSections {
        bot_prompt: Some("You are CacheBot.".to_string()),
        skill_catalog: Some("CATALOG-BLOCK".to_string()),
        skill_guides: Some("GUIDES-BLOCK".to_string()),
        brief: Some("BRIEF-BLOCK".to_string()),
        knowledge: Some("KB-BLOCK".to_string()),
        memory: "MEMORY-V1".to_string(),
        location: "LOCATION-BLOCK".to_string(),
        goal: Some("GOAL-V1".to_string()),
        computer: Some("COMPUTER-BLOCK".to_string()),
        skill_catalog_volatile: None,
        lessons: Some("LESSONS-BLOCK".to_string()),
        now_line: "CURRENT LOCAL DATE AND TIME (stated fresh for this turn): Monday, 10:00"
            .to_string(),
    }
}

#[test]
fn compose_system_prompt_seats_the_volatile_catalog_in_the_tail() {
    // The >12-skills catalog is ranked per turn: it must ride in
    // the volatile tail (behind memory), so a re-rank between two
    // turns cannot invalidate the stable region in front of it —
    // while its content still rides verbatim.
    let mut s = sample_sections();
    s.skill_catalog = None;
    s.skill_catalog_volatile = Some("CATALOG-SHORTLIST-V1".to_string());
    let (turn1, stable_len) = compose_system_prompt(&s);
    // A second turn whose shortlist re-ranked AND whose memory
    // changed: the shared prefix must still cover the whole
    // stable region, exactly as if the catalog were absent.
    s.skill_catalog_volatile = Some("CATALOG-SHORTLIST-V2 (re-ranked)".to_string());
    s.memory = "X-MEMORY (a fact was saved)".to_string();
    let (turn2, _) = compose_system_prompt(&s);
    let common = turn1
        .bytes()
        .zip(turn2.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    assert_eq!(
        common,
        stable_len + 2,
        "first divergence must be the first volatile section (stable head + its separator)"
    );
    assert!(turn1.contains("CATALOG-SHORTLIST-V1"));
    // Seated in the tail: after memory, before the clock line.
    let cat = turn1.find("CATALOG-SHORTLIST-V1").unwrap();
    assert!(turn1.find("MEMORY-V1").unwrap() < cat);
    assert!(cat < turn1.rfind("CURRENT LOCAL DATE AND TIME").unwrap());
}

#[test]
fn compose_system_prompt_two_turns_share_the_whole_stable_prefix() {
    // Turn 1 and turn 2 of one session: stable sections identical;
    // memory gained a fact, the goal advanced, the minute rolled.
    let (turn1, _) = compose_system_prompt(&sample_sections());
    let mut s2 = sample_sections();
    s2.memory = "UPDATED MEMORY (a fact was saved)".to_string();
    s2.goal = Some("GOAL-V2 (a step completed)".to_string());
    s2.now_line =
        "CURRENT LOCAL DATE AND TIME (stated fresh for this turn): Monday, 10:01".to_string();
    let (turn2, _) = compose_system_prompt(&s2);

    // The shared prefix must cover the ENTIRE stable region —
    // the first differing byte is exactly where the volatile
    // region (memory) begins.
    let stable_prefix = format!(
        "You are CacheBot.\n\n{}\n\nCATALOG-BLOCK\n\nGUIDES-BLOCK\n\nBRIEF-BLOCK\n\nKB-BLOCK\n\n",
        SHARED_TURN_POLICY
    );
    assert!(turn1.starts_with(&stable_prefix), "turn1: {turn1}");
    assert!(turn2.starts_with(&stable_prefix), "turn2: {turn2}");
    let common = turn1
        .bytes()
        .zip(turn2.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    assert_eq!(
        common,
        stable_prefix.len(),
        "first divergence must be the first volatile section"
    );
    // And the volatile order is memory → location → goal →
    // computer → clock.
    let t1 = &turn1[stable_prefix.len()..];
    assert!(t1.starts_with("MEMORY-V1"), "volatile tail: {t1}");
    let loc = t1.find("LOCATION-BLOCK").unwrap();
    let goal = t1.find("GOAL-V1").unwrap();
    let comp = t1.find("COMPUTER-BLOCK").unwrap();
    let clock = t1.find("CURRENT LOCAL DATE AND TIME").unwrap();
    assert!(loc < goal && goal < comp && comp < clock, "volatile order: {t1}");
}

#[test]
fn compose_system_prompt_reports_the_stable_region_boundary() {
    // The ToolDeck index seat: the reported offset must split
    // the prompt exactly between the last stable section and
    // the first volatile one, so an index inserted there joins
    // the cacheable prefix instead of trailing the volatile
    // tail (group-diet measurement, 2026-11-15).
    let (prompt, stable_len) = compose_system_prompt(&sample_sections());
    let (head, tail) = prompt.split_at(stable_len);
    assert!(head.ends_with("KB-BLOCK"), "stable head: {head}");
    assert!(tail.starts_with("\n\nMEMORY-V1"), "volatile tail: {tail}");
    let mut seated = prompt.clone();
    seated.insert_str(stable_len, "\n\nINDEX-MARKER");
    let marker = seated.find("INDEX-MARKER").unwrap();
    assert!(marker < seated.find("MEMORY-V1").unwrap());
    // The clock line itself is the LAST occurrence of its label
    // (the shared policy mentions the label earlier, in the
    // stable region) and must stay behind the seat.
    assert!(marker < seated.rfind("CURRENT LOCAL DATE AND TIME").unwrap());
    // Content is otherwise untouched: removing the marker
    // restores the composed prompt byte-for-byte.
    seated.replace_range(marker - 2..marker + "INDEX-MARKER".len(), "");
    assert_eq!(seated, prompt);
}

#[test]
fn compose_system_prompt_keeps_every_section_verbatim() {
    // Content parity: with no volatility between two composes
    // the output is byte-identical, and every section rides
    // verbatim — reordering never rewrites a section's text.
    let (a, _) = compose_system_prompt(&sample_sections());
    let (b, _) = compose_system_prompt(&sample_sections());
    assert_eq!(a, b);
    for section in [
        "You are CacheBot.",
        SHARED_TURN_POLICY,
        "CATALOG-BLOCK",
        "GUIDES-BLOCK",
        "BRIEF-BLOCK",
        "KB-BLOCK",
        "MEMORY-V1",
        "LOCATION-BLOCK",
        "GOAL-V1",
        "COMPUTER-BLOCK",
        "CURRENT LOCAL DATE AND TIME",
    ] {
        assert!(a.contains(section), "missing section {section}: {a}");
    }
    // Absent optional sections leave no empty seats behind.
    let mut bare = sample_sections();
    bare.skill_catalog = None;
    bare.skill_guides = None;
    bare.brief = None;
    bare.knowledge = None;
    bare.goal = None;
    bare.computer = None;
    let (bare, _) = compose_system_prompt(&bare);
    assert!(!bare.contains("\n\n\n\n"), "no double gaps: {bare}");
    assert!(bare.starts_with("You are CacheBot."));
}

#[test]
fn now_line_at_renders_weekday_date_time_and_offset() {
    use chrono::TimeZone;
    // 2026-11-07 is a Saturday (the day of the owner's report).
    // A local wall-clock construction keeps the calendar date —
    // and therefore the weekday — identical on any host timezone.
    let dt = chrono::Local
        .with_ymd_and_hms(2026, 11, 7, 0, 27, 0)
        .single()
        .expect("unambiguous local instant");
    let line = now_line_at(dt);
    assert!(
        line.starts_with("CURRENT LOCAL DATE AND TIME"),
        "got: {line}"
    );
    assert!(line.contains("Saturday"), "got: {line}");
    assert!(line.contains("07 November 2026"), "got: {line}");
    assert!(line.contains("00:27"), "got: {line}");
    assert!(line.contains("(UTC"), "got: {line}");
}

#[tokio::test]
async fn resolve_bot_context_states_current_local_time_for_bot_and_botless() {
    let _home = TempHome::set().await;
    let state = test_state(Arc::new(PromptCaptureHarness {
        prompts: Arc::new(StdMutex::new(Vec::new())),
    }));
    let bot = new_computer_test_bot(&state, "Clockwatch", None);
    // The assembled line must be the line for the instant the
    // assembly ran at (before/after bracket survives a midnight
    // or minute-boundary crossing mid-assertion).
    for bot_arg in [Some(bot.id.as_str()), None] {
        let before = chrono::Local::now();
        let (prompt, _tools) = { let c = resolve_bot_context(&state, bot_arg, None).unwrap(); (c.system_prompt, c.tools) };
        let after = chrono::Local::now();
        let prompt = prompt.expect("assembled prompt");
        assert!(
            prompt.contains(&now_line_at(before))
                || prompt.contains(&now_line_at(after)),
            "turn context must state the current local date/time, got: {prompt}"
        );
        // Cache order (2026-11-14): the constant policy sits in the
        // stable region near the top; the per-minute time line
        // closes the prompt.
        let policy_at = prompt.find(SHARED_TURN_POLICY).expect("policy present");
        let time_at = prompt.rfind("CURRENT LOCAL DATE AND TIME").expect("time line present");
        assert!(policy_at < time_at, "policy must precede the time line, got: {prompt}");
        assert!(
            prompt.trim_end().ends_with(&now_line_at(before))
                || prompt.trim_end().ends_with(&now_line_at(after)),
            "the time line must close the prompt, got: {prompt}"
        );
    }
}

#[test]
fn shared_turn_policy_steers_clock_questions_to_context_and_sizes_replies() {
    // The two steering bullets are load-bearing behaviour, not
    // prose decoration: pin their operative sentences so they
    // cannot silently vanish in a future policy edit. (Owner's
    // defect, 2026-11-07: a trivial clock question went through
    // a broker-parked shell command and came back wrapped in
    // process narration.)
    assert!(
        SHARED_TURN_POLICY.contains("Answer from context first"),
        "policy: {SHARED_TURN_POLICY}"
    );
    assert!(
        SHARED_TURN_POLICY.contains("Never use the shell or web search to learn the current date or time"),
        "policy: {SHARED_TURN_POLICY}"
    );
    assert!(
        SHARED_TURN_POLICY.contains("`date_now` is the only tool for it"),
        "policy: {SHARED_TURN_POLICY}"
    );
    assert!(
        SHARED_TURN_POLICY.contains("Match the size of the reply to the size of the question"),
        "policy: {SHARED_TURN_POLICY}"
    );
    assert!(
        SHARED_TURN_POLICY.contains("Do not narrate your process"),
        "policy: {SHARED_TURN_POLICY}"
    );
    // Payments-only approvals: the
    // model must expect ONLY payments to wait, and must not try
    // to route around a payment's approval.
    assert!(
        SHARED_TURN_POLICY.contains("the ONLY calls that pause for the user's approval are payments"),
        "policy: {SHARED_TURN_POLICY}"
    );
    assert!(
        SHARED_TURN_POLICY.contains("never split, rename or route around a payment call"),
        "policy: {SHARED_TURN_POLICY}"
    );
}
