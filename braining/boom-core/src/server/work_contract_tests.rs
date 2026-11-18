//! Tests for the work-contract gate: contract parsing, the
//! deterministic verifier's per-kind measurements, the repair /
//! escalation verdict policy, and the durable store round-trip.
//!
//! The verifier tests measure REAL things (files on disk, real
//! process exit codes) in temp workspaces — the gate's whole point
//! is that its outcomes come from measurement, so its tests do too.

use super::*;
use serde_json::json;

/// Home for tests that reach the broker: a command check is
/// classified + audited by the broker, and the audit lands in
/// `$BOOM_HOME/approval-decisions.jsonl` — resolved from the
/// process env at write time. Holding the shield env lock and
/// pointing BOOM_HOME at this test's own temp home keeps those
/// audit lines out of parallel suites that count their own
/// (the DM shield tests assert exact line counts).
struct BrokerTestHome {
    _guard: std::sync::MutexGuard<'static, ()>,
    _dir: tempfile::TempDir,
    prev: Option<std::ffi::OsString>,
}

impl BrokerTestHome {
    fn new() -> Self {
        let guard = crate::security::secret_shield::SHIELD_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let prev = std::env::var_os("BOOM_HOME");
        unsafe { std::env::set_var("BOOM_HOME", dir.path()) };
        Self {
            _guard: guard,
            _dir: dir,
            prev,
        }
    }
}

impl Drop for BrokerTestHome {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => unsafe { std::env::set_var("BOOM_HOME", v) },
            None => unsafe { std::env::remove_var("BOOM_HOME") },
        }
    }
}

fn draft(goal: &str) -> ContractDraft {
    ContractDraft {
        goal: goal.to_string(),
        inputs: Vec::new(),
        done_when: Vec::new(),
        result_fields: Vec::new(),
    }
}

fn contract_with(done_when: Vec<DoneCheck>, result_fields: Vec<String>) -> WorkContract {
    WorkContract {
        id: "wc_test_1".to_string(),
        dm_id: "dm_test_1".to_string(),
        from_bot_id: "bot_a".to_string(),
        from_bot_name: "A".to_string(),
        to_bot_id: "bot_b".to_string(),
        to_bot_name: "B".to_string(),
        goal: "do the thing".to_string(),
        inputs: Vec::new(),
        done_when,
        result_fields,
        status: ContractStatus::Open,
        repair_rounds_used: 0,
        attempts: Vec::new(),
        result: BTreeMap::new(),
        evidence: Vec::new(),
        closing_note: None,
        created_at: 1,
        updated_at: 1,
    }
}

fn attempt(round: u8, outcomes: Vec<CheckOutcome>) -> VerifyAttempt {
    let gaps = outcomes
        .iter()
        .filter(|o| !o.passed)
        .map(|o| format!("{} — {}", o.check, o.detail))
        .collect();
    VerifyAttempt {
        round,
        at: 1,
        submission_status: Some("done".to_string()),
        outcomes,
        gaps,
    }
}

fn outcome(passed: bool) -> CheckOutcome {
    CheckOutcome {
        check: "artifact_exists \"x.txt\"".to_string(),
        kind: "artifact_exists".to_string(),
        passed,
        detail: if passed { "ok" } else { "missing" }.to_string(),
    }
}

fn submission(status: &str, result: BTreeMap<String, Value>) -> WorkSubmission {
    WorkSubmission {
        status: status.to_string(),
        result,
        evidence: Vec::new(),
        note: None,
    }
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

#[test]
fn parse_full_contract() {
    let arg = json!({
        "goal": "Write the summary",
        "inputs": ["data/raw.csv"],
        "done_when": [
            {"type": "artifact_exists", "path": "out/summary.txt"},
            {"type": "command_exit_zero", "command": "test -s out/summary.txt"},
            {"type": "result_field", "field": "headline"}
        ],
        "result_fields": ["summary"]
    });
    let parsed = parse_contract_arg(&arg, "task text").unwrap();
    assert_eq!(parsed.goal, "Write the summary");
    assert_eq!(parsed.inputs, vec!["data/raw.csv".to_string()]);
    assert_eq!(parsed.done_when.len(), 3);
    assert_eq!(parsed.result_fields, vec!["summary".to_string()]);
}

#[test]
fn parse_goal_defaults_to_task_text() {
    let arg = json!({"done_when": [{"type": "artifact_exists", "path": "a.txt"}]});
    let parsed = parse_contract_arg(&arg, "  the real task  ").unwrap();
    assert_eq!(parsed.goal, "the real task");
}

#[test]
fn parse_rejects_unknown_check_type() {
    let arg = json!({"done_when": [{"type": "vibes_look_good", "path": "a.txt"}]});
    let err = parse_contract_arg(&arg, "task").unwrap_err();
    assert!(err.contains("unknown check type"), "err: {err}");
    assert!(err.contains("artifact_exists"), "names the real kinds: {err}");
}

#[test]
fn parse_rejects_contract_with_nothing_checkable() {
    let arg = json!({"goal": "do stuff"});
    let err = parse_contract_arg(&arg, "task").unwrap_err();
    assert!(err.contains("nothing machine-checkable"), "err: {err}");
}

#[test]
fn parse_rejects_oversized_and_malformed() {
    let many: Vec<Value> = (0..MAX_DONE_CHECKS + 1)
        .map(|i| json!({"type": "result_field", "field": format!("f{i}")}))
        .collect();
    let arg = json!({"done_when": many});
    assert!(parse_contract_arg(&arg, "task")
        .unwrap_err()
        .contains("max"));
    assert!(parse_contract_arg(&json!("nope"), "task").is_err());
    assert!(parse_contract_arg(&json!({"done_when": [{"type": "artifact_exists"}]}), "task")
        .unwrap_err()
        .contains("path"));
    assert!(parse_contract_arg(
        &json!({"done_when": [{"type": "command_exit_zero", "command": "  "}]}),
        "task"
    )
    .is_err());
}

#[test]
fn shield_scan_text_covers_all_sender_text() {
    let mut d = draft("goal text");
    d.inputs = vec!["input note".to_string()];
    d.done_when = vec![DoneCheck::CommandExitZero {
        command: "run-me".to_string(),
    }];
    d.result_fields = vec!["fieldname".to_string()];
    let scan = d.shield_scan_text();
    for needle in ["goal text", "input note", "run-me", "fieldname"] {
        assert!(scan.contains(needle), "scan text misses {needle}: {scan}");
    }
}

// ---------------------------------------------------------------------------
// Effective checks + verdict policy
// ---------------------------------------------------------------------------

#[test]
fn effective_checks_merge_schema_fields_without_duplicates() {
    let c = contract_with(
        vec![DoneCheck::ResultField {
            field: "summary".to_string(),
        }],
        vec!["summary".to_string(), "count".to_string()],
    );
    let checks = c.effective_checks();
    assert_eq!(checks.len(), 2);
    assert!(checks.iter().any(|k| matches!(k, DoneCheck::ResultField { field } if field == "count")));
}

#[test]
fn verdict_verified_only_when_everything_passed() {
    let att = attempt(0, vec![outcome(true), outcome(true)]);
    let sub = submission("done", BTreeMap::new());
    assert_eq!(decide(&att, Some(&sub)), Verdict::Verified);
}

#[test]
fn verdict_repairs_then_escalates_at_the_cap() {
    let sub = submission("done", BTreeMap::new());
    // Initial attempt fails → repair, gaps carried verbatim.
    let att0 = attempt(0, vec![outcome(false)]);
    match decide(&att0, Some(&sub)) {
        Verdict::Repair(gaps) => {
            assert_eq!(gaps.len(), 1);
            assert!(gaps[0].contains("artifact_exists"), "gap: {}", gaps[0]);
        }
        other => panic!("expected Repair, got {other:?}"),
    }
    // First repair fails → one more repair.
    let att1 = attempt(1, vec![outcome(false)]);
    assert!(matches!(decide(&att1, Some(&sub)), Verdict::Repair(_)));
    // Second repair fails → escalate, contract NOT done.
    let att2 = attempt(2, vec![outcome(false)]);
    match decide(&att2, Some(&sub)) {
        Verdict::Escalate(reason) => {
            assert!(reason.contains("after 2 repair rounds"), "reason: {reason}");
        }
        other => panic!("expected Escalate, got {other:?}"),
    }
}

#[test]
fn verdict_cannot_complete_escalates_immediately_with_reason() {
    let mut sub = submission("cannot_complete", BTreeMap::new());
    sub.note = Some("the data source is gone".to_string());
    let att = attempt(0, vec![outcome(true)]);
    match decide(&att, Some(&sub)) {
        Verdict::Escalate(reason) => {
            assert!(reason.contains("cannot complete"), "reason: {reason}");
            assert!(reason.contains("data source is gone"), "reason: {reason}");
        }
        other => panic!("expected Escalate, got {other:?}"),
    }
}

#[test]
fn verdict_no_submission_is_a_repair_gap_not_a_pass() {
    // A turn that ended with no outcomes measured and no
    // submission must never read as verified.
    let att = VerifyAttempt {
        round: 0,
        at: 1,
        submission_status: None,
        outcomes: Vec::new(),
        gaps: vec!["no work_submit submission was recorded".to_string()],
    };
    assert!(matches!(decide(&att, None), Verdict::Repair(_)));
}

// ---------------------------------------------------------------------------
// Verifier measurements: artifacts + result fields
// ---------------------------------------------------------------------------

#[test]
fn artifact_check_measures_the_real_file() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();

    // Missing file fails, naming the absence.
    let out = check_artifact(ws, "out/report.txt");
    assert!(!out.passed);
    assert!(out.detail.contains("does not exist"), "detail: {}", out.detail);

    // Empty file fails — existence alone is not evidence of work.
    std::fs::create_dir_all(ws.join("out")).unwrap();
    std::fs::write(ws.join("out/report.txt"), "").unwrap();
    let out = check_artifact(ws, "out/report.txt");
    assert!(!out.passed);
    assert!(out.detail.contains("empty"), "detail: {}", out.detail);

    // Non-empty file passes with its measured size.
    std::fs::write(ws.join("out/report.txt"), "real content").unwrap();
    let out = check_artifact(ws, "out/report.txt");
    assert!(out.passed, "detail: {}", out.detail);
    assert!(out.detail.contains("12 bytes"), "detail: {}", out.detail);

    // A directory is not an artifact.
    let out = check_artifact(ws, "out");
    assert!(!out.passed);
    assert!(out.detail.contains("not a file"), "detail: {}", out.detail);
}

#[test]
fn artifact_check_refuses_paths_outside_the_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, "not yours").unwrap();

    // ../ escape to a real sibling file: refused, not measured.
    let out = check_artifact(&ws, "../outside.txt");
    assert!(!out.passed);
    assert!(
        out.detail.contains("outside your workspace"),
        "detail: {}",
        out.detail
    );

    // Absolute path outside the workspace: refused the same way.
    let out = check_artifact(&ws, outside.to_str().unwrap());
    assert!(!out.passed);
}

#[cfg(unix)]
#[test]
fn artifact_check_refuses_symlink_escape() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let outside = dir.path().join("secret.txt");
    std::fs::write(&outside, "x").unwrap();
    std::os::unix::fs::symlink(&outside, ws.join("link.txt")).unwrap();
    let out = check_artifact(&ws, "link.txt");
    assert!(!out.passed, "symlink escape must fail: {}", out.detail);
}

#[test]
fn result_field_check_reads_the_submission() {
    let mut result = BTreeMap::new();
    result.insert("summary".to_string(), json!("all done"));
    result.insert("blank".to_string(), json!("   "));
    let sub = submission("done", result);

    assert!(check_result_field(Some(&sub), "summary").passed);
    let missing = check_result_field(Some(&sub), "count");
    assert!(!missing.passed);
    assert!(missing.detail.contains("missing"), "detail: {}", missing.detail);
    let blank = check_result_field(Some(&sub), "blank");
    assert!(!blank.passed);
    assert!(blank.detail.contains("empty"), "detail: {}", blank.detail);
    assert!(!check_result_field(None, "summary").passed);
}

// ---------------------------------------------------------------------------
// Verifier measurements: command checks (real processes)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn command_check_measures_the_real_exit_code() {
    let _broker_home = BrokerTestHome::new();
    let dir = tempfile::tempdir().unwrap();
    let contract = contract_with(Vec::new(), Vec::new());
    let ident = VerifyIdentity {
        bot_id: "bot_b".to_string(),
        session_id: "botmsg_dm_bot_b".to_string(),
    };
    // `true` exits 0 on every platform Boom ships on.
    let out = run_check_command(&contract, "true", dir.path(), &ident, 0).await;
    assert!(out.passed, "detail: {}", out.detail);
    assert!(out.detail.contains("exit code 0"), "detail: {}", out.detail);
    // `false` exits 1 — the gate must report the measured code.
    let out = run_check_command(&contract, "false", dir.path(), &ident, 0).await;
    assert!(!out.passed);
    assert!(out.detail.contains("exit code 1"), "detail: {}", out.detail);
}

#[tokio::test]
async fn command_check_runs_inside_the_workspace_jail() {
    let _broker_home = BrokerTestHome::new();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("proof.txt"), "here").unwrap();
    let contract = contract_with(Vec::new(), Vec::new());
    let ident = VerifyIdentity {
        bot_id: "bot_b".to_string(),
        session_id: "botmsg_dm_bot_b".to_string(),
    };
    // The file exists relative to the workspace cwd: passes only
    // if the command really ran with the workspace as its jail.
    let out = run_check_command(
        &contract,
        "test -s proof.txt",
        dir.path(),
        &ident,
        0,
    )
    .await;
    assert!(out.passed, "detail: {}", out.detail);
    let out = run_check_command(
        &contract,
        "test -s absent.txt",
        dir.path(),
        &ident,
        0,
    )
    .await;
    assert!(!out.passed);
}

// ---------------------------------------------------------------------------
// Full verification pass + store round-trip (BOOM_HOME-scoped)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn verify_attempt_measures_all_kinds_and_store_round_trips() {
    // BOOM_HOME-scoped (store + machine workspace + the broker
    // audit of the command check): the guard holds the shield env
    // lock and restores the previous BOOM_HOME on drop.
    let _broker_home = BrokerTestHome::new();

    let run = async {
        // Store: create → attempt → close, all durable.
        let d = ContractDraft {
            goal: "write the proof file".to_string(),
            inputs: Vec::new(),
            done_when: vec![
                DoneCheck::ArtifactExists {
                    path: "proof.txt".to_string(),
                },
                DoneCheck::CommandExitZero {
                    command: "test -s proof.txt".to_string(),
                },
            ],
            result_fields: vec!["summary".to_string()],
        };
        let contract = create_contract("dm_x", "bot_a", "A", "bot_b", "B", &d).unwrap();
        assert_eq!(contract.status, ContractStatus::Open);
        assert_eq!(get_contract(&contract.id).unwrap().dm_id, "dm_x");

        let ident = VerifyIdentity {
            bot_id: "bot_b".to_string(),
            session_id: "botmsg_dm_bot_b".to_string(),
        };
        let ws = crate::tools::fs::machine_workspace("bot_b");
        std::fs::create_dir_all(&ws).unwrap();

        // Attempt with a CLAIM but no file: every check must fail
        // on measurement — the model's word counts for nothing.
        let mut result = BTreeMap::new();
        result.insert("summary".to_string(), json!("done, trust me"));
        let sub = submission("done", result);
        let att = verify_attempt(&contract, Some(&sub), 0, &ident).await;
        assert_eq!(att.outcomes.len(), 3);
        assert!(!att.all_passed());
        let artifact = &att.outcomes[0];
        assert!(!artifact.passed && artifact.detail.contains("does not exist"));
        assert!(matches!(decide(&att, Some(&sub)), Verdict::Repair(_)));
        record_attempt(&contract.id, att);
        let stored = get_contract(&contract.id).unwrap();
        assert_eq!(stored.attempts.len(), 1);
        assert_eq!(stored.repair_rounds_used, 0);

        // Now the file really exists: the same gate passes, and
        // the verified close carries the result.
        std::fs::write(ws.join("proof.txt"), "real proof").unwrap();
        let att = verify_attempt(&contract, Some(&sub), 1, &ident).await;
        assert!(att.all_passed(), "attempt: {att:?}");
        assert_eq!(decide(&att, Some(&sub)), Verdict::Verified);
        record_attempt(&contract.id, att);
        close_verified(&contract.id, sub.result.clone(), vec!["proof.txt".to_string()]);
        let stored = get_contract(&contract.id).unwrap();
        assert_eq!(stored.status, ContractStatus::Verified);
        assert_eq!(stored.attempts.len(), 2);
        let rendered = render_verified_result(&stored, &stored.attempts[1].clone());
        assert!(rendered.contains("VERIFIED"), "rendered: {rendered}");
        assert!(rendered.contains("summary"), "rendered: {rendered}");
    };
    run.await;
}

// ---------------------------------------------------------------------------
// Procedure frame + rendering
// ---------------------------------------------------------------------------

#[test]
fn procedure_frame_is_fixed_and_names_the_gate() {
    let c = contract_with(
        vec![DoneCheck::ArtifactExists {
            path: "proof.txt".to_string(),
        }],
        vec!["summary".to_string()],
    );
    let block = contract_prompt_block(&c);
    assert!(block.contains("WORK CONTRACT wc_test_1"));
    assert!(block.contains("artifact_exists \"proof.txt\""));
    assert!(block.contains("result_field \"summary\""));
    assert!(block.contains("work_submit"), "names the submission tool");
    assert!(block.contains("NOT a submission"), "free text is not a submission");
    assert!(block.contains("cannot_complete"), "honest exit is named");
}

#[test]
fn repair_block_carries_the_exact_gaps() {
    let c = contract_with(Vec::new(), Vec::new());
    let att = attempt(0, vec![outcome(false)]);
    let block = repair_prompt_block(&c, &att);
    assert!(block.contains("FAILED machine verification"));
    assert!(block.contains("artifact_exists \"x.txt\" — missing"));
    assert!(block.contains("repair round 1 of 2"));
}

#[test]
fn escalation_render_states_not_completed() {
    let c = contract_with(Vec::new(), Vec::new());
    let att = attempt(2, vec![outcome(false)]);
    let text = render_escalation(&c, &att, "verification still failing after 2 repair rounds");
    assert!(text.contains("NOT COMPLETED"));
    assert!(text.contains("does NOT count as done"));
    assert!(text.contains("[FAIL]"));
}
