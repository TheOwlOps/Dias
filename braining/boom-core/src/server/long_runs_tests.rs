use super::*;
use crate::server::routes::bots::BotTurnOutcome;
use crate::tools::plan::PlanStep;

fn temp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "boom-long-runs-test-{}-{}",
        std::process::id(),
        tag
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_record(status: &str) -> LongRun {
    LongRun {
        id: "lrun_1".to_string(),
        bot_id: "bot_a".to_string(),
        session_id: "botmsg_bot_a".to_string(),
        task: "Reorganize the downloads folder".to_string(),
        budget_mins: 90,
        status: status.to_string(),
        started_at: 100,
        ended_at: None,
        report: None,
        blocked_on_challenge: false,
        elapsed_work_secs: 0,
        resume_count: 0,
        auto_resume: true,
    }
}

#[test]
fn budget_clamps_to_the_supported_band() {
    assert_eq!(clamp_budget_mins(10), MIN_BUDGET_MINS);
    assert_eq!(clamp_budget_mins(60), 60);
    assert_eq!(clamp_budget_mins(90), 90);
    assert_eq!(clamp_budget_mins(120), 120);
    assert_eq!(clamp_budget_mins(600), MAX_BUDGET_MINS);
}

#[test]
fn budget_override_scales_steps_and_watchdog() {
    let o = budget_override(90);
    assert_eq!(o.max_turns, Some(270));
    assert_eq!(o.watchdog_total_secs, Some(90 * 60));
    let o = budget_override(60);
    assert_eq!(o.max_turns, Some(180));
    assert_eq!(o.watchdog_total_secs, Some(3_600));
}

#[test]
fn store_roundtrip_and_running_lookup() {
    let home = temp_home("store");
    let mut store = LongRunStore::default();
    store.runs.push(run_record("done"));
    let mut live = run_record("running");
    live.id = "lrun_2".to_string();
    store.runs.push(live);
    save_store_at(&home, &store).unwrap();
    let loaded = load_store_at(&home);
    assert_eq!(loaded.runs.len(), 2);
    assert_eq!(loaded.running_for_bot("bot_a").unwrap().id, "lrun_2");
    assert!(loaded.running_for_bot("bot_b").is_none());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn reconcile_marks_running_interrupted_with_report() {
    let home = temp_home("reconcile");
    let mut store = LongRunStore::default();
    store.runs.push(run_record("running"));
    store.runs.push(run_record("done"));
    save_store_at(&home, &store).unwrap();
    assert!(reconcile_at(&home));
    let loaded = load_store_at(&home);
    let interrupted = &loaded.runs[0];
    assert_eq!(interrupted.status, "interrupted");
    assert!(interrupted.ended_at.is_some());
    assert!(interrupted
        .report
        .as_deref()
        .unwrap_or("")
        .contains("did not resume"));
    assert_eq!(loaded.runs[1].status, "done");
    assert!(!reconcile_at(&home));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn report_is_built_from_the_settled_plan() {
    let run = run_record("done");
    let plan = SessionPlan {
        steps: vec![
            PlanStep {
                text: "sort files".to_string(),
                status: "done".to_string(),
                error: None,
                turn_id: None,
            },
            PlanStep {
                text: "verify sizes".to_string(),
                status: "blocked".to_string(),
                error: Some("turn ended before this step ran".to_string()),
                turn_id: None,
            },
            PlanStep {
                text: "publish".to_string(),
                status: "failed".to_string(),
                error: Some("disk full".to_string()),
                turn_id: None,
            },
        ],
        updated_at: 2,
    };
    let report = build_report(&run, "done", Some("All sorted."), Some(&plan));
    assert!(report.contains("Plan: 1/3 steps done"), "report: {report}");
    assert!(report.contains("1. [done] sort files"));
    assert!(report.contains("2. [blocked] verify sizes — turn ended before this step ran"));
    assert!(report.contains("3. [FAILED] publish — disk full"));
    assert!(report.contains("All sorted."));
    // No plan at all: the report says so instead of inventing one.
    let report = build_report(&run, "failed", None, None);
    assert!(report.contains("no plan was published"));
}

#[test]
fn prompt_frames_the_assignment() {
    let prompt = long_run_prompt("Clean the inbox", 75);
    assert!(prompt.contains("Clean the inbox"));
    assert!(prompt.contains("75 minutes"));
    assert!(prompt.contains("update_plan"));
    assert!(prompt.contains("payment approval"));
}

// Serialize the BOOM_HOME-touching race test (the env var is
// process-wide; finish_run resolves the store through it, exactly
// as production calls it).
static RACE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn concurrent_finish_never_loses_completions() {
    // Store-race repro (audit V7): long_runs.json is mutated by
    // unlocked load→mutate→save in finish_run, invoked from each
    // run's own task when its turn ends. Two bots' runs finishing
    // in the same moment load the same snapshot — the last save
    // leaves the other run reading "running" until the next boot
    // reconcile. Distinct run/bot ids per writer.
    let _g = RACE_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = temp_home("race");
    let mut store = LongRunStore::default();
    for i in 0..16 {
        store.runs.push(LongRun {
            id: format!("lrun_race_{i}"),
            bot_id: format!("bot_race_{i}"),
            session_id: format!("botmsg_bot_race_{i}"),
            task: format!("task{i}alpha unique{i}bravo"),
            budget_mins: 90,
            status: "running".to_string(),
            started_at: 100,
            ended_at: None,
            report: None,
            blocked_on_challenge: false,
            elapsed_work_secs: 0,
            resume_count: 0,
            auto_resume: true,
        });
    }
    save_store_at(&home, &store).unwrap();
    let prev = std::env::var("BOOM_HOME").ok();
    unsafe { std::env::set_var("BOOM_HOME", &home) };
    std::thread::scope(|scope| {
        for i in 0..16 {
            scope.spawn(move || {
                finish_run(
                    &format!("lrun_race_{i}"),
                    Err(BotTurnError::NotConfigured),
                    false,
                    None,
                    false,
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
        assert!(run.report.is_some(), "run {} must keep its report", run.id);
    }
    let _ = std::fs::remove_dir_all(&home);
}

fn ok_outcome(reply: &str) -> Result<BotTurnOutcome, BotTurnError> {
    Ok(BotTurnOutcome {
        reply: reply.to_string(),
        watchdog_cut: None,
        failure: None,
    })
}

#[test]
fn verdict_marks_a_challenge_blocked_run_stopped_not_done() {
    // Clean turn + challenge still standing: stopped + marker.
    let (status, _msg, blocked) = long_run_verdict(&ok_outcome("stuck at the check"), false, true);
    assert_eq!(status, "stopped");
    assert!(blocked);
    // Clean turn, no challenge: done, no marker (regression).
    let (status, _msg, blocked) = long_run_verdict(&ok_outcome("all finished"), false, false);
    assert_eq!(status, "done");
    assert!(!blocked);
    // A budget cancel outranks the challenge reading.
    let cancelled = Ok(BotTurnOutcome {
        reply: "partial".to_string(),
        watchdog_cut: None,
        failure: Some("cancelled".to_string()),
    });
    let (status, _msg, blocked) = long_run_verdict(&cancelled, true, true);
    assert_eq!(status, "budget_exhausted");
    assert!(!blocked);
    // A real failure outranks it too.
    let failed = Ok(BotTurnOutcome {
        reply: "x".to_string(),
        watchdog_cut: None,
        failure: Some("provider down".to_string()),
    });
    let (status, _msg, blocked) = long_run_verdict(&failed, false, true);
    assert_eq!(status, "failed");
    assert!(!blocked);
}

#[tokio::test]
async fn budget_deadline_counts_only_unparked_time() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    // Never parked: a 60ms budget lands at ~60ms.
    let t0 = Instant::now();
    budget_deadline(Duration::from_millis(60), Duration::from_millis(10), || false).await;
    let plain = t0.elapsed();
    assert!(plain >= Duration::from_millis(60), "elapsed: {plain:?}");
    assert!(plain < Duration::from_millis(400), "elapsed: {plain:?}");
    // Parked for the first ~120ms: the same budget must take
    // roughly 120ms longer — parked time is not working time.
    let parked = std::sync::Arc::new(AtomicBool::new(true));
    let flipper = {
        let parked = parked.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            parked.store(false, Ordering::SeqCst);
        })
    };
    let t0 = Instant::now();
    budget_deadline(Duration::from_millis(60), Duration::from_millis(10), || {
        parked.load(Ordering::SeqCst)
    })
    .await;
    let with_park = t0.elapsed();
    flipper.abort();
    assert!(
        with_park >= Duration::from_millis(170),
        "parked time leaked into the budget: {with_park:?}"
    );
}

#[test]
fn legacy_long_runs_json_loads_with_auto_resume_defaults() {
    let home = temp_home("legacy-json");
    let raw = r#"{
        "runs": [{
            "id": "lrun_old",
            "bot_id": "bot_a",
            "session_id": "botmsg_bot_a",
            "task": "Old task",
            "budget_mins": 60,
            "status": "running",
            "started_at": 100
        }]
    }"#;
    std::fs::write(home.join("long_runs.json"), raw).unwrap();
    let loaded = load_store_at(&home);
    assert_eq!(loaded.runs.len(), 1);
    let r = &loaded.runs[0];
    assert_eq!(r.elapsed_work_secs, 0);
    assert_eq!(r.resume_count, 0);
    assert!(r.auto_resume);
    assert_eq!(r.remaining_budget_secs(), 3600);
    assert!(r.can_auto_resume());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn reconcile_for_resume_splits_eligible_and_exhausted_runs() {
    let home = temp_home("reconcile-resume");
    let mut store = LongRunStore::default();

    let mut eligible = run_record("running");
    eligible.id = "lrun_ok".into();
    eligible.elapsed_work_secs = 600; // 10 mins used of 90

    let mut over_cap = run_record("running");
    over_cap.id = "lrun_cap".into();
    over_cap.resume_count = MAX_RESUMES;

    let mut out_of_budget = run_record("running");
    out_of_budget.id = "lrun_budget".into();
    out_of_budget.budget_mins = 60;
    out_of_budget.elapsed_work_secs = 3570; // 30s left (< MIN_RESUME_BUDGET_SECS)

    let mut disabled = run_record("running");
    disabled.id = "lrun_off".into();
    disabled.auto_resume = false;

    store.runs.extend([eligible, over_cap, out_of_budget, disabled]);
    save_store_at(&home, &store).unwrap();

    let (to_resume, interrupted) = reconcile_for_resume_at(&home);
    assert_eq!(to_resume.len(), 1);
    assert_eq!(to_resume[0].id, "lrun_ok");
    assert_eq!(to_resume[0].status, "pending_resume");
    assert_eq!(interrupted.len(), 3);

    let reloaded = load_store_at(&home);
    assert_eq!(reloaded.runs[0].status, "pending_resume");
    assert_eq!(reloaded.runs[1].status, "interrupted");
    assert!(reloaded.runs[1].report.as_deref().unwrap_or("").contains("maximum automatic resume limit"));
    assert_eq!(reloaded.runs[2].status, "interrupted");
    assert!(reloaded.runs[2].report.as_deref().unwrap_or("").contains("budget was exhausted"));
    assert_eq!(reloaded.runs[3].status, "interrupted");
    assert!(reloaded.runs[3].report.as_deref().unwrap_or("").contains("auto-resume was disabled"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn checkpoint_elapsed_advances_monotonically_and_resume_prompt_includes_plan() {
    let home = temp_home("checkpoint");
    let mut store = LongRunStore::default();
    let mut r = run_record("running");
    r.id = "lrun_cp".into();
    store.runs.push(r);
    save_store_at(&home, &store).unwrap();

    checkpoint_elapsed_at(&home, "lrun_cp", 300);
    checkpoint_elapsed_at(&home, "lrun_cp", 120); // stale write ignored
    let loaded = load_store_at(&home);
    assert_eq!(loaded.runs[0].elapsed_work_secs, 300);
    assert_eq!(loaded.runs[0].remaining_budget_secs(), 90 * 60 - 300);

    let mut resumed = loaded.runs[0].clone();
    resumed.resume_count = 1;
    let plan = SessionPlan {
        steps: vec![
            PlanStep {
                text: "Fetch dataset".into(),
                status: "done".into(),
                error: None,
                turn_id: None,
            },
            PlanStep {
                text: "Generate summary report".into(),
                status: "in_progress".into(),
                error: None,
                turn_id: None,
            },
        ],
        updated_at: 10,
    };
    let prompt = long_run_resume_prompt(&resumed, Some(&plan));
    assert!(prompt.contains("resume #1/3"), "prompt={prompt}");
    assert!(prompt.contains("85 minutes"), "prompt={prompt}");
    assert!(prompt.contains("1. [done] Fetch dataset"), "prompt={prompt}");
    assert!(prompt.contains("2. [in_progress] Generate summary report"), "prompt={prompt}");
    assert!(prompt.contains("do NOT repeat completed steps"), "prompt={prompt}");
    let _ = std::fs::remove_dir_all(&home);
}
