//! Tests for the plan store + update_plan tool.
use super::*;
use serde_json::json;

fn tmp_plan_path(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("boom-plan-test-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("plans.json")
}

#[test]
fn update_plan_description_points_at_the_diagram_convention() {
    // Q2: the plan tool's own description carries the pointer to the
    // turn policy's process-diagram convention (3+ steps, order or
    // branching matters, checklist stays the default).
    let desc = UpdatePlan.description();
    assert!(desc.contains("```mermaid"), "{desc}");
    assert!(desc.contains("3+ steps"), "{desc}");
    assert!(desc.contains("checklist alone already makes the flow obvious"), "{desc}");
}

#[test]
fn normalize_steps_validates_and_coerces() {
    let steps = normalize_steps(&json!([
        {"text": "  Research options ", "status": "in_progress"},
        {"text": "Write the code", "status": "bogus"},
        {"text": "Ship it", "status": "done"},
    ]))
    .unwrap();
    assert_eq!(steps.len(), 3);
    assert_eq!(steps[0].text, "Research options");
    assert_eq!(steps[0].status, "in_progress");
    assert_eq!(steps[1].status, "pending"); // unknown coerces
    assert_eq!(steps[2].status, "done");
    assert!(normalize_steps(&json!([])).is_err());
    assert!(normalize_steps(&json!([{"status": "pending"}])).is_err());
    assert!(normalize_steps(&json!("nope")).is_err());
    let too_many: Vec<Value> = (0..21).map(|i| json!({"text": format!("s{i}"), "status": "pending"})).collect();
    assert!(normalize_steps(&Value::Array(too_many)).is_err());
}

#[test]
fn save_and_load_roundtrip_per_session() {
    let path = tmp_plan_path("roundtrip");
    let steps = normalize_steps(&json!([{"text": "One", "status": "done"}])).unwrap();
    save_plan_at(&path, "sess-a", steps).unwrap();
    let loaded = load_plan_at(&path, "sess-a").expect("plan saved");
    assert_eq!(loaded.steps.len(), 1);
    assert_eq!(loaded.steps[0].text, "One");
    assert!(load_plan_at(&path, "sess-b").is_none());
    // Replacing: a second save for the same session wins.
    let steps2 = normalize_steps(&json!([
        {"text": "One", "status": "done"},
        {"text": "Two", "status": "in_progress"},
    ]))
    .unwrap();
    save_plan_at(&path, "sess-a", steps2).unwrap();
    assert_eq!(load_plan_at(&path, "sess-a").unwrap().steps.len(), 2);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn normalize_steps_accepts_blocked() {
    let steps = normalize_steps(&json!([
        {"text": "Wait for API key", "status": "blocked"},
    ]))
    .unwrap();
    assert_eq!(steps[0].status, "blocked");
}

fn plan_of(raw: &[(&str, &str)]) -> SessionPlan {
    SessionPlan {
        steps: raw
            .iter()
            .map(|(text, status)| PlanStep {
                text: text.to_string(),
                status: status.to_string(),
                error: None,
                turn_id: None,
            })
            .collect(),
        updated_at: 0,
    }
}

#[test]
fn open_steps_excludes_done_and_blocked() {
    let plan = plan_of(&[
        ("finished", "done"),
        ("doing", "in_progress"),
        ("waiting", "pending"),
        ("stuck", "blocked"),
    ]);
    // The gate confronts only actionable steps…
    let open = open_steps(&plan);
    assert_eq!(open.len(), 2);
    assert!(open.iter().all(|s| s.status == "pending" || s.status == "in_progress"));
    // …while the broad unfinished view still includes blocked steps.
    let unfinished = unfinished_steps(&plan);
    assert_eq!(unfinished.len(), 3);
    assert!(unfinished.iter().any(|s| s.status == "blocked"));
    assert!(unfinished.iter().all(|s| s.status != "done"));
}

#[test]
fn open_plan_block_none_without_plan_or_when_all_done() {
    let path = tmp_plan_path("block-none");
    assert!(open_plan_block_at(&path, "ghost").is_none());
    let steps = normalize_steps(&json!([
        {"text": "One", "status": "done"},
        {"text": "Two", "status": "done"},
    ]))
    .unwrap();
    save_plan_at(&path, "sess-done", steps).unwrap();
    assert!(open_plan_block_at(&path, "sess-done").is_none());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn open_plan_block_lists_only_unfinished_with_done_count() {
    let path = tmp_plan_path("block-open");
    let steps = normalize_steps(&json!([
        {"text": "DONE_STEP_XYZ", "status": "done"},
        {"text": "DOING_STEP_ABC", "status": "in_progress"},
        {"text": "STUCK_STEP_QWE", "status": "blocked"},
        {"text": "TODO_STEP_RTY", "status": "pending"},
    ]))
    .unwrap();
    save_plan_at(&path, "sess-open", steps).unwrap();
    let block = open_plan_block_at(&path, "sess-open").expect("block for open plan");
    assert!(block.contains("## Kế hoạch đang mở của phiên này"), "block: {block}");
    assert!(block.contains("- [in_progress] DOING_STEP_ABC"));
    assert!(block.contains("- [pending] TODO_STEP_RTY"));
    // Blocked steps are NOT open work: never re-injected as such.
    assert!(!block.contains("STUCK_STEP_QWE"), "block: {block}");
    // Done steps are a count, not a line.
    assert!(!block.contains("DONE_STEP_XYZ"), "block: {block}");
    assert!(block.contains("(1/4 bước đã xong)"), "block: {block}");
    // Prompt-prefix form: the history block's separator convention.
    assert!(block.ends_with("\n---\n\n"), "block: {block:?}");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn open_plan_block_none_when_only_blocked_steps_unfinished() {
    let path = tmp_plan_path("block-blocked-only");
    let steps = normalize_steps(&json!([
        {"text": "One", "status": "done"},
        {"text": "Stuck", "status": "blocked"},
    ]))
    .unwrap();
    save_plan_at(&path, "sess-blocked-only", steps).unwrap();
    // Nothing actionable is open, so there is nothing to re-inject.
    assert!(open_plan_block_at(&path, "sess-blocked-only").is_none());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn open_plan_block_respects_char_cap() {
    let path = tmp_plan_path("block-cap");
    // 20 steps at the 200-char step cap: the block must stop adding
    // lines instead of blowing past its ~1200-char budget.
    let raw: Vec<Value> = (0..20)
        .map(|i| json!({"text": format!("step-{i}-{}", "x".repeat(180)), "status": "pending"}))
        .collect();
    let steps = normalize_steps(&Value::Array(raw)).unwrap();
    save_plan_at(&path, "sess-cap", steps).unwrap();
    let block = open_plan_block_at(&path, "sess-cap").expect("block");
    assert!(
        block.chars().count() <= 1200 + 16,
        "block too long: {} chars",
        block.chars().count()
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn plan_gate_note_lists_open_steps_verbatim() {
    let path = tmp_plan_path("gate-note");
    let steps = normalize_steps(&json!([
        {"text": "DONE_STEP_XYZ", "status": "done"},
        {"text": "DOING_STEP_ABC", "status": "in_progress"},
        {"text": "TODO_STEP_RTY", "status": "pending"},
    ]))
    .unwrap();
    save_plan_at(&path, "sess-gate", steps).unwrap();
    let note = plan_gate_note_at(&path, "sess-gate").expect("note for open plan");
    assert!(note.contains("- [in_progress] DOING_STEP_ABC"), "note: {note}");
    assert!(note.contains("- [pending] TODO_STEP_RTY"), "note: {note}");
    assert!(!note.contains("DONE_STEP_XYZ"), "note: {note}");
    // Both sanctioned paths are spelled out.
    assert!(note.contains("keep working NOW"), "note: {note}");
    assert!(note.contains("MUST name each unfinished step"), "note: {note}");
    assert!(note.contains("\"blocked\""), "note: {note}");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn plan_gate_note_none_when_nothing_actionable() {
    let path = tmp_plan_path("gate-none");
    assert!(plan_gate_note_at(&path, "ghost").is_none());
    // All done → silent.
    let steps = normalize_steps(&json!([{"text": "One", "status": "done"}])).unwrap();
    save_plan_at(&path, "sess-done", steps).unwrap();
    assert!(plan_gate_note_at(&path, "sess-done").is_none());
    // Only blocked steps unfinished → already disclosed; silent.
    let steps = normalize_steps(&json!([
        {"text": "One", "status": "done"},
        {"text": "Stuck", "status": "blocked"},
    ]))
    .unwrap();
    save_plan_at(&path, "sess-blocked", steps).unwrap();
    assert!(plan_gate_note_at(&path, "sess-blocked").is_none());
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn tool_refuses_outside_a_turn_context() {
    let tool = UpdatePlan;
    let err = tool
        .execute(json!({"steps": [{"text": "x", "status": "pending"}]}))
        .await
        .unwrap_err();
    assert!(format!("{err}").contains("only available"), "err: {err}");
}

#[tokio::test]
async fn tool_saves_and_streams_the_plan() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<TurnPhase>();
    let ctx = PlanContext {
        session_id: format!("plan-test-{}", std::process::id()),
        progress: Some(tx),
    };
    let out = PLAN_CONTEXT
        .scope(ctx, async {
            UpdatePlan
                .execute(json!({"steps": [
                    {"text": "Step one", "status": "in_progress"},
                    {"text": "Step two", "status": "pending"}
                ]}))
                .await
        })
        .await
        .unwrap();
    assert_eq!(out["saved"], json!(true));
    assert_eq!(out["steps"], json!(2));
    let phase = rx.try_recv().expect("a plan phase was emitted");
    assert_eq!(phase.phase, "plan");
    let steps: Vec<PlanStep> = serde_json::from_str(phase.detail.as_deref().unwrap()).unwrap();
    assert_eq!(steps[0].text, "Step one");
    assert_eq!(steps[1].status, "pending");
}

// -- per-step error ---------------------------------------------------

#[test]
fn normalize_steps_roundtrips_error() {
    let steps = normalize_steps(&json!([
        {"text": "Wait for API key", "status": "blocked", "error": "  missing API key  "},
        {"text": "Write the code", "status": "pending"},
        {"text": "Blank reason", "status": "blocked", "error": "   "},
    ]))
    .unwrap();
    // Trimmed and kept on the step that carries one…
    assert_eq!(steps[0].error.as_deref(), Some("missing API key"));
    // …absent elsewhere (a blank reason counts as absent).
    assert_eq!(steps[1].error, None);
    assert_eq!(steps[2].error, None);
}

#[test]
fn step_without_error_serializes_like_the_old_shape() {
    let step = PlanStep {
        text: "One".to_string(),
        status: "done".to_string(),
        error: None,
        turn_id: None,
    };
    // Byte-identical to the pre-`error` shape: no `error` key at all.
    assert_eq!(
        serde_json::to_string(&step).unwrap(),
        r#"{"text":"One","status":"done"}"#
    );
    let with_error = PlanStep {
        text: "Stuck".to_string(),
        status: "blocked".to_string(),
        error: Some("no key".to_string()),
        turn_id: None,
    };
    assert_eq!(
        serde_json::to_string(&with_error).unwrap(),
        r#"{"text":"Stuck","status":"blocked","error":"no key"}"#
    );
}

#[test]
fn old_shape_plans_json_still_loads() {
    let path = tmp_plan_path("old-shape");
    // A plans.json written before the `error` field existed.
    std::fs::write(
        &path,
        r#"{"sess-old": {"steps": [{"text": "One", "status": "done"}, {"text": "Two", "status": "blocked"}], "updated_at": 5}}"#,
    )
    .unwrap();
    let loaded = load_plan_at(&path, "sess-old").expect("old plan loads");
    assert_eq!(loaded.steps.len(), 2);
    assert_eq!(loaded.steps[0].error, None);
    assert_eq!(loaded.steps[1].error, None);
    assert_eq!(loaded.updated_at, 5);
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn tool_roundtrips_step_error() {
    let ctx = PlanContext {
        session_id: format!("plan-test-error-{}", std::process::id()),
        progress: None,
    };
    let session_id = ctx.session_id.clone();
    PLAN_CONTEXT
        .scope(ctx, async {
            UpdatePlan
                .execute(json!({"steps": [
                    {"text": "Needs a key", "status": "blocked", "error": "API key missing"},
                    {"text": "Fine", "status": "done"}
                ]}))
                .await
        })
        .await
        .unwrap();
    let loaded = load_plan(&session_id).expect("plan saved by the tool");
    assert_eq!(loaded.steps[0].error.as_deref(), Some("API key missing"));
    assert_eq!(loaded.steps[1].error, None);
}

// -- end-of-turn settle -------------------------------------------------

#[test]
fn settle_blocks_open_steps_and_persists() {
    let path = tmp_plan_path("settle");
    let steps = normalize_steps(&json!([
        {"text": "DONE_STEP", "status": "done"},
        {"text": "DOING_STEP", "status": "in_progress"},
        {"text": "TODO_STEP", "status": "pending"},
        {"text": "STUCK_STEP", "status": "blocked", "error": "waiting on user"},
        {"text": "STUCK_SILENT", "status": "blocked"},
    ]))
    .unwrap();
    save_plan_at(&path, "sess-settle", steps).unwrap();

    assert!(settle_plan_at(&path, "sess-settle"));

    // Reload from disk: the settle must be persisted, not in-memory.
    let loaded = load_plan_at(&path, "sess-settle").expect("plan still there");
    let by_text = |t: &str| loaded.steps.iter().find(|s| s.text == t).unwrap();
    assert_eq!(by_text("DONE_STEP").status, "done");
    assert_eq!(by_text("DONE_STEP").error, None);
    for t in ["DOING_STEP", "TODO_STEP"] {
        assert_eq!(by_text(t).status, "blocked", "step {t}");
        assert_eq!(by_text(t).error.as_deref(), Some(SETTLE_ERROR), "step {t}");
    }
    // Already-blocked steps are untouched, error preserved verbatim.
    assert_eq!(by_text("STUCK_STEP").status, "blocked");
    assert_eq!(by_text("STUCK_STEP").error.as_deref(), Some("waiting on user"));
    assert_eq!(by_text("STUCK_SILENT").status, "blocked");
    assert_eq!(by_text("STUCK_SILENT").error, None);
    // Settling again is a no-op: nothing is open any more.
    assert!(!settle_plan_at(&path, "sess-settle"));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn settle_for_turn_touches_only_its_own_steps() {
    // Parallel-chat §2.2: turn A finishing must not settle turn B's
    // in-progress steps; unowned steps wait for the last settler.
    let path = tmp_plan_path("settle-turn");
    let mut steps = normalize_steps(&json!([
        {"text": "A_STEP", "status": "in_progress"},
        {"text": "B_STEP", "status": "in_progress"},
        {"text": "LEGACY_STEP", "status": "pending"},
    ]))
    .unwrap();
    steps[0].turn_id = Some("turn-a".to_string());
    steps[1].turn_id = Some("turn-b".to_string());
    save_plan_at(&path, "sess-turn", steps).unwrap();

    // Turn A settles while B still flies (settle_unowned = false):
    // only A_STEP flips; B_STEP and LEGACY_STEP stay open.
    assert!(settle_plan_for_turn_at(&path, "sess-turn", "turn-a", false));
    let loaded = load_plan_at(&path, "sess-turn").unwrap();
    let by_text = |t: &str| loaded.steps.iter().find(|s| s.text == t).unwrap();
    assert_eq!(by_text("A_STEP").status, "blocked");
    assert_eq!(by_text("B_STEP").status, "in_progress");
    assert_eq!(by_text("LEGACY_STEP").status, "pending");
    // Order preserved.
    assert_eq!(loaded.steps[0].text, "A_STEP");
    assert_eq!(loaded.steps[2].text, "LEGACY_STEP");

    // Turn B is the last flying (settle_unowned = true): its own
    // step AND the unowned legacy step settle.
    assert!(settle_plan_for_turn_at(&path, "sess-turn", "turn-b", true));
    let loaded = load_plan_at(&path, "sess-turn").unwrap();
    let by_text = |t: &str| loaded.steps.iter().find(|s| s.text == t).unwrap();
    assert_eq!(by_text("B_STEP").status, "blocked");
    assert_eq!(by_text("LEGACY_STEP").status, "blocked");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn settle_noops_without_plan_or_open_steps() {
    let path = tmp_plan_path("settle-noop");
    assert!(!settle_plan_at(&path, "ghost"));
    let steps = normalize_steps(&json!([{"text": "One", "status": "done"}])).unwrap();
    save_plan_at(&path, "sess-done", steps).unwrap();
    assert!(!settle_plan_at(&path, "sess-done"));
    let loaded = load_plan_at(&path, "sess-done").unwrap();
    assert_eq!(loaded.steps[0].status, "done");
    let _ = std::fs::remove_file(&path);
}

// -- harness failure notes ------------------------------------------------

#[test]
fn note_step_failure_records_on_in_progress_step_only() {
    let path = tmp_plan_path("note");
    let steps = normalize_steps(&json!([
        {"text": "DONE", "status": "done"},
        {"text": "DOING", "status": "in_progress"},
        {"text": "TODO", "status": "pending"},
    ]))
    .unwrap();
    save_plan_at(&path, "sess-note", steps).unwrap();

    assert!(note_step_failure_at(
        &path,
        "sess-note",
        "web_search",
        "Error: search backend unreachable\nretry later"
    ));
    let loaded = load_plan_at(&path, "sess-note").expect("plan still there");
    let doing = loaded.steps.iter().find(|s| s.text == "DOING").unwrap();
    let err = doing.error.clone().expect("note recorded");
    assert!(err.contains("web_search"), "note: {err}");
    assert!(err.contains("unreachable"), "note: {err}");
    assert!(!err.contains('\n'), "note is one line: {err}");
    // The note never touches the status — the model may still
    // recover and publish the step done.
    assert_eq!(doing.status, "in_progress");
    assert_eq!(
        loaded.steps.iter().find(|s| s.text == "DONE").unwrap().error,
        None
    );
    assert_eq!(
        loaded.steps.iter().find(|s| s.text == "TODO").unwrap().error,
        None
    );
    // First failure wins: a later failure must not bury the root
    // cause.
    assert!(!note_step_failure_at(
        &path,
        "sess-note",
        "web_fetch",
        "Error: HTTP 403"
    ));
    let loaded = load_plan_at(&path, "sess-note").unwrap();
    assert!(loaded
        .steps
        .iter()
        .find(|s| s.text == "DOING")
        .unwrap()
        .error
        .as_deref()
        .unwrap()
        .contains("unreachable"));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn note_step_failure_noops_without_plan_or_open_step() {
    let path = tmp_plan_path("note-noop");
    assert!(!note_step_failure_at(&path, "ghost", "web_search", "Error: x"));
    let steps = normalize_steps(&json!([{"text": "DONE", "status": "done"}])).unwrap();
    save_plan_at(&path, "sess-done", steps).unwrap();
    assert!(!note_step_failure_at(&path, "sess-done", "web_search", "Error: x"));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn settle_flips_noted_in_progress_step_to_failed() {
    let path = tmp_plan_path("settle-fail");
    let mut steps = normalize_steps(&json!([
        {"text": "SEARCH", "status": "in_progress"},
        {"text": "LATER", "status": "pending", "error": "needs user input first"},
    ]))
    .unwrap();
    // Simulate the harness note landing mid-turn.
    steps[0].error = Some("web_search: Error: backend unreachable".to_string());
    save_plan_at(&path, "sess-fail", steps).unwrap();

    assert!(settle_plan_at(&path, "sess-fail"));
    let loaded = load_plan_at(&path, "sess-fail").unwrap();
    // The step that was being worked on, with a recorded failure,
    // settles as FAILED with its real reason.
    assert_eq!(loaded.steps[0].status, "failed");
    assert_eq!(
        loaded.steps[0].error.as_deref(),
        Some("web_search: Error: backend unreachable")
    );
    // A step that never started settles as blocked and keeps its own
    // reason (not the generic settle text, not "failed").
    assert_eq!(loaded.steps[1].status, "blocked");
    assert_eq!(
        loaded.steps[1].error.as_deref(),
        Some("needs user input first")
    );
    // Settling again is a no-op: failed is terminal.
    assert!(!settle_plan_at(&path, "sess-fail"));
    let _ = std::fs::remove_file(&path);
}
#[test]
fn move_plan_claims_source_for_empty_target_exactly_once() {
    let path = tmp_plan_path("move-claim");
    let steps = normalize_steps(&json!([{"text": "One", "status": "pending"}])).unwrap();
    save_plan_at(&path, "legacy", steps).unwrap();
    // First claim wins and removes the source entry.
    assert!(move_plan_at(&path, "legacy", "scoped-a"));
    assert!(load_plan_at(&path, "legacy").is_none());
    assert_eq!(load_plan_at(&path, "scoped-a").unwrap().steps[0].text, "One");
    // A second claim of the same source, a claim onto an occupied
    // target, and a self-move are all no-ops.
    assert!(!move_plan_at(&path, "legacy", "scoped-b"));
    assert!(load_plan_at(&path, "scoped-b").is_none());
    save_plan_at(&path, "legacy2", normalize_steps(&json!([{"text": "Two", "status": "pending"}])).unwrap()).unwrap();
    assert!(!move_plan_at(&path, "legacy2", "scoped-a"));
    assert!(!move_plan_at(&path, "scoped-a", "scoped-a"));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn concurrent_save_plan_never_loses_sessions() {
    // Store-race repro (audit V3): plans.json is ONE global file
    // keyed by session_id, mutated by unlocked load→mutate→save.
    // Two sessions of the same bot (1:1 ∥ group ∥ DM worker)
    // publishing plans in overlapping turns drop one session's
    // plan at the whole-file level. Distinct session ids and
    // distinct step texts per writer.
    let path = tmp_plan_path("concurrent-save");
    const THREADS: usize = 8;
    const PER_THREAD: usize = 5;
    std::thread::scope(|scope| {
        for t in 0..THREADS {
            let path = &path;
            scope.spawn(move || {
                for i in 0..PER_THREAD {
                    let steps = normalize_steps(&json!([{
                        "text": format!("plan{t}alpha step{i}bravo token{t}charlie case{i}delta"),
                        "status": "pending",
                    }]))
                    .unwrap();
                    save_plan_at(path, &format!("sess_race_{t}_{i}"), steps).unwrap();
                }
            });
        }
    });
    let all = load_all_at(&path);
    assert_eq!(
        all.len(),
        THREADS * PER_THREAD,
        "every session's plan must persist"
    );
}
