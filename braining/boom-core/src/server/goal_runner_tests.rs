use super::*;
use crate::tools::goals::{set_goal_at, GoalStep};

fn temp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "boom-goal-runner-test-{}-{}",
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
    let (status, _) = run_verdict(&turn_outcome("boom", Some("provider down")), true);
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

// Serialize the BOOM_HOME-touching race test (the env var is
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
        });
    }
    save_store_at(&home, &store).unwrap();
    let prev = std::env::var("BOOM_HOME").ok();
    unsafe { std::env::set_var("BOOM_HOME", &home) };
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
        Some(v) => unsafe { std::env::set_var("BOOM_HOME", v) },
        None => unsafe { std::env::remove_var("BOOM_HOME") },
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
        run_verdict_gated(&turn_outcome("boom", Some("provider down")), false, false);
    assert_eq!(status, "failed");
    let (status, _) =
        run_verdict_gated(&turn_outcome("boom", Some("provider down")), false, true);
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
