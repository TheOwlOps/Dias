use super::*;
use crate::server::goal_runner::RunnerRun;
use crate::server::long_runs::LongRun;
use crate::tools::goals::{progress_at, set_goal_at};
use crate::tools::plan::PlanStep;

fn temp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "boom-shift-reports-test-{}-{}",
        std::process::id(),
        tag
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn usage_line(ts: i64, bot: &str, session: &str, input: u64, output: u64) -> String {
    format!(
        "{{\"ts\":{ts},\"provider\":\"test\",\"model\":\"m\",\"input_tokens\":{input},\"output_tokens\":{output},\"bot_id\":\"{bot}\",\"session_id\":\"{session}\"}}"
    )
}

fn write_lines(home: &Path, file: &str, lines: &[String]) {
    let body = lines.join("\n");
    std::fs::write(home.join(file), if body.is_empty() { body } else { format!("{body}\n") })
        .unwrap();
}

fn goal_run(
    bot_id: &str,
    goal_id: &str,
    status: &str,
    started_at: i64,
    ended_at: i64,
    snapshot: Option<Vec<u32>>,
) -> RunnerRun {
    RunnerRun {
        id: format!("grun_{started_at}_test"),
        bot_id: bot_id.to_string(),
        goal_id: goal_id.to_string(),
        goal_title: "Test goal".to_string(),
        session_id: format!("botmsg_{bot_id}"),
        status: status.to_string(),
        started_at,
        ended_at: Some(ended_at),
        outcome: Some("run outcome".to_string()),
        steps_done_start: None,
        steps_done_at_start: snapshot,
    }
}

#[test]
fn goal_run_report_attributes_steps_and_sums_window_tokens() {
    let home = temp_home("attr");
    let goals_file = home.join("goals.json");
    let goal = set_goal_at(
        &goals_file,
        "bot_a",
        "Test goal",
        "",
        &["one".into(), "two".into(), "three".into()],
    )
    .unwrap();
    // Step 1 was closed by the OWNER before the run started.
    progress_at(
        &goals_file,
        "bot_a",
        &[1],
        &[],
        None,
        None,
        &[(1, "owner.txt".to_string())],
    )
    .unwrap();
    // Step 2 was closed during the run.
    progress_at(
        &goals_file,
        "bot_a",
        &[2],
        &[],
        None,
        None,
        &[(2, "run/step2.txt".to_string())],
    )
    .unwrap();
    write_lines(
        &home,
        "usage.jsonl",
        &[
            usage_line(1_500, "bot_a", "botmsg_bot_a", 100, 50),
            usage_line(1_600, "bot_a", "botmsg_bot_a", 200, 100),
            usage_line(500, "bot_a", "botmsg_bot_a", 999, 999), // before window
            usage_line(2_500, "bot_a", "botmsg_bot_a", 999, 999), // after window
            usage_line(1_550, "bot_b", "botmsg_bot_b", 999, 999), // other bot
            usage_line(1_550, "bot_a", "cron_job1", 999, 999),  // other session
        ],
    );
    let run = goal_run("bot_a", &goal.id, "stopped", 1_000, 2_000, Some(vec![0]));
    let report = build_goal_run_report_at(&home, &run);
    assert_eq!(report.run_kind, RUN_KIND_GOAL_RUNNER);
    assert_eq!(report.status, "stopped");
    assert_eq!(report.turns, 2);
    assert_eq!(report.input_tokens, 300);
    assert_eq!(report.output_tokens, 150);
    assert_eq!(report.total_tokens, 450);
    // Only step 2 is credited to this run; step 1 predates it.
    assert_eq!(report.steps_closed.len(), 1);
    assert_eq!(report.steps_closed[0].n, 2);
    assert_eq!(
        report.steps_closed[0].evidence.as_deref(),
        Some("run/step2.txt")
    );
    assert_eq!(report.steps_open.len(), 1);
    assert_eq!(report.steps_open[0].n, 3);
    let progress = report.goal_progress.unwrap();
    assert_eq!(progress.done, 2);
    assert_eq!(progress.total, 3);
    assert_eq!(progress.status, "active");
    assert!(!report.zero_progress);
}

#[test]
fn goal_run_report_flags_zero_progress_only_when_the_run_spent() {
    let home = temp_home("zero");
    let goals_file = home.join("goals.json");
    let goal = set_goal_at(
        &goals_file,
        "bot_a",
        "Test goal",
        "",
        &["one".into(), "two".into()],
    )
    .unwrap();
    // The NightBudget pattern: a full run that re-verified
    // finished work and closed nothing.
    write_lines(
        &home,
        "usage.jsonl",
        &[usage_line(1_500, "bot_a", "botmsg_bot_a", 99_000, 901)],
    );
    let run = goal_run("bot_a", &goal.id, "stopped", 1_000, 2_000, Some(vec![]));
    let report = build_goal_run_report_at(&home, &run);
    assert!(report.steps_closed.is_empty());
    assert!(report.zero_progress);
    assert_eq!(report.total_tokens, 99_901);

    // A run that never got a turn in (skipped) spent nothing:
    // not a zero-progress run, just no run at all.
    let skipped = goal_run("bot_a", &goal.id, "skipped", 3_000, 3_100, Some(vec![]));
    let report = build_goal_run_report_at(&home, &skipped);
    assert!(!report.zero_progress);
    assert_eq!(report.turns, 0);
}

#[test]
fn goal_run_report_carries_standing_parks_and_owner_denies() {
    let home = temp_home("parks");
    let goals_file = home.join("goals.json");
    let goal = set_goal_at(
        &goals_file,
        "bot_a",
        "Test goal",
        "",
        &["pay".into()],
    )
    .unwrap();
    let (park, _) = park_questions::raise_at(
        &home,
        park_questions::KIND_PAYMENT,
        "bot_a",
        "botmsg_bot_a",
        "mcp_stripe_create_charge",
        "Charge a card via Stripe (250 USD)",
        900,
    );
    // Another bot's park must not leak into this report.
    park_questions::raise_at(
        &home,
        park_questions::KIND_CHALLENGE,
        "bot_b",
        "botmsg_bot_b",
        "web_fetch",
        "human check",
        900,
    );
    write_lines(
        &home,
        "approval-decisions.jsonl",
        &[
            // The owner's deny, inside the window.
            "{\"ts\":1500,\"event\":\"denied\",\"request_id\":\"brok_1\",\"bot_id\":\"bot_a\",\"session_id\":\"botmsg_bot_a\",\"tool\":\"mcp_stripe_create_charge\",\"class\":\"payment\",\"summary\":\"Charge a card via Stripe (250 USD)\",\"source\":\"user\",\"decision\":\"deny\"}".to_string(),
            // A park that died with its turn is NOT an owner deny.
            "{\"ts\":1550,\"event\":\"turn_ended\",\"request_id\":\"brok_2\",\"bot_id\":\"bot_a\",\"session_id\":\"botmsg_bot_a\",\"tool\":\"mcp_stripe_create_charge\",\"class\":\"payment\",\"summary\":\"x\",\"source\":\"turn_end\",\"decision\":\"deny\"}".to_string(),
            // A timeout is not an owner deny either.
            "{\"ts\":1600,\"event\":\"timeout\",\"request_id\":\"brok_3\",\"bot_id\":\"bot_a\",\"session_id\":\"botmsg_bot_a\",\"tool\":\"mcp_stripe_create_charge\",\"class\":\"payment\",\"summary\":\"x\",\"source\":\"timeout\",\"decision\":\"deny\"}".to_string(),
            // Outside the window.
            "{\"ts\":2500,\"event\":\"denied\",\"request_id\":\"brok_4\",\"bot_id\":\"bot_a\",\"session_id\":\"botmsg_bot_a\",\"tool\":\"mcp_stripe_create_charge\",\"class\":\"payment\",\"summary\":\"x\",\"source\":\"user\",\"decision\":\"deny\"}".to_string(),
        ],
    );
    let run = goal_run("bot_a", &goal.id, "stopped", 1_000, 2_000, Some(vec![]));
    let report = build_goal_run_report_at(&home, &run);
    assert_eq!(report.parks_waiting.len(), 1);
    assert_eq!(report.parks_waiting[0].id, park.id);
    assert_eq!(report.parks_waiting[0].kind, "payment");
    assert_eq!(
        report.parks_waiting[0].tool,
        "mcp_stripe_create_charge"
    );
    assert_eq!(report.denies.len(), 1);
    assert_eq!(report.denies[0].request_id, "brok_1");
    assert_eq!(report.denies[0].at, 1_500);
}

#[test]
fn long_run_report_uses_the_settled_plan() {
    let home = temp_home("long");
    write_lines(
        &home,
        "usage.jsonl",
        &[usage_line(1_500, "bot_a", "botmsg_bot_a", 709_129, 4_773)],
    );
    let run = LongRun {
        id: "lrun_1_test".to_string(),
        bot_id: "bot_a".to_string(),
        session_id: "botmsg_bot_a".to_string(),
        task: "Write the marathon files".to_string(),
        budget_mins: 60,
        status: "done".to_string(),
        started_at: 1_000,
        ended_at: Some(2_000),
        report: Some("Work-until-done run — done (budget 60 minutes).".to_string()),
        blocked_on_challenge: false,
        elapsed_work_secs: 0,
        resume_count: 0,
        auto_resume: true,
    };
    let plan = SessionPlan {
        steps: vec![
            PlanStep {
                text: "step one".to_string(),
                status: "done".to_string(),
                error: None,
                turn_id: None,
            },
            PlanStep {
                text: "step two".to_string(),
                status: "done".to_string(),
                error: None,
                turn_id: None,
            },
            PlanStep {
                text: "step three".to_string(),
                status: "failed".to_string(),
                error: Some("boom".to_string()),
                turn_id: None,
            },
            PlanStep {
                text: "step four".to_string(),
                status: "in_progress".to_string(),
                error: None,
                turn_id: None,
            },
        ],
        updated_at: 1_900,
    };
    let report = build_long_run_report_at(&home, &run, Some(&plan));
    assert_eq!(report.run_kind, RUN_KIND_LONG_RUN);
    assert_eq!(report.goal_id, None);
    assert_eq!(report.goal_title, "Write the marathon files");
    assert_eq!(report.total_tokens, 713_902);
    assert_eq!(report.turns, 1);
    assert_eq!(report.steps_closed.len(), 2);
    assert!(report.steps_closed.iter().all(|s| s.evidence.is_none()));
    assert_eq!(report.steps_open.len(), 2);
    assert_eq!(report.steps_open[0].note.as_deref(), Some("failed"));
    assert_eq!(report.steps_open[1].note.as_deref(), Some("in_progress"));
    let progress = report.goal_progress.unwrap();
    assert_eq!(progress.done, 2);
    assert_eq!(progress.total, 4);
    assert!(!report.zero_progress);
    assert!(report.outcome.unwrap().contains("Work-until-done"));

    // No plan survived: steps stay empty, nothing is invented.
    let report = build_long_run_report_at(&home, &run, None);
    assert!(report.steps_closed.is_empty());
    assert!(report.steps_open.is_empty());
    assert!(report.goal_progress.is_none());
}

#[test]
fn legacy_run_without_snapshot_attributes_nothing() {
    let home = temp_home("legacy");
    let goals_file = home.join("goals.json");
    let goal = set_goal_at(
        &goals_file,
        "bot_a",
        "Test goal",
        "",
        &["one".into(), "two".into()],
    )
    .unwrap();
    progress_at(&goals_file, "bot_a", &[1, 2], &[], None, Some("done"), &[])
        .unwrap();
    write_lines(
        &home,
        "usage.jsonl",
        &[usage_line(1_500, "bot_a", "botmsg_bot_a", 10, 5)],
    );
    let run = goal_run("bot_a", &goal.id, "done", 1_000, 2_000, None);
    let report = build_goal_run_report_at(&home, &run);
    assert!(report.steps_closed.is_empty());
    let progress = report.goal_progress.unwrap();
    assert_eq!(progress.done, 2);
    assert_eq!(progress.total, 2);
    assert_eq!(progress.status, "done");
    assert!(!report.zero_progress);
}

#[test]
fn wire_shape_keeps_nullable_keys_explicit() {
    // The wire contract: nullable fields serialize as explicit
    // nulls, never as absent keys — strict consumers reject a
    // missing key. (A first build skipped None fields and the
    // desktop section wedged on exactly that.)
    let report = ShiftReport {
        id: "srep_x".to_string(),
        bot_id: "bot_a".to_string(),
        run_id: "lrun_x".to_string(),
        run_kind: RUN_KIND_LONG_RUN.to_string(),
        goal_id: None,
        goal_title: "t".to_string(),
        session_id: "botmsg_bot_a".to_string(),
        status: "done".to_string(),
        started_at: 1,
        ended_at: 2,
        turns: 1,
        input_tokens: 3,
        output_tokens: 4,
        total_tokens: 7,
        steps_closed: vec![ShiftStepClosed {
            n: 1,
            text: "s".to_string(),
            evidence: None,
        }],
        steps_open: vec![ShiftStepOpen {
            n: 2,
            text: "s".to_string(),
            note: None,
        }],
        goal_progress: None,
        parks_waiting: Vec::new(),
        denies: Vec::new(),
        zero_progress: false,
        outcome: None,
        generated_at: 2,
    };
    let v = serde_json::to_value(&report).unwrap();
    for key in ["goal_id", "goal_progress", "outcome"] {
        assert!(v.get(key).is_some_and(|x| x.is_null()), "key {key}");
    }
    assert!(v["steps_closed"][0].get("evidence").is_some_and(|x| x.is_null()));
    assert!(v["steps_open"][0].get("note").is_some_and(|x| x.is_null()));
    // And the round trip back parses.
    let back: ShiftReport = serde_json::from_value(v).unwrap();
    assert_eq!(back, report);
    // Reports stored by the first build (keys absent) still
    // deserialize — the store must not lose them.
    let legacy = serde_json::json!({
        "id": "srep_y", "bot_id": "bot_a", "run_id": "grun_y",
        "run_kind": "goal_runner", "goal_title": "t",
        "session_id": "botmsg_bot_a", "status": "stopped",
        "started_at": 1, "ended_at": 2, "turns": 1,
        "input_tokens": 3, "output_tokens": 4, "total_tokens": 7,
        "steps_closed": [], "steps_open": [], "parks_waiting": [],
        "denies": [], "zero_progress": false, "generated_at": 2
    });
    let parsed: ShiftReport = serde_json::from_value(legacy).unwrap();
    assert_eq!(parsed.goal_id, None);
    assert_eq!(parsed.outcome, None);
}

#[test]
fn record_list_get_and_purge_round_trip() {
    let home = temp_home("store");
    let goals_file = home.join("goals.json");
    let goal = set_goal_at(
        &goals_file,
        "bot_a",
        "Test goal",
        "",
        &["one".into()],
    )
    .unwrap();
    set_goal_at(&goals_file, "bot_b", "Other goal", "", &["x".into()]).unwrap();
    let run_a = goal_run("bot_a", &goal.id, "stopped", 1_000, 2_000, Some(vec![]));
    let mut run_b = goal_run("bot_b", "goal_b", "done", 1_000, 2_000, Some(vec![]));
    run_b.id = "grun_1000_b".to_string();
    record_goal_run_at(&home, &run_a);
    record_goal_run_at(&home, &run_b);
    // Regenerating the same run replaces, never duplicates.
    record_goal_run_at(&home, &run_a);

    let a_reports = list_for_bot_at(&home, "bot_a", 50);
    assert_eq!(a_reports.len(), 1);
    assert_eq!(a_reports[0].id, format!("srep_{}", run_a.id));
    assert_eq!(list_for_bot_at(&home, "bot_b", 50).len(), 1);
    assert!(get_at(&home, "bot_a", &a_reports[0].id).is_some());
    // A report id does not resolve under another bot.
    assert!(get_at(&home, "bot_b", &a_reports[0].id).is_none());

    assert_eq!(remove_for_bot_at(&home, "bot_a"), 1);
    assert!(list_for_bot_at(&home, "bot_a", 50).is_empty());
    assert_eq!(list_for_bot_at(&home, "bot_b", 50).len(), 1);
}
