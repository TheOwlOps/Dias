use super::*;

fn temp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dias-plan-gate-test-{}-{}",
        std::process::id(),
        tag
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn steps(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn toggle_defaults_off_and_roundtrips() {
    let home = temp_home("toggle");
    // Absent file, absent bot: OFF.
    assert!(!enabled_for_at(&home, "bot_a"));
    set_enabled_at(&home, "bot_a", true).unwrap();
    assert!(enabled_for_at(&home, "bot_a"));
    // Per-bot: another bot stays off.
    assert!(!enabled_for_at(&home, "bot_b"));
    set_enabled_at(&home, "bot_a", false).unwrap();
    assert!(!enabled_for_at(&home, "bot_a"));
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn park_and_approve_delivers_the_decision() {
    let (id, rx) = create_pending("bot_p1", "sess_p1", steps(&["one", "two"]));
    assert!(has_pending_for_session("sess_p1"));
    assert!(!has_pending_for_session("sess_other"));
    let views = pending_views();
    let view = views.iter().find(|v| v.id == id).unwrap();
    assert_eq!(view.steps, steps(&["one", "two"]));
    assert_eq!(view.expires_at - view.created_at, PLAN_GATE_TIMEOUT_SECS);
    // The snapshot entry carries the broker shape + the steps.
    let entry = snapshot_entry(view);
    assert_eq!(entry["class"], "plan_gate");
    assert_eq!(entry["kind"], "broker");
    assert_eq!(entry["tool"], "update_plan");
    assert_eq!(entry["plan_steps"], serde_json::json!(["one", "two"]));
    assert!(entry["payment"].is_null());

    assert!(decide(&id, PlanDecision::Approve));
    assert_eq!(wait_decision(&id, rx).await, PlanDecision::Approve);
    // Decided pendings leave the snapshot immediately.
    assert!(!has_pending_for_session("sess_p1"));
    // A second decision on the same id finds nothing.
    assert!(!decide(&id, PlanDecision::Decline));
}

#[tokio::test]
async fn route_vocabulary_maps_to_decisions() {
    // allow_once → Approve (the generic card's button works).
    let (id, rx) = create_pending("bot_p2", "sess_p2", steps(&["a", "b"]));
    assert!(decide_from_route(&id, "allow_once", None));
    assert_eq!(wait_decision(&id, rx).await, PlanDecision::Approve);
    // deny → Decline.
    let (id, rx) = create_pending("bot_p2", "sess_p2", steps(&["a", "b"]));
    assert!(decide_from_route(&id, "deny", None));
    assert_eq!(wait_decision(&id, rx).await, PlanDecision::Decline);
    // edit with steps → Edit carrying the owner's list.
    let (id, rx) = create_pending("bot_p2", "sess_p2", steps(&["a", "b"]));
    assert!(decide_from_route(&id, "edit", Some(steps(&["only this"]))));
    assert_eq!(
        wait_decision(&id, rx).await,
        PlanDecision::Edit(steps(&["only this"]))
    );
    // edit without steps is refused AND leaves the pending live.
    let (id, rx) = create_pending("bot_p2", "sess_p2", steps(&["a", "b"]));
    assert!(!decide_from_route(&id, "edit", None));
    assert!(has_pending_for_session("sess_p2"));
    // allow_remember means nothing for a plan — refused, pending
    // still live; a plain decline then resolves it.
    assert!(!decide_from_route(&id, "allow_remember", None));
    assert!(decide_from_route(&id, "decline", None));
    assert_eq!(wait_decision(&id, rx).await, PlanDecision::Decline);
}

#[tokio::test]
async fn turn_teardown_resolves_parked_plans_as_decline() {
    let (id, rx) = create_pending("bot_p3", "sess_p3", steps(&["a", "b"]));
    let (_other_id, other_rx) =
        create_pending("bot_p3", "sess_other", steps(&["a", "b"]));
    assert_eq!(expire_turn_pendings("bot_p3", "sess_p3"), 1);
    assert_eq!(wait_decision(&id, rx).await, PlanDecision::Decline);
    // The other session's pending is untouched.
    assert!(has_pending_for_session("sess_other"));
    assert!(decide(&_other_id, PlanDecision::Approve));
    let _ = wait_decision(&_other_id, other_rx).await;
}

#[tokio::test]
async fn park_joins_and_leaves_the_durable_park_registry() {
    // The plan park raises a durable park_questions record (kind
    // `plan`) like every other owner-waiting park, and deciding
    // the park clears it.
    let (id, _rx) = create_pending("bot_pq", "sess_pq", steps(&["one", "two"]));
    let standing = crate::server::park_questions::list();
    let rec = standing
        .iter()
        .find(|r| {
            r.kind == crate::server::park_questions::KIND_PLAN
                && r.bot_id == "bot_pq"
                && r.session_id == "sess_pq"
        })
        .expect("a plan park must raise a durable park record");
    assert_eq!(rec.tool, "update_plan");
    assert!(rec.text.contains("Plan approval"), "text: {}", rec.text);
    assert!(decide(&id, PlanDecision::Approve));
    let after = crate::server::park_questions::list();
    assert!(
        !after.iter().any(|r| {
            r.kind == crate::server::park_questions::KIND_PLAN
                && r.bot_id == "bot_pq"
                && r.session_id == "sess_pq"
        }),
        "deciding the park must clear its durable record"
    );
}

#[tokio::test]
async fn stop_during_the_park_resolves_cancelled() {
    let (id, rx) = create_pending("bot_p4", "sess_p4", steps(&["a", "b"]));
    let key = "bot:bot_p4";
    let decision = crate::harness::cancel::scope_turn(key, async {
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            crate::harness::cancel::request_cancel(key);
        });
        wait_decision(&id, rx).await
    })
    .await;
    assert_eq!(decision, PlanDecision::Cancelled);
    assert!(!has_pending_for_session("sess_p4"));
}
