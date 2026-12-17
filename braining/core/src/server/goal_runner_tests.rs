use super::*;
use crate::tools::goals::{set_goal_at, GoalStep};

fn temp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dias-goal-runner-test-{}-{}",
        std::process::id(),
        tag
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn enabled_config() -> RunnerConfig {
    RunnerConfig {
        enabled: true,
        ..RunnerConfig::default()
    }
}

fn ready_facts() -> RunnerFacts {
    RunnerFacts {
        goal_active: true,
        goal_open_steps: 2,
        ..RunnerFacts::default()
    }
}

#[test]
fn toggle_off_never_starts() {
    // The core invariant: default config = engine off, even with
    // an open goal and every other gate green.
    let config = RunnerConfig::default();
    assert!(!config.enabled);
    assert_eq!(
        evaluate(&config, &ready_facts()),
        RunnerDecision::Skip("disabled")
    );
}

#[test]
fn evaluate_walks_the_hard_stops_in_order() {
    let config = enabled_config();
    // Happy path starts.
    assert_eq!(evaluate(&config, &ready_facts()), RunnerDecision::Start);
    // No goal.
    let mut f = ready_facts();
    f.goal_active = false;
    assert_eq!(evaluate(&config, &f), RunnerDecision::Skip("no_goal"));
    // Goal with nothing open.
    let mut f = ready_facts();
    f.goal_open_steps = 0;
    assert_eq!(
        evaluate(&config, &f),
        RunnerDecision::Skip("goal_complete")
    );
    // A parked payment beats every later check (even a running
    // turn): the engine pauses for the owner, it never proceeds.
    let mut f = ready_facts();
    f.payment_parked = true;
    f.turn_running = true;
    assert_eq!(
        evaluate(&config, &f),
        RunnerDecision::Skip("payment_parked")
    );
    // Turn already running.
    let mut f = ready_facts();
    f.turn_running = true;
    assert_eq!(
        evaluate(&config, &f),
        RunnerDecision::Skip("turn_running")
    );
    // A challenge park beats a running turn too (the running
    // turn may BE the parked one — "challenge" is the truth the
    // owner needs) but never outranks a parked payment.
    let mut f = ready_facts();
    f.challenge_parked = true;
    f.turn_running = true;
    assert_eq!(
        evaluate(&config, &f),
        RunnerDecision::Skip("challenge_parked")
    );
    let mut f = ready_facts();
    f.challenge_parked = true;
    f.payment_parked = true;
    assert_eq!(
        evaluate(&config, &f),
        RunnerDecision::Skip("payment_parked")
    );
    // Scoped repeat guard, in contract order: denied_payment
    // ranks below a live challenge park but above the two soft
    // caps; all three outrank a running turn.
    let mut f = ready_facts();
    f.denied_parked = true;
    f.turn_running = true;
    assert_eq!(
        evaluate(&config, &f),
        RunnerDecision::Skip("denied_payment")
    );
    let mut f = ready_facts();
    f.denied_parked = true;
    f.challenge_parked = true;
    assert_eq!(
        evaluate(&config, &f),
        RunnerDecision::Skip("challenge_parked")
    );
    let mut f = ready_facts();
    f.challenge_capped = true;
    f.denied_parked = true;
    assert_eq!(
        evaluate(&config, &f),
        RunnerDecision::Skip("denied_payment")
    );
    let mut f = ready_facts();
    f.challenge_capped = true;
    f.turn_running = true;
    assert_eq!(
        evaluate(&config, &f),
        RunnerDecision::Skip("challenge_capped")
    );
    let mut f = ready_facts();
    f.no_progress_capped = true;
    f.challenge_capped = true;
    assert_eq!(
        evaluate(&config, &f),
        RunnerDecision::Skip("challenge_capped")
    );
    let mut f = ready_facts();
    f.no_progress_capped = true;
    f.turn_running = true;
    assert_eq!(evaluate(&config, &f), RunnerDecision::Skip("no_progress"));
    // Quiet hours.
    let mut f = ready_facts();
    f.in_quiet_hours = true;
    assert_eq!(
        evaluate(&config, &f),
        RunnerDecision::Skip("quiet_hours")
    );
    // Turn budget spent.
    let mut f = ready_facts();
    f.turns_today = config.daily_turn_budget;
    assert_eq!(
        evaluate(&config, &f),
        RunnerDecision::Skip("budget_turns")
    );
    // Token budget spent.
    let mut f = ready_facts();
    f.tokens_today = config.daily_token_budget;
    assert_eq!(
        evaluate(&config, &f),
        RunnerDecision::Skip("budget_tokens")
    );
    // Provider quota exhausted.
    let mut f = ready_facts();
    f.quota_exhausted = true;
    assert_eq!(
        evaluate(&config, &f),
        RunnerDecision::Skip("quota_exhausted")
    );
}

fn turn_outcome(reply: &str, failure: Option<&str>) -> Result<
    crate::server::routes::bots::BotTurnOutcome,
    crate::server::routes::bots::BotTurnError,
> {
    Ok(crate::server::routes::bots::BotTurnOutcome {
        reply: reply.to_string(),
        watchdog_cut: None,
        failure: failure.map(str::to_string),
    })
}

#[test]
fn verdict_names_an_unresolved_challenge_as_the_blocker() {
    // A clean turn that ended with the challenge still standing:
    // stopped, blocker named — never "done".
    let (status, excerpt) = run_verdict(
        &turn_outcome("I could not get past the site's check.", None),
        true,
    );
    assert_eq!(status, "stopped");
    let excerpt = excerpt.unwrap();
    assert!(excerpt.contains("human check"), "excerpt: {excerpt}");
    assert!(excerpt.contains("goal stays open"), "excerpt: {excerpt}");
    // The same clean turn WITHOUT a standing challenge is a
    // normal done (regression: the challenge reading changes
    // nothing when no challenge stands).
    let (status, _) = run_verdict(&turn_outcome("Step finished.", None), false);
    assert_eq!(status, "done");
    // A real failure keeps its own verdict even when a challenge
    // also stands — the failure is the truth that matters.
    let (status, _) = run_verdict(&turn_outcome("dias", Some("provider down")), true);
    assert_eq!(status, "failed");
    // A watchdog cut likewise stays failed.
    let cut = Ok(crate::server::routes::bots::BotTurnOutcome {
        reply: "partial".to_string(),
        watchdog_cut: Some("no progress".to_string()),
        failure: None,
    });
    let (status, _) = run_verdict(&cut, true);
    assert_eq!(status, "failed");
}

#[test]
fn budget_exhaustion_stops_continuation() {
    // One below the budget still starts; AT the budget it stops.
    let config = RunnerConfig {
        enabled: true,
        daily_turn_budget: 3,
        daily_token_budget: 1_000,
        quiet_start: None,
        quiet_end: None,
    };
    let mut f = ready_facts();
    f.turns_today = 2;
    f.tokens_today = 999;
    assert_eq!(evaluate(&config, &f), RunnerDecision::Start);
    f.turns_today = 3;
    assert_eq!(evaluate(&config, &f), RunnerDecision::Skip("budget_turns"));
    f.turns_today = 0;
    f.tokens_today = 1_000;
    assert_eq!(evaluate(&config, &f), RunnerDecision::Skip("budget_tokens"));
}

#[test]
fn quiet_hours_wrap_midnight_and_need_both_ends() {
    let mut config = enabled_config();
    // Only one end set: no window at all.
    config.quiet_start = Some("22:00".to_string());
    assert!(!in_quiet_hours(&config, 23 * 60));
    config.quiet_end = Some("07:00".to_string());
    // Wrapping window 22:00–07:00.
    assert!(in_quiet_hours(&config, 22 * 60));
    assert!(in_quiet_hours(&config, 23 * 60 + 59));
    assert!(in_quiet_hours(&config, 0));
    assert!(in_quiet_hours(&config, 6 * 60 + 59));
    assert!(!in_quiet_hours(&config, 7 * 60));
    assert!(!in_quiet_hours(&config, 12 * 60));
    assert!(!in_quiet_hours(&config, 21 * 60 + 59));
    // Non-wrapping window.
    config.quiet_start = Some("12:00".to_string());
    config.quiet_end = Some("13:00".to_string());
    assert!(in_quiet_hours(&config, 12 * 60 + 30));
    assert!(!in_quiet_hours(&config, 13 * 60));
    // Garbage labels disable the window rather than guessing.
    config.quiet_start = Some("banana".to_string());
    assert!(!in_quiet_hours(&config, 12 * 60 + 30));
}

#[test]
fn store_roundtrip_and_turns_today() {
    let home = temp_home("store");
    let mut store = GoalRunnerStore::default();
    store.configs.insert("bot_a".to_string(), enabled_config());
    let day_start = 1_000_000;
    for (i, started) in [day_start - 5, day_start, day_start + 60]
        .into_iter()
        .enumerate()
    {
        store.runs.push(RunnerRun {
            id: format!("grun_{i}"),
            bot_id: "bot_a".to_string(),
            goal_id: "goal_1".to_string(),
            goal_title: "G".to_string(),
            session_id: "botmsg_bot_a".to_string(),
            status: "done".to_string(),
            started_at: started,
            ended_at: Some(started + 10),
            outcome: None,
            steps_done_start: None,
            steps_done_at_start: None,
        });
    }
    store.runs.push(RunnerRun {
        id: "grun_other".to_string(),
        bot_id: "bot_b".to_string(),
        goal_id: "goal_2".to_string(),
        goal_title: "H".to_string(),
        session_id: "botmsg_bot_b".to_string(),
        status: "done".to_string(),
        started_at: day_start + 30,
        ended_at: None,
        outcome: None,
        steps_done_start: None,
        steps_done_at_start: None,
    });
    save_store_at(&home, &store).unwrap();
    let loaded = load_store_at(&home);
    assert!(loaded.config_for("bot_a").enabled);
    assert!(!loaded.config_for("bot_b").enabled, "default stays off");
    // Only today's runs of THIS bot count against its budget.
    assert_eq!(loaded.turns_today("bot_a", day_start), 2);
    assert_eq!(loaded.turns_today("bot_b", day_start), 1);
    assert_eq!(loaded.last_run("bot_a").unwrap().id, "grun_2");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn reconcile_marks_running_runs_interrupted() {
    let home = temp_home("reconcile");
    let mut store = GoalRunnerStore::default();
    store.runs.push(RunnerRun {
        id: "grun_live".to_string(),
        bot_id: "bot_a".to_string(),
        goal_id: "goal_1".to_string(),
        goal_title: "G".to_string(),
        session_id: "botmsg_bot_a".to_string(),
        status: "running".to_string(),
        started_at: 10,
        ended_at: None,
        outcome: None,
        steps_done_start: None,
        steps_done_at_start: None,
    });
    store.runs.push(RunnerRun {
        id: "grun_done".to_string(),
        bot_id: "bot_a".to_string(),
        goal_id: "goal_1".to_string(),
        goal_title: "G".to_string(),
        session_id: "botmsg_bot_a".to_string(),
        status: "done".to_string(),
        started_at: 5,
        ended_at: Some(9),
        outcome: Some("finished".to_string()),
        steps_done_start: None,
        steps_done_at_start: None,
    });
    save_store_at(&home, &store).unwrap();
    assert!(reconcile_at(&home));
    let loaded = load_store_at(&home);
    let live = loaded.runs.iter().find(|r| r.id == "grun_live").unwrap();
    assert_eq!(live.status, "interrupted");
    assert!(live.ended_at.is_some());
    let done = loaded.runs.iter().find(|r| r.id == "grun_done").unwrap();
    assert_eq!(done.status, "done");
    assert_eq!(done.outcome.as_deref(), Some("finished"));
    // A second reconcile is a no-op (nothing left running).
    assert!(!reconcile_at(&home));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn continuation_prompt_names_goal_open_steps_and_rules() {
    let goal = BotGoal {
        id: "goal_1".to_string(),
        title: "Ship the report".to_string(),
        detail: String::new(),
        status: "active".to_string(),
        steps: vec![
            GoalStep {
                text: "draft it".to_string(),
                done: true,
                evidence: Some("draft.md".to_string()),
            },
            GoalStep {
                text: "verify numbers".to_string(),
                done: false,
                evidence: None,
            },
        ],
        notes: Vec::new(),
        created_at: 1,
        updated_at: 1,
    };
    let prompt = continuation_prompt(&goal);
    assert!(prompt.contains("Ship the report"));
    assert!(prompt.contains("2. verify numbers"));
    assert!(!prompt.contains("1. draft it"), "done steps stay out: {prompt}");
    assert!(prompt.contains("evidence pointer"));
    assert!(prompt.contains("never work"), "payment rule is stated: {prompt}");
}

#[test]
fn per_bot_isolation_of_configs_and_accounting() {
    // Configs, pauses and budgets are keyed per bot: enabling one
    // bot says nothing about another.
    let mut store = GoalRunnerStore::default();
    store.configs.insert("bot_a".to_string(), enabled_config());
    store.pauses.insert(
        "bot_a".to_string(),
        RunnerPause {
            reason: "payment".to_string(),
            since: 5,
            goal_title: "G".to_string(),
        },
    );
    assert!(store.config_for("bot_a").enabled);
    assert!(!store.config_for("bot_b").enabled);
    assert!(store.pauses.get("bot_b").is_none());
    assert_eq!(store.turns_today("bot_b", 0), 0);
}

#[test]
fn goals_file_drives_open_step_count() {
    // The runner reads the SAME goals.json the tools write — no
    // second store: set a goal through the tool-layer fn and the
    // facts source sees it.
    let home = temp_home("goalslink");
    let goals_file = home.join("goals.json");
    set_goal_at(
        &goals_file,
        "bot_a",
        "Two-step goal",
        "",
        &["first".to_string(), "second".to_string()],
    )
    .unwrap();
    let goal = active_goal_at(&goals_file, "bot_a").unwrap();
    assert_eq!(goal.steps.iter().filter(|s| !s.done).count(), 2);
    assert!(active_goal_at(&goals_file, "bot_b").is_none());
    let _ = std::fs::remove_dir_all(&home);
}

// Serialize the DIAS_HOME-touching race test (the env var is
// process-wide; the mutators under test resolve the store through
// it, exactly as production calls them).
static RACE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn concurrent_finish_and_config_never_lose_records() {
    // Store-race repro (audit V6): goal_runner.json has three
    // unlocked writers — the cron tick's run-start records,
    // finish_run (called from each continuation task on
    // completion), and the owner's config updates. A run finishing
    // for bot A ∥ the owner toggling bot B's config load the same
    // snapshot and the last save drops one side. Distinct bot ids
    // per writer.
    let _g = RACE_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = temp_home("race");
    let mut store = GoalRunnerStore::default();
    for i in 0..16 {
        store.runs.push(RunnerRun {
            id: format!("grun_race_{i}"),
            bot_id: format!("bot_race_{i}"),
            goal_id: format!("goal_race_{i}"),
            goal_title: format!("goal{i}alpha title{i}bravo"),
            session_id: format!("botmsg_bot_race_{i}"),
            status: "running".to_string(),
            started_at: 100,
            ended_at: None,
            outcome: None,
            steps_done_start: None,
            steps_done_at_start: None,
        });
    }
    save_store_at(&home, &store).unwrap();
    let prev = std::env::var("DIAS_HOME").ok();
    unsafe { std::env::set_var("DIAS_HOME", &home) };
    std::thread::scope(|scope| {
        for i in 0..16 {
            scope.spawn(move || {
                finish_run(
                    &format!("grun_race_{i}"),
                    Err(BotTurnError::NotConfigured),
                    false,
                    false,
                );
            });
        }
        for i in 0..8 {
            scope.spawn(move || {
                update_config(
                    &format!("bot_cfg_{i}"),
                    RunnerConfigPatch {
                        enabled: Some(true),
                        ..Default::default()
                    },
                );
            });
        }
    });
    match prev {
        Some(v) => unsafe { std::env::set_var("DIAS_HOME", v) },
        None => unsafe { std::env::remove_var("DIAS_HOME") },
    }
    let loaded = load_store_at(&home);
    assert_eq!(loaded.runs.len(), 16, "no run record may vanish");
    for run in &loaded.runs {
        assert_eq!(run.status, "failed", "run {} must be settled", run.id);
    }
    for i in 0..8 {
        let enabled = loaded
            .configs
            .get(&format!("bot_cfg_{i}"))
            .map(|c| c.enabled)
            .unwrap_or(false);
        assert!(enabled, "config for bot_cfg_{i} must persist");
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn challenge_pause_episode_and_run_journal_round_trip() {
    // The store carries a challenge pause episode per bot
    // (serde round-trip through the real store file), and a run
    // finished with the challenge verdict journals as stopped —
    // the exact records the Initiative surface and the Tasks
    // feed read.
    let home = temp_home("challenge-pause");
    let mut store = GoalRunnerStore::default();
    store.pauses.insert(
        "bot_a".to_string(),
        RunnerPause {
            reason: "challenge".to_string(),
            since: 4242,
            goal_title: "Research the market".to_string(),
        },
    );
    store.runs.push(RunnerRun {
        id: "grun_challenge_1".to_string(),
        bot_id: "bot_a".to_string(),
        goal_id: "goal_1".to_string(),
        goal_title: "Research the market".to_string(),
        session_id: "botmsg_bot_a".to_string(),
        status: "running".to_string(),
        started_at: 4242,
        ended_at: None,
        outcome: None,
        steps_done_start: None,
        steps_done_at_start: None,
    });
    save_store_at(&home, &store).unwrap();

    let reloaded = load_store_at(&home);
    assert_eq!(reloaded.pauses.len(), 1);
    assert_eq!(reloaded.pauses["bot_a"].reason, "challenge");
    assert_eq!(reloaded.pauses["bot_a"].since, 4242);

    let (status, excerpt) = run_verdict(&turn_outcome("blocked at the check", None), true);
    finish_run_at(&home, "grun_challenge_1", status, excerpt);
    let loaded = load_store_at(&home);
    let run = &loaded.runs[0];
    assert_eq!(run.status, "stopped");
    assert!(run.ended_at.is_some());
    assert!(
        run.outcome.as_deref().unwrap().contains("human check"),
        "outcome: {:?}",
        run.outcome
    );
    // Bot B has no episode and no runs — nothing leaks across.
    assert!(loaded.pauses.get("bot_b").is_none());
    let _ = std::fs::remove_dir_all(&home);
}

// -- Result gate (DSH pass-2 item 3b): a run may only be reported
// `done` when the goal itself is terminal-complete.

#[test]
fn verdict_gate_claims_done_only_when_the_goal_is_complete() {
    // Complete goal + clean turn → the completion claim stands.
    let (status, _) = run_verdict_gated(&turn_outcome("All steps done.", None), false, true);
    assert_eq!(status, "done");
    // Open goal + clean turn → NOT claimed as complete: the run
    // ended, the goal did not, and the journal says so.
    let (status, excerpt) =
        run_verdict_gated(&turn_outcome("Made progress on step 1.", None), false, false);
    assert_eq!(status, "stopped");
    let excerpt = excerpt.unwrap();
    assert!(excerpt.contains("still open"), "excerpt: {excerpt}");
    assert!(excerpt.contains("NOT complete"), "excerpt: {excerpt}");
    // A real failure keeps its verdict either way — the gate only
    // withdraws completion claims, it never manufactures them.
    let (status, _) =
        run_verdict_gated(&turn_outcome("dias", Some("provider down")), false, false);
    assert_eq!(status, "failed");
    let (status, _) =
        run_verdict_gated(&turn_outcome("dias", Some("provider down")), false, true);
    assert_eq!(status, "failed");
    // The challenge verdict likewise passes through untouched.
    let (status, excerpt) =
        run_verdict_gated(&turn_outcome("stuck at the check", None), true, false);
    assert_eq!(status, "stopped");
    assert!(excerpt.unwrap().contains("human check"));
}

#[test]
fn goal_terminal_complete_reads_the_goal_store() {
    use crate::tools::goals::{progress_at, set_goal_at};
    let home = temp_home("gate-store");
    let goals_file = home.join("goals.json");
    let goal = set_goal_at(
        &goals_file,
        "bot_gate",
        "Gated goal",
        "",
        &["step one".to_string(), "step two".to_string()],
    )
    .unwrap();
    // Active with open steps → not complete.
    assert!(!goal_terminal_complete(&home, "bot_gate", &goal.id));
    // Every step done but still active → complete in substance.
    progress_at(&goals_file, "bot_gate", &[1, 2], &[], None, None, &[]).unwrap();
    assert!(goal_terminal_complete(&home, "bot_gate", &goal.id));
    // Closed done → complete.
    progress_at(&goals_file, "bot_gate", &[], &[], None, Some("done"), &[]).unwrap();
    assert!(goal_terminal_complete(&home, "bot_gate", &goal.id));
    // Unknown goal / unknown bot → never complete.
    assert!(!goal_terminal_complete(&home, "bot_gate", "goal_missing"));
    assert!(!goal_terminal_complete(&home, "bot_other", &goal.id));
    let _ = std::fs::remove_dir_all(&home);
}

// -- Scoped repeat guard -------------------------------------------------

fn fp(
    tool: &str,
    amount: Option<&str>,
    currency: Option<&str>,
    description: Option<&str>,
) -> PaymentFingerprint {
    PaymentFingerprint {
        tool: tool.to_string(),
        amount: amount.map(str::to_string),
        currency: currency.map(str::to_string),
        description: description.map(str::to_string),
    }
}

#[test]
fn fingerprint_matching_is_conservative() {
    let stored = fp("pay_invoice", Some("500000"), Some("VND"), Some("Pay vendor X"));
    // Identical → match.
    assert!(fingerprints_match(
        &stored,
        &fp("pay_invoice", Some("500000"), Some("VND"), Some("Pay vendor X"))
    ));
    // Currency and description compare case-insensitively, and
    // the description after whitespace normalization.
    assert!(fingerprints_match(
        &stored,
        &fp(
            "pay_invoice",
            Some("500000"),
            Some("vnd"),
            Some("  pay   vendor x ")
        )
    ));
    // Any single field differing breaks the match.
    assert!(!fingerprints_match(
        &stored,
        &fp("other_tool", Some("500000"), Some("VND"), Some("Pay vendor X"))
    ));
    assert!(!fingerprints_match(
        &stored,
        &fp("pay_invoice", Some("400000"), Some("VND"), Some("Pay vendor X"))
    ));
    assert!(!fingerprints_match(
        &stored,
        &fp("pay_invoice", Some("500000"), Some("USD"), Some("Pay vendor X"))
    ));
    assert!(!fingerprints_match(
        &stored,
        &fp("pay_invoice", Some("500000"), Some("VND"), Some("Pay vendor Y"))
    ));
    assert!(!fingerprints_match(
        &stored,
        &fp("pay_invoice", Some("500000"), None, Some("Pay vendor X"))
    ));
    assert!(!fingerprints_match(
        &stored,
        &fp("pay_invoice", Some("500000"), Some("VND"), None)
    ));
    // The incoming amount must be present: absent never matches,
    // even when the stored amount is absent too.
    assert!(!fingerprints_match(
        &stored,
        &fp("pay_invoice", None, Some("VND"), Some("Pay vendor X"))
    ));
    let no_amount = fp("pay_invoice", None, Some("VND"), Some("Pay vendor X"));
    assert!(!fingerprints_match(
        &no_amount,
        &fp("pay_invoice", None, Some("VND"), Some("Pay vendor X"))
    ));
    // None == None counts as equal for currency/description.
    let bare = fp("pay_invoice", Some("10"), None, None);
    assert!(fingerprints_match(
        &bare,
        &fp("pay_invoice", Some("10"), None, None)
    ));
}

fn running_goal_run(id: &str, bot_id: &str, goal_id: &str) -> RunnerRun {
    RunnerRun {
        id: id.to_string(),
        bot_id: bot_id.to_string(),
        goal_id: goal_id.to_string(),
        goal_title: "G".to_string(),
        session_id: format!("botmsg_{bot_id}"),
        status: "running".to_string(),
        started_at: 100,
        ended_at: None,
        outcome: None,
        steps_done_start: Some(0),
        steps_done_at_start: None,
    }
}

#[test]
fn record_denied_payment_needs_autonomous_context_and_dedupes() {
    let home = temp_home("deny-record");
    let goals_file = home.join("goals.json");
    let goal = set_goal_at(
        &goals_file,
        "bot_a",
        "Buy supplies",
        "",
        &["pay the vendor".to_string(), "ship it".to_string()],
    )
    .unwrap();
    // No autonomous context anywhere yet: nothing is recorded.
    let print = fp("pay_invoice", Some("500000"), Some("VND"), Some("Pay vendor X"));
    assert!(!record_denied_payment_at(&home, "bot_a", print.clone(), "appr_0"));
    assert!(load_store_at(&home).denied_payments.is_empty());
    // A running Goal Runner run is the context: the deny lands,
    // scoped to the active goal with its first open step as hint.
    let mut store = GoalRunnerStore::default();
    store.runs.push(running_goal_run("grun_d1", "bot_a", &goal.id));
    save_store_at(&home, &store).unwrap();
    assert!(record_denied_payment_at(&home, "bot_a", print.clone(), "appr_1"));
    let loaded = load_store_at(&home);
    assert_eq!(loaded.denied_payments.len(), 1);
    let record = &loaded.denied_payments[0];
    assert!(record.id.starts_with("deny_"), "id: {}", record.id);
    assert_eq!(record.goal_id.as_deref(), Some(goal.id.as_str()));
    assert_eq!(record.goal_title.as_deref(), Some("Buy supplies"));
    assert_eq!(record.step_hint, Some(1));
    assert_eq!(record.approval_id, "appr_1");
    // The lookup the broker uses finds it — and only for the
    // same payment.
    assert!(denied_payment_for_at(&home, "bot_a", &print).is_some());
    assert!(denied_payment_for_at(
        &home,
        "bot_a",
        &fp("pay_invoice", Some("1"), Some("VND"), Some("Pay vendor X"))
    )
    .is_none());
    assert!(denied_payment_for_at(&home, "bot_b", &print).is_none());
    // A repeat deny of the same payment refreshes the record
    // instead of adding a second one.
    assert!(record_denied_payment_at(&home, "bot_a", print.clone(), "appr_2"));
    let loaded = load_store_at(&home);
    assert_eq!(loaded.denied_payments.len(), 1);
    assert_eq!(loaded.denied_payments[0].approval_id, "appr_2");
    // Another bot with no running run still records nothing.
    assert!(!record_denied_payment_at(&home, "bot_b", print, "appr_3"));
    assert_eq!(load_store_at(&home).denied_payments.len(), 1);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn record_denied_payment_accepts_a_running_long_run() {
    use crate::server::long_runs::{LongRun, LongRunStore};
    let home = temp_home("deny-longrun");
    let mut lr_store = LongRunStore::default();
    lr_store.runs.push(LongRun {
        id: "lrun_1".to_string(),
        bot_id: "bot_lr".to_string(),
        session_id: "botmsg_bot_lr".to_string(),
        task: "research and buy".to_string(),
        budget_mins: 60,
        status: "running".to_string(),
        started_at: 100,
        ended_at: None,
        report: None,
        blocked_on_challenge: false,
        elapsed_work_secs: 0,
        resume_count: 0,
        auto_resume: true,
    });
    crate::server::long_runs::save_store_at(&home, &lr_store).unwrap();
    let print = fp("pay_invoice", Some("10"), None, None);
    assert!(record_denied_payment_at(&home, "bot_lr", print, "appr_lr"));
    let loaded = load_store_at(&home);
    assert_eq!(loaded.denied_payments.len(), 1);
    // No active goal: the record stands unscoped.
    assert_eq!(loaded.denied_payments[0].goal_id, None);
    assert_eq!(loaded.denied_payments[0].step_hint, None);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn challenge_track_counts_episodes_and_caps_at_two() {
    let t0 = ChallengeTrack::default();
    // First park: one episode; standing across ticks counts once.
    let (t1, became) = update_challenge_track(&t0, Some("g1"), true, false, 0);
    assert!(!became);
    assert_eq!(t1.parks, 1);
    assert!(t1.in_park);
    assert!(!t1.capped);
    let (t2, _) = update_challenge_track(&t1, Some("g1"), true, false, 0);
    assert_eq!(t2.parks, 1, "a standing park is one episode");
    // Leaving the park clears in_park only.
    let (t3, _) = update_challenge_track(&t2, Some("g1"), false, false, 0);
    assert_eq!(t3.parks, 1);
    assert!(!t3.in_park);
    // Second episode caps, exactly on the transition.
    let (t4, became) = update_challenge_track(&t3, Some("g1"), true, false, 0);
    assert!(became);
    assert_eq!(t4.parks, 2);
    assert!(t4.capped);
    // A later tick does not re-fire the transition.
    let (t5, became) = update_challenge_track(&t4, Some("g1"), false, false, 0);
    assert!(!became);
    assert!(t5.capped, "the cap stands until cleared or resolved");
    // A different goal starts a fresh track.
    let (t6, _) = update_challenge_track(&t5, Some("g2"), true, false, 0);
    assert_eq!(t6.goal_id.as_deref(), Some("g2"));
    assert_eq!(t6.parks, 1);
    assert!(!t6.capped);
}

#[test]
fn challenge_track_resets_only_on_a_real_resolution() {
    let mut track = ChallengeTrack {
        goal_id: Some("g1".to_string()),
        parks: 2,
        in_park: false,
        capped: true,
        last_resolution_at_ms: 0,
    };
    // A "skipped" hand-back is consumed but does NOT reset.
    let (t, _) = update_challenge_track(&track, Some("g1"), false, false, 1_000);
    assert_eq!(t.parks, 2);
    assert!(t.capped);
    assert_eq!(t.last_resolution_at_ms, 1_000);
    track = t;
    // A STALE "done" (older than the consumed marker) does not
    // reset either — the sidecar keeps the last resolution
    // indefinitely.
    let (t, _) = update_challenge_track(&track, Some("g1"), false, true, 500);
    assert!(t.capped);
    // A fresh "done" resets the whole track.
    let (t, _) = update_challenge_track(&track, Some("g1"), false, true, 2_000);
    assert_eq!(t.parks, 0);
    assert!(!t.capped);
    assert!(!t.in_park);
}

#[test]
fn challenge_cap_run_is_born_settled_with_exactly_one_shift_report() {
    use crate::server::shift_reports;
    // The cap transition journals a run that is ALREADY
    // settled (status `skipped`, ended at creation): it never
    // opens a turn and never passes finish_run_at /
    // reconcile_at. Its shift report must still exist —
    // exactly one, upserted by run id — or the owner's shift
    // view has a blind spot exactly where the guard stopped
    // the bot.
    let home = temp_home("challenge-cap-report");
    let goals_file = home.join("goals.json");
    let goal = set_goal_at(
        &goals_file,
        "bot_a",
        "Blocked goal",
        "",
        &["one".to_string(), "two".to_string()],
    )
    .unwrap();

    // Drive the track the way the poll does: first park
    // episode, release, second episode → the cap transition.
    let (t1, became) = update_challenge_track(&ChallengeTrack::default(), Some(&goal.id), true, false, 0);
    assert!(!became);
    journal_challenge_track_at(&home, "bot_a", &goal, 1_000, t1, became);
    let track = load_store_at(&home).challenge_tracks["bot_a"].clone();
    let (t2, became) = update_challenge_track(&track, Some(&goal.id), false, false, 0);
    assert!(!became);
    journal_challenge_track_at(&home, "bot_a", &goal, 1_100, t2, became);
    // No cap yet: nothing journaled, no report.
    assert!(load_store_at(&home).runs.is_empty());
    assert!(shift_reports::list_for_bot_at(&home, "bot_a", 50).is_empty());

    let track = load_store_at(&home).challenge_tracks["bot_a"].clone();
    let (t3, became) = update_challenge_track(&track, Some(&goal.id), true, false, 0);
    assert!(became);
    journal_challenge_track_at(&home, "bot_a", &goal, 1_200, t3, became);

    // The journal holds exactly the one born-settled run.
    let store = load_store_at(&home);
    assert_eq!(store.runs.len(), 1);
    let run = &store.runs[0];
    assert_eq!(run.status, "skipped");
    assert_eq!(run.started_at, 1_200);
    assert_eq!(run.ended_at, Some(1_200));
    assert!(run.outcome.as_deref().unwrap().contains("human check"));
    assert!(store.challenge_tracks["bot_a"].capped);
    let run_id = run.id.clone();

    // And exactly one shift report, carrying the run's real
    // facts: skipped by the cap, no turn ever opened (0 turns
    // / 0 tokens — the ledger holds nothing for it), no step
    // credited (no snapshot: the legacy shape), while the
    // goal's open steps and true progress are still reported.
    let reports = shift_reports::list_for_bot_at(&home, "bot_a", 50);
    assert_eq!(reports.len(), 1);
    let report = &reports[0];
    assert_eq!(report.run_id, run_id);
    assert_eq!(report.id, format!("srep_{run_id}"));
    assert_eq!(report.run_kind, shift_reports::RUN_KIND_GOAL_RUNNER);
    assert_eq!(report.status, "skipped");
    assert_eq!(report.goal_id.as_deref(), Some(goal.id.as_str()));
    assert_eq!(report.goal_title, "Blocked goal");
    assert_eq!(report.turns, 0);
    assert_eq!(report.total_tokens, 0);
    assert!(report.steps_closed.is_empty());
    assert_eq!(report.steps_open.len(), 2);
    let progress = report.goal_progress.as_ref().unwrap();
    assert_eq!(progress.done, 0);
    assert_eq!(progress.total, 2);
    assert!(!report.zero_progress);
    assert!(report.outcome.as_deref().unwrap().contains("human check"));

    // Later ticks see `capped` already set and journal
    // nothing more: no second run, no second report.
    let track = load_store_at(&home).challenge_tracks["bot_a"].clone();
    let (t4, became) = update_challenge_track(&track, Some(&goal.id), true, false, 0);
    assert!(!became);
    if t4 != track {
        journal_challenge_track_at(&home, "bot_a", &goal, 1_300, t4, became);
    }
    assert_eq!(load_store_at(&home).runs.len(), 1);
    assert_eq!(shift_reports::list_for_bot_at(&home, "bot_a", 50).len(), 1);

    // A boot reconcile afterwards leaves the settled run (and
    // its report) alone — reconcile only closes `running`
    // runs — and re-recording the same run upserts instead of
    // duplicating.
    assert!(!reconcile_at(&home));
    shift_reports::record_goal_run_at(&home, &load_store_at(&home).runs[0].clone());
    assert_eq!(shift_reports::list_for_bot_at(&home, "bot_a", 50).len(), 1);

    // The ordinary settle path on the same journal still
    // produces exactly its own one report — no cross-talk, no
    // duplicate of the cap run's.
    let mut store = load_store_at(&home);
    store.runs.push(running_goal_run("grun_normal_1", "bot_a", &goal.id));
    save_store_at(&home, &store).unwrap();
    finish_run_at(&home, "grun_normal_1", "stopped", Some("ended".to_string()));
    let reports = shift_reports::list_for_bot_at(&home, "bot_a", 50);
    assert_eq!(reports.len(), 2);
    assert_eq!(reports.iter().filter(|r| r.run_id == run_id).count(), 1);
    assert_eq!(
        reports.iter().filter(|r| r.run_id == "grun_normal_1").count(),
        1
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn progress_track_caps_after_two_no_progress_runs() {
    let t0 = ProgressTrack::default();
    // Two counted runs with no step completed: capped.
    let t1 = update_progress_track(&t0, Some("g1"), Some(0), Some(0), false, true);
    assert_eq!(t1.streak, 1);
    assert!(!t1.capped);
    let t2 = update_progress_track(&t1, Some("g1"), Some(0), Some(0), false, true);
    assert_eq!(t2.streak, 2);
    assert!(t2.capped);
    // A run that completed a step resets streak and cap.
    let t3 = update_progress_track(&t2, Some("g1"), Some(0), Some(1), false, true);
    assert_eq!(t3.streak, 0);
    assert!(!t3.capped);
    // A failed run neither extends nor resets the streak.
    let t4 = update_progress_track(&t1, Some("g1"), Some(0), Some(0), false, false);
    assert_eq!(t4.streak, 1);
    assert!(!t4.capped);
    // A terminal/gone goal resets.
    let t5 = update_progress_track(&t2, Some("g1"), Some(0), Some(0), true, true);
    assert_eq!(t5.streak, 0);
    assert!(!t5.capped);
    // A different goal starts fresh.
    let t6 = update_progress_track(&t2, Some("g2"), Some(0), Some(0), false, true);
    assert_eq!(t6.goal_id.as_deref(), Some("g2"));
    assert_eq!(t6.streak, 1);
}

#[test]
fn finish_run_advances_the_no_progress_track() {
    let home = temp_home("progress-finish");
    let goals_file = home.join("goals.json");
    let goal = set_goal_at(
        &goals_file,
        "bot_a",
        "Two steps",
        "",
        &["one".to_string(), "two".to_string()],
    )
    .unwrap();
    let mut store = GoalRunnerStore::default();
    for id in ["grun_p1", "grun_p2", "grun_p3", "grun_p4"] {
        store.runs.push(running_goal_run(id, "bot_a", &goal.id));
    }
    save_store_at(&home, &store).unwrap();
    finish_run_at(&home, "grun_p1", "stopped", Some("ended".to_string()));
    let loaded = load_store_at(&home);
    assert_eq!(loaded.progress_tracks["bot_a"].streak, 1);
    assert!(!loaded.progress_tracks["bot_a"].capped);
    finish_run_at(&home, "grun_p2", "stopped", Some("ended".to_string()));
    let loaded = load_store_at(&home);
    assert_eq!(loaded.progress_tracks["bot_a"].streak, 2);
    assert!(loaded.progress_tracks["bot_a"].capped);
    // A failed run says nothing about progress: streak stands.
    finish_run_at(&home, "grun_p3", "failed", Some("dias".to_string()));
    let loaded = load_store_at(&home);
    assert_eq!(loaded.progress_tracks["bot_a"].streak, 2);
    assert!(loaded.progress_tracks["bot_a"].capped);
    // A run during which a step actually completed resets.
    crate::tools::goals::progress_at(
        &goals_file,
        "bot_a",
        &[1],
        &[],
        None,
        None,
        &[(1, "one.md".to_string())],
    )
    .unwrap();
    finish_run_at(&home, "grun_p4", "stopped", Some("ended".to_string()));
    let loaded = load_store_at(&home);
    assert_eq!(loaded.progress_tracks["bot_a"].streak, 0);
    assert!(!loaded.progress_tracks["bot_a"].capped);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn clear_denied_payment_and_soft_blocks() {
    let home = temp_home("clear-blocks");
    insert_denied_payment_at(
        &home,
        DeniedPayment {
            id: "deny_1".to_string(),
            bot_id: "bot_a".to_string(),
            goal_id: Some("g1".to_string()),
            goal_title: Some("G".to_string()),
            step_hint: Some(1),
            fingerprint: fp("pay_invoice", Some("10"), None, None),
            denied_at: 100,
            approval_id: "appr_1".to_string(),
        },
    );
    let mut store = load_store_at(&home);
    store.challenge_tracks.insert(
        "bot_a".to_string(),
        ChallengeTrack {
            goal_id: Some("g1".to_string()),
            parks: 2,
            in_park: false,
            capped: true,
            last_resolution_at_ms: 0,
        },
    );
    store.progress_tracks.insert(
        "bot_a".to_string(),
        ProgressTrack {
            goal_id: Some("g1".to_string()),
            streak: 2,
            capped: true,
        },
    );
    save_store_at(&home, &store).unwrap();
    // The blocks view shows all three.
    let view = runner_blocks_view_at(&home, "bot_a");
    assert_eq!(view["denied_payments"].as_array().unwrap().len(), 1);
    assert_eq!(view["challenge"]["parks"], 2);
    assert_eq!(view["challenge"]["capped"], true);
    assert_eq!(view["no_progress"]["streak"], 2);
    assert_eq!(view["no_progress"]["capped"], true);
    // Clearing soft blocks removes the two tracks and leaves
    // the denied-payment record standing.
    clear_soft_blocks_at(&home, "bot_a");
    let loaded = load_store_at(&home);
    assert!(loaded.challenge_tracks.is_empty());
    assert!(loaded.progress_tracks.is_empty());
    assert_eq!(loaded.denied_payments.len(), 1);
    // Clearing a denied record is per-record and per-bot.
    assert!(!clear_denied_payment_at(&home, "bot_b", "deny_1"));
    assert!(clear_denied_payment_at(&home, "bot_a", "deny_1"));
    assert!(load_store_at(&home).denied_payments.is_empty());
    assert!(!clear_denied_payment_at(&home, "bot_a", "deny_1"));
    let view = runner_blocks_view_at(&home, "bot_a");
    assert_eq!(view["denied_payments"].as_array().unwrap().len(), 0);
    assert!(view["challenge"].is_null());
    assert!(view["no_progress"].is_null());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn store_file_without_guard_fields_still_loads() {
    // A goal_runner.json written before the repeat guard
    // existed (no denied_payments / tracks, a run with no
    // steps_done_start) loads with empty guard state.
    let home = temp_home("legacy-store");
    std::fs::write(
        home.join("goal_runner.json"),
        r#"{
            "configs": {},
            "runs": [{
                "id": "grun_old",
                "bot_id": "bot_a",
                "goal_id": "g1",
                "goal_title": "G",
                "session_id": "botmsg_bot_a",
                "status": "done",
                "started_at": 5,
                "ended_at": 9,
                "outcome": "done"
            }],
            "pauses": {}
        }"#,
    )
    .unwrap();
    let loaded = load_store_at(&home);
    assert_eq!(loaded.runs.len(), 1);
    assert_eq!(loaded.runs[0].steps_done_start, None);
    assert!(loaded.denied_payments.is_empty());
    assert!(loaded.challenge_tracks.is_empty());
    assert!(loaded.progress_tracks.is_empty());
    let _ = std::fs::remove_dir_all(&home);
}

// -- Budget view ---------------------------------------------------------

fn budget_usage_record(
    ts: i64,
    bot_id: Option<&str>,
    session_id: Option<&str>,
    input: u64,
    output: u64,
) -> crate::server::usage::UsageRecord {
    crate::server::usage::UsageRecord {
        ts,
        provider: "test".to_string(),
        model: "m".to_string(),
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        bot_id: bot_id.map(str::to_string),
        session_id: session_id.map(str::to_string),
    }
}

fn budget_long_run(
    id: &str,
    bot_id: &str,
    session_id: &str,
    started_at: i64,
    ended_at: Option<i64>,
) -> crate::server::long_runs::LongRun {
    crate::server::long_runs::LongRun {
        id: id.to_string(),
        bot_id: bot_id.to_string(),
        session_id: session_id.to_string(),
        task: "long task".to_string(),
        budget_mins: 60,
        status: if ended_at.is_some() {
            "done".to_string()
        } else {
            "running".to_string()
        },
        started_at,
        ended_at,
        report: None,
        blocked_on_challenge: false,
        elapsed_work_secs: 0,
        resume_count: 0,
        auto_resume: true,
    }
}

fn write_usage_ledger(home: &Path, records: &[crate::server::usage::UsageRecord]) {
    let body: Vec<String> = records
        .iter()
        .map(|r| serde_json::to_string(r).unwrap())
        .collect();
    std::fs::write(home.join("usage.jsonl"), body.join("\n") + "\n").unwrap();
}

const BUDGET_KEYS: [&str; 11] = [
    "enabled",
    "day_start",
    "turn_budget",
    "token_budget",
    "turns_used",
    "tokens_used",
    "turns_remaining",
    "tokens_remaining",
    "turns_over",
    "tokens_over",
    "long_run_tokens_today",
];

#[test]
fn budget_view_at_resets_at_day_start() {
    // Test 1 (day reset): journal runs, ledger rows and long
    // runs from BEFORE local midnight count for nothing; the
    // same facts after midnight count in full.
    let home = temp_home("budget-day");
    let day_start = local_day_start(1_700_000_000);
    let now = day_start + 3_600;
    let mut store = GoalRunnerStore::default();
    store.configs.insert("bot_a".to_string(), enabled_config());
    for (id, started) in [
        ("grun_before", day_start - 100),
        ("grun_today_1", day_start + 10),
        ("grun_today_2", day_start + 20),
    ] {
        store.runs.push(RunnerRun {
            id: id.to_string(),
            bot_id: "bot_a".to_string(),
            goal_id: "g1".to_string(),
            goal_title: "G".to_string(),
            session_id: "botmsg_bot_a".to_string(),
            status: "done".to_string(),
            started_at: started,
            ended_at: Some(started + 5),
            outcome: None,
            steps_done_start: None,
            steps_done_at_start: None,
        });
    }
    store.runs.push(RunnerRun {
        id: "grun_other_bot".to_string(),
        bot_id: "bot_b".to_string(),
        goal_id: "g2".to_string(),
        goal_title: "H".to_string(),
        session_id: "botmsg_bot_b".to_string(),
        status: "done".to_string(),
        started_at: day_start + 10,
        ended_at: None,
        outcome: None,
        steps_done_start: None,
        steps_done_at_start: None,
    });
    save_store_at(&home, &store).unwrap();
    write_usage_ledger(
        &home,
        &[
            budget_usage_record(day_start - 100, Some("bot_a"), Some("s1"), 9_000, 999),
            budget_usage_record(day_start + 10, Some("bot_a"), Some("s1"), 100, 50),
            budget_usage_record(day_start + 20, Some("bot_a"), Some("s1"), 200, 0),
            budget_usage_record(day_start + 10, Some("bot_b"), Some("s1"), 8_888, 0),
            budget_usage_record(day_start + 10, None, Some("s1"), 7_777, 0),
        ],
    );
    let view = budget_view_at(&home, "bot_a", now);
    assert_eq!(view.day_start, day_start);
    assert!(view.enabled);
    assert_eq!(view.turns_used, 2, "only today's continuation runs count");
    assert_eq!(
        view.tokens_used, 350,
        "only today's ledger rows of this bot count"
    );
    assert_eq!(view.turns_remaining, 22);
    assert_eq!(view.tokens_remaining, 500_000 - 350);
    assert_eq!(view.turns_over, 0);
    assert_eq!(view.tokens_over, 0);
    assert_eq!(view.long_run_tokens_today, 0, "no long runs journaled");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn budget_view_remaining_follows_a_custom_config() {
    // Test 2 (custom budgets): remaining/over derive from the
    // bot's OWN config, not the defaults.
    let config = RunnerConfig {
        enabled: true,
        daily_turn_budget: 5,
        daily_token_budget: 1_000,
        quiet_start: None,
        quiet_end: None,
    };
    let view = budget_view_from(&config, 42_000, 2, 300, 120);
    assert_eq!(view.turn_budget, 5);
    assert_eq!(view.token_budget, 1_000);
    assert_eq!(view.day_start, 42_000);
    assert_eq!(view.turns_used, 2);
    assert_eq!(view.tokens_used, 300);
    assert_eq!(view.turns_remaining, 3);
    assert_eq!(view.tokens_remaining, 700);
    assert_eq!(view.turns_over, 0);
    assert_eq!(view.tokens_over, 0);
    // The long-run figure is an annotation carried through
    // untouched — it is not subtracted from anything.
    assert_eq!(view.long_run_tokens_today, 120);
    assert_eq!(view.tokens_remaining, 700);
}

#[test]
fn budget_view_over_budget_reports_zero_remaining_and_the_overage() {
    // Test 3 (over budget): remaining floors at zero (never
    // negative) and `over` carries exactly the excess, for
    // turns and tokens alike.
    let config = RunnerConfig::default();
    let view = budget_view_from(&config, 1_000, 30, 600_000, 0);
    assert_eq!(view.turns_remaining, 0);
    assert_eq!(view.tokens_remaining, 0);
    assert_eq!(view.turns_over, 6);
    assert_eq!(view.tokens_over, 100_000);
    // Exactly AT the budget: nothing remaining, nothing over.
    let view = budget_view_from(&config, 1_000, 24, 500_000, 0);
    assert_eq!(view.turns_remaining, 0);
    assert_eq!(view.tokens_remaining, 0);
    assert_eq!(view.turns_over, 0);
    assert_eq!(view.tokens_over, 0);
}

#[test]
fn budget_view_disabled_runner_still_reports_every_field() {
    // Test 4 (runner off): the view is complete even with the
    // engine disabled — defaults for the budgets, real usage,
    // and every key present on serialize.
    let home = temp_home("budget-disabled");
    let day_start = local_day_start(1_700_000_000);
    let now = day_start + 60;
    write_usage_ledger(
        &home,
        &[budget_usage_record(
            day_start + 10,
            Some("bot_off"),
            Some("s1"),
            40,
            2,
        )],
    );
    let view = budget_view_at(&home, "bot_off", now);
    assert!(!view.enabled, "no config at all reads as the default: off");
    assert_eq!(view.turn_budget, 24);
    assert_eq!(view.token_budget, 500_000);
    assert_eq!(view.turns_used, 0);
    assert_eq!(view.tokens_used, 42);
    assert_eq!(view.turns_remaining, 24);
    assert_eq!(view.tokens_remaining, 500_000 - 42);
    let value = serde_json::to_value(&view).unwrap();
    let object = value.as_object().unwrap();
    for key in BUDGET_KEYS {
        assert!(
            object.contains_key(key),
            "disabled view is missing key {key}"
        );
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn budget_view_serializes_exactly_the_contract_keys() {
    // Test 6 (serialize contract): exactly the 11 keys, with
    // exactly the contract's names and value shapes.
    let config = RunnerConfig {
        enabled: true,
        ..RunnerConfig::default()
    };
    let view = budget_view_from(&config, 1_795_104_000, 3, 123_456, 0);
    let value = serde_json::to_value(&view).unwrap();
    let object = value.as_object().unwrap();
    assert_eq!(object.len(), 11, "budget view keys: {object:?}");
    for key in BUDGET_KEYS {
        assert!(object.contains_key(key), "missing contract key {key}");
    }
    assert_eq!(value["enabled"], true);
    assert_eq!(value["day_start"], 1_795_104_000);
    assert_eq!(value["turn_budget"], 24);
    assert_eq!(value["token_budget"], 500_000);
    assert_eq!(value["turns_used"], 3);
    assert_eq!(value["tokens_used"], 123_456);
    assert_eq!(value["turns_remaining"], 21);
    assert_eq!(value["tokens_remaining"], 376_544);
    assert_eq!(value["turns_over"], 0);
    assert_eq!(value["tokens_over"], 0);
    assert_eq!(value["long_run_tokens_today"], 0);
}

#[test]
fn long_run_tokens_match_session_and_window_and_never_double_count() {
    // Test 5 (long runs): a record counts only when it is this
    // bot's, at/after day_start, on a long run's own session,
    // and inside that run's window for today. Two overlapping
    // runs on the same session never count one record twice.
    let day_start = 1_000;
    let now = 5_000;
    let runs = vec![
        // Started yesterday: today's window opens at day_start.
        budget_long_run("lrun_a", "bot_a", "sess_a", 900, Some(3_000)),
        // Same session, overlapping window (2000..4000).
        budget_long_run("lrun_c", "bot_a", "sess_a", 2_000, Some(4_000)),
        // Still running: its window closes at `now`.
        budget_long_run("lrun_d", "bot_a", "sess_d", 4_000, None),
        // Another bot's run on the same session name: not bot_a's.
        budget_long_run("lrun_b", "bot_b", "sess_a", 1_000, Some(4_000)),
    ];
    let rec = |ts: i64, bot: &str, session: &str, tokens: u64| {
        budget_usage_record(ts, Some(bot), Some(session), tokens, 0)
    };
    let records = vec![
        rec(500, "bot_a", "sess_a", 10_000),      // before day_start: no
        rec(1_500, "bot_a", "sess_a", 100),       // in lrun_a only
        rec(2_500, "bot_a", "sess_a", 200),       // in BOTH overlapping runs: once
        rec(3_500, "bot_a", "sess_a", 400),       // in lrun_c only (a ended)
        rec(4_500, "bot_a", "sess_a", 800),       // after both sess_a runs: no
        rec(1_500, "bot_a", "sess_other", 1_600), // unknown session: no
        rec(1_500, "bot_b", "sess_a", 3_200),     // another bot: no
        rec(4_500, "bot_a", "sess_d", 50),        // running run, before now
        rec(5_500, "bot_a", "sess_d", 60),        // after now: no
        budget_usage_record(1_500, Some("bot_a"), None, 70, 0), // no session: no
    ];
    let total = long_run_tokens_from_records(&records, &runs, "bot_a", day_start, now);
    assert_eq!(total, 100 + 200 + 400 + 50);
    // Bot B's own view sees only its own run's window.
    let total_b = long_run_tokens_from_records(&records, &runs, "bot_b", day_start, now);
    assert_eq!(total_b, 3_200);

    // The same facts through the on-disk stores: the budget
    // view's annotation matches, and the tokens stay a subset
    // of (here: part of) the day's total ledger spend.
    let home = temp_home("budget-longrun");
    let real_day_start = local_day_start(1_700_000_000);
    let real_now = real_day_start + 3_600;
    let mut lr_store = crate::server::long_runs::LongRunStore::default();
    lr_store.runs.push(budget_long_run(
        "lrun_live",
        "bot_a",
        "sess_live",
        real_day_start - 100,
        Some(real_day_start + 7_200),
    ));
    crate::server::long_runs::save_store_at(&home, &lr_store).unwrap();
    write_usage_ledger(
        &home,
        &[
            budget_usage_record(
                real_day_start + 10,
                Some("bot_a"),
                Some("sess_live"),
                300,
                0,
            ),
            budget_usage_record(
                real_day_start + 20,
                Some("bot_a"),
                Some("botmsg_bot_a"),
                700,
                0,
            ),
        ],
    );
    let view = budget_view_at(&home, "bot_a", real_now);
    assert_eq!(view.tokens_used, 1_000);
    assert_eq!(view.long_run_tokens_today, 300);
    let _ = std::fs::remove_dir_all(&home);
}
