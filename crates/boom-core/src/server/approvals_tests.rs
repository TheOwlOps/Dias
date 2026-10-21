//! Tests for the approval gate (server/approvals.rs). Each test uses
//! distinct tool names so the process-global pending/grant state can
//! never leak between tests.

use super::*;
use serde_json::json;
use std::path::PathBuf;

fn temp_rules(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("boom-approvals-test-{tag}.json"))
}

fn write_rules(path: &PathBuf, rules: &ApprovalRules) {
    save_rules_at(path, rules).unwrap();
}

#[test]
fn safe_tools_pass_without_rules() {
    let path = temp_rules("safe");
    let _ = std::fs::remove_file(&path);
    assert!(gate_check_at(&path, "web_search", &json!({"q": "x"})).is_ok());
    assert!(gate_check_at(&path, "read_file", &json!({"path": "a"})).is_ok());
    assert!(gate_check_at(&path, "gmail_search_unique1", &json!({})).is_ok());
}

#[test]
fn consequential_tool_is_blocked_and_recorded_once() {
    let path = temp_rules("block");
    let _ = std::fs::remove_file(&path);
    let args = json!({"command": "rm -rf /tmp/x-unique-block"});
    let err = gate_check_at(&path, "shell_run_block_test", &args).unwrap_err();
    assert!(err.contains("approval required"), "{err}");
    // Same call again → same pending request, no duplicate growth.
    let err2 = gate_check_at(&path, "shell_run_block_test", &args).unwrap_err();
    assert_eq!(err, err2);
}

#[test]
fn ask_first_forces_gate_on_safe_tool_and_allow_always_bypasses() {
    let path = temp_rules("rules");
    write_rules(
        &path,
        &ApprovalRules {
            enabled: true,
            allow_always: vec!["shell_run_rules_test".to_string()],
            ask_first: vec!["web_search_rules_test".to_string()],
        },
    );
    assert!(gate_check_at(&path, "web_search_rules_test", &json!({})).is_err());
    assert!(gate_check_at(&path, "shell_run_rules_test", &json!({})).is_ok());
}

#[test]
fn disabled_gate_passes_everything() {
    let path = temp_rules("off");
    write_rules(
        &path,
        &ApprovalRules {
            enabled: false,
            allow_always: vec![],
            ask_first: vec![],
        },
    );
    assert!(gate_check_at(&path, "shell_run_off_test", &json!({})).is_ok());
}

#[test]
fn prefix_rules_match() {
    let path = temp_rules("prefix");
    write_rules(
        &path,
        &ApprovalRules {
            enabled: true,
            allow_always: vec!["mcp_demo_*".to_string()],
            ask_first: vec![],
        },
    );
    assert!(gate_check_at(&path, "mcp_demo_publish", &json!({})).is_ok());
}

#[test]
fn allow_once_grant_is_consumed_by_next_gated_call() {
    let path = temp_rules("once");
    let _ = std::fs::remove_file(&path);
    let tool = "shell_run_once_test";
    let args = json!({"to": "a@b.c"});
    // Blocked first, creating the pending request.
    assert!(gate_check_at(&path, tool, &args).is_err());
    let snap = snapshot();
    let pending = snap["pending"].as_array().unwrap();
    let mine = pending
        .iter()
        .find(|p| p["tool"] == tool)
        .expect("pending recorded");
    let id = mine["id"].as_str().unwrap().to_string();
    assert!(matches!(decide(&id, "allow_once"), DecideOutcome::GrantedOnce));
    // The grant lets exactly one gated call through…
    assert!(gate_check_at(&path, tool, &args).is_ok());
    // …and the next one is blocked again.
    assert!(gate_check_at(&path, tool, &args).is_err());
}

#[test]
fn deny_drops_the_request_without_a_grant() {
    let path = temp_rules("deny");
    let _ = std::fs::remove_file(&path);
    let tool = "shell_run_deny_test";
    let args = json!({"to": "x@y.z"});
    assert!(gate_check_at(&path, tool, &args).is_err());
    let snap = snapshot();
    let id = snap["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["tool"] == tool)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(matches!(decide(&id, "deny"), DecideOutcome::Denied));
    assert!(gate_check_at(&path, tool, &args).is_err());
    assert!(matches!(decide("appr_nope", "deny"), DecideOutcome::NotFound));
}

#[test]
fn browser_fill_saved_login_is_consequential() {
    // Spending a vault-stored password into a web form is gated by
    // exact name (it matches no prefix/suffix class).
    let path = temp_rules("browserfill");
    let _ = std::fs::remove_file(&path);
    write_rules(&path, &ApprovalRules::default());
    let err = gate_check_at(&path, "browser_fill_saved_login", &json!({"host": "x.example"}))
        .unwrap_err();
    assert!(err.contains("approval required"), "got: {err}");
    // The read-only sibling browser tools are NOT gated.
    assert!(gate_check_at(&path, "browser_status", &json!({})).is_ok());
    assert!(gate_check_at(&path, "browser_snapshot", &json!({})).is_ok());
}
