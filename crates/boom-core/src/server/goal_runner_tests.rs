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
