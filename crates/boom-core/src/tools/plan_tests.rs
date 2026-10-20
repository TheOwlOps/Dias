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
