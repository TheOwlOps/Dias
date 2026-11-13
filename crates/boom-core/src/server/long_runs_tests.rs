use super::*;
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
            },
            PlanStep {
                text: "verify sizes".to_string(),
                status: "blocked".to_string(),
                error: Some("turn ended before this step ran".to_string()),
            },
            PlanStep {
                text: "publish".to_string(),
                status: "failed".to_string(),
                error: Some("disk full".to_string()),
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
