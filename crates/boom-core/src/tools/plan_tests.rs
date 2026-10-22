//! Tests for the plan store + update_plan tool.
use super::*;
use serde_json::json;

fn tmp_plan_path(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("boom-plan-test-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("plans.json")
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
    // …while the re-injection set keeps blocked steps visible.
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
    assert!(block.contains("- [blocked] STUCK_STEP_QWE"));
    assert!(block.contains("- [pending] TODO_STEP_RTY"));
    // Done steps are a count, not a line.
    assert!(!block.contains("DONE_STEP_XYZ"), "block: {block}");
    assert!(block.contains("(1/4 bước đã xong)"), "block: {block}");
    // Prompt-prefix form: the history block's separator convention.
    assert!(block.ends_with("\n---\n\n"), "block: {block:?}");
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
