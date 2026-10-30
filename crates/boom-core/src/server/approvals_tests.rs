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

// ---------------------------------------------------------------------------
// Broker Phase 1 — classification, floor, canonical hash, summaries
// ---------------------------------------------------------------------------

#[test]
fn broker_classifies_shell_skill_send_and_fill_by_name() {
    assert_eq!(classify_by_name("shell_run"), Some(BrokerClass::Shell));
    assert_eq!(classify_by_name("shell_bg"), Some(BrokerClass::Shell));
    assert_eq!(classify_by_name("process_kill"), Some(BrokerClass::Shell));
    // Read-only process tools are NOT brokered (the old prefix rule
    // over-caught them — DESIGN §2).
    assert_eq!(classify_by_name("process_list"), None);
    assert_eq!(classify_by_name("process_output"), None);
    for t in [
        "install_skill",
        "install_skill_pack",
        "approve_skill",
        "approve_all_staged_skills",
        "reject_skill",
    ] {
        assert_eq!(classify_by_name(t), Some(BrokerClass::SkillInstall), "{t}");
    }
    assert_eq!(
        classify_by_name("browser_fill_saved_login"),
        Some(BrokerClass::CredentialFill)
    );
    // Not brokered: reads, browser navigation, internal DM, MCP.
    for t in [
        "web_search",
        "file_read",
        "browser_open",
        "browser_snapshot",
        "browser_click",
        "dm_bot",
        "mcp_demo_publish",
        "telegram_edit_message",
        "telegram_delete_message",
        "messenger_set_typing",
        "discord_delete_message",
        "slack_update_message",
    ] {
        assert_eq!(classify_by_name(t), None, "{t} must not be brokered");
    }
}

#[test]
fn broker_outbound_send_family_is_explicit() {
    // Every send/post/publish tool in the live registry, including
    // the suffix-misses of the old rule (telegram_send_photo et al).
    for t in [
        "email_send",
        "gmail_send",
        "social_post",
        "http_post",
        "telegram_send_photo",
        "telegram_send_document",
        "telegram_send_sticker",
        "discord_send_embed",
        "messenger_send_image",
        "messenger_send_quick_replies",
        "messenger_send_buttons",
        "slack_send_blocks",
    ] {
        assert_eq!(
            classify_by_name(t),
            Some(BrokerClass::OutboundSend),
            "{t} must be brokered as outbound_send"
        );
    }
}

#[test]
fn broker_args_sha256_is_canonical_and_exact() {
    let a = json!({"b": 1, "a": {"y": [1, 2], "x": "s"}});
    let b = json!({"a": {"x": "s", "y": [1, 2]}, "b": 1});
    // Key order (recursively) does not change the hash…
    assert_eq!(args_sha256(&a), args_sha256(&b));
    assert_eq!(args_sha256(&a).len(), 64);
    // …but one char anywhere does.
    let c = json!({"a": {"x": "t", "y": [1, 2]}, "b": 1});
    assert_ne!(args_sha256(&a), args_sha256(&c));
}

#[test]
fn broker_floor_catches_catastrophic_shell() {
    for cmd in [
        "rm -rf /",
        "rm -rf /*",
        "sudo rm -rf /home",
        "rm -rf ~",
        "rm -rf $HOME",
        "rm -fr /etc",
        "mkfs.ext4 /dev/sda1",
        "wipefs -a /dev/nvme0n1",
        "dd if=/dev/zero of=/dev/sda bs=1m",
        "shred /dev/sdb",
        "echo x | tee /dev/sda",
        "cat disk.img > /dev/sda",
        ":(){ :|:& };:",
        "shutdown -h now",
        "reboot",
        "systemctl poweroff",
        "init 0",
        "chmod -R 777 /",
        "chown -R nobody /usr",
    ] {
        let rule = shell_floor_rule("shell_run", &json!({"cmd": cmd}));
        assert!(rule.is_some(), "must be floored: {cmd}");
    }
}

#[test]
fn broker_floor_leaves_normal_dev_commands_alone() {
    for cmd in [
        "cargo build",
        "cargo test -p boom-core",
        "rm -rf /tmp/boom-scratch",
        "rm -rf target",
        "rm file.txt",
        "rm -rf ~/projects/old-build",
        "git status",
        "dd if=/dev/sda of=/tmp/disk.img",
        "dd if=input.bin of=/dev/null",
        "echo hello > /tmp/out.txt",
        "chmod -R 755 ./dist",
        "chmod 644 /etc/hostname",
        "ls -la /dev/sda",
        "npm run build && git push",
        "kill 1234",
    ] {
        let rule = shell_floor_rule("shell_run", &json!({"cmd": cmd}));
        assert!(rule.is_none(), "must NOT be floored: {cmd} → {rule:?}");
    }
    // process_kill carries no command string and is never floored.
    assert!(shell_floor_rule("process_kill", &json!({"pid": 1})).is_none());
}

#[test]
fn broker_summaries_are_class_specific_without_raw_args() {
    let s = broker_summary(
        BrokerClass::Shell,
        "shell_run",
        &json!({"cmd": "cargo build", "cwd": "/ws", "env": {"SECRET": "x"}}),
        None,
    );
    assert_eq!(s, "cargo build (cwd: /ws)");
    let s = broker_summary(
        BrokerClass::OutboundSend,
        "gmail_send",
        &json!({"to": "a@b.c", "body": "long private body"}),
        None,
    );
    assert_eq!(s, "gmail_send \u{2192} a@b.c");
    assert!(!s.contains("private body"), "summary must not leak args: {s}");
    let s = broker_summary(
        BrokerClass::SkillInstall,
        "install_skill",
        &json!({"name": "weekly-check"}),
        None,
    );
    assert_eq!(s, "install_skill: weekly-check");
    // Consent summary: hostname only, scheme/port/path/userinfo gone.
    let s = broker_summary(
        BrokerClass::CredentialFill,
        "browser_fill_saved_login",
        &json!({"host": "HTTPS://user@Example.COM:8443/login?next=/x"}),
        None,
    );
    assert_eq!(s, "example.com");
    let s = broker_summary(
        BrokerClass::FileOutsideWorkspace,
        "file_write",
        &json!({"path": "x", "content": "secret content"}),
        Some("/granted/report.txt"),
    );
    assert_eq!(s, "/granted/report.txt");
}

/// RAII env guard for broker file-classification tests: serializes
/// on the shared TestRoot lock, points `$BOOM_HOME` at a temp dir,
/// and clears `$BOOM_TOOL_ROOT` (which would collapse the jail to a
/// single root and make "outside workspace" impossible).
struct BrokerFileEnv {
    _lock: crate::tools::test_support::TestRoot,
    _home: tempfile::TempDir,
    prev_home: Option<std::ffi::OsString>,
    prev_root: Option<std::ffi::OsString>,
}

impl BrokerFileEnv {
    fn new() -> Self {
        let lock = crate::tools::test_support::TestRoot::new();
        let home = tempfile::tempdir().unwrap();
        let prev_home = std::env::var_os("BOOM_HOME");
        let prev_root = std::env::var_os("BOOM_TOOL_ROOT");
        std::env::set_var("BOOM_HOME", home.path());
        std::env::remove_var("BOOM_TOOL_ROOT");
        Self {
            _lock: lock,
            _home: home,
            prev_home,
            prev_root,
        }
    }
}

impl Drop for BrokerFileEnv {
    fn drop(&mut self) {
        match &self.prev_home {
            Some(v) => std::env::set_var("BOOM_HOME", v),
            None => std::env::remove_var("BOOM_HOME"),
        }
        match &self.prev_root {
            Some(v) => std::env::set_var("BOOM_TOOL_ROOT", v),
            None => std::env::remove_var("BOOM_TOOL_ROOT"),
        }
    }
}

fn stub_bot_context(bot_id: &str) -> crate::groups::bot_factory::BotFactoryContext {
    use crate::groups::bot_factory::{
        BotFactoryContext, BotFactoryExecutor, CreateBotRequest, CreatedBot,
    };
    use std::sync::Arc;
    struct StubExecutor;
    #[async_trait::async_trait]
    impl BotFactoryExecutor for StubExecutor {
        async fn create_bot(
            &self,
            _ctx: &BotFactoryContext,
            _req: &CreateBotRequest,
        ) -> Result<CreatedBot, String> {
            Err("stub".to_string())
        }
    }
    BotFactoryContext {
        executor: Arc::new(StubExecutor),
        group_id: None,
        requester_bot_id: bot_id.to_string(),
        requester_bot_name: "BrokerTest".to_string(),
    }
}

#[tokio::test]
async fn broker_file_targets_inside_workspace_are_not_brokered() {
    use crate::groups::bot_factory::BOT_FACTORY_CONTEXT;
    let _env = BrokerFileEnv::new();
    let ctx = stub_bot_context("broker_file_bot");
    let inside = BOT_FACTORY_CONTEXT
        .scope(ctx, async {
            classify_file_target("file_write", &json!({"path": "notes/today.txt", "content": "x"}))
        })
        .await;
    assert_eq!(inside, None, "own-workspace writes stay unbrokered");
}

#[tokio::test]
async fn broker_file_targets_in_granted_root_are_brokered() {
    use crate::groups::bot_factory::BOT_FACTORY_CONTEXT;
    let _env = BrokerFileEnv::new();
    // A user-granted folder outside the bot's machine workspace.
    let granted = tempfile::tempdir().unwrap();
    let granted_path = granted
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    crate::tools::fs::save_granted_roots("broker_file_bot", &[granted_path.clone()]).unwrap();
    let target = format!("{granted_path}/report.txt");
    let ctx = stub_bot_context("broker_file_bot");
    let outside = BOT_FACTORY_CONTEXT
        .scope(ctx, async {
            classify_file_target("file_write", &json!({"path": target, "content": "x"}))
        })
        .await;
    assert_eq!(outside.as_deref(), Some(target.as_str()));
    // A target escaping the jail entirely is NOT brokered (the
    // tool's own resolve_safe hard-denies it — floor, no card).
    let ctx = stub_bot_context("broker_file_bot");
    let escaped = BOT_FACTORY_CONTEXT
        .scope(ctx, async {
            classify_file_target("file_write", &json!({"path": "/etc/passwd", "content": "x"}))
        })
        .await;
    assert_eq!(escaped, None);
}

// ---------------------------------------------------------------------------
// Broker Phase 1 — grants persistence + audit writer
// ---------------------------------------------------------------------------

fn broker_env(dir: &std::path::Path, timeout_secs: u64) -> BrokerEnv {
    BrokerEnv {
        approvals_path: dir.join("approvals.json"),
        audit_path: dir.join("approval-decisions.jsonl"),
        browser_permissions_path: dir.join("browser-permissions.json"),
        timeout: std::time::Duration::from_secs(timeout_secs),
    }
}

fn broker_in(dir: &std::path::Path) -> Broker {
    Broker::new(broker_env(dir, 900))
}

#[test]
fn broker_grants_file_roundtrip_and_old_files_load_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("approvals.json");
    // Old-format file (rules only, no `grants` field) loads with
    // zero grants — Amendment A.
    std::fs::write(&path, r#"{"enabled": true, "allow_always": [], "ask_first": []}"#).unwrap();
    let loaded = load_approvals_file(&path).unwrap();
    assert!(loaded.grants.is_empty());
    // Saving grants preserves the rule fields.
    let grant = BrokerGrant {
        id: "grant_1".to_string(),
        bot_id: "bot_a".to_string(),
        tool: "shell_run".to_string(),
        args_sha256: "ab".repeat(32),
        summary: "echo hi".to_string(),
        created_at: 42,
    };
    save_approvals_file(&path, &[grant.clone()]).unwrap();
    let back = load_approvals_file(&path).unwrap();
    assert_eq!(back.grants, vec![grant]);
    assert!(back.enabled);
    // 0600 on unix.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "approvals.json must be 0600");
    }
}

#[test]
fn broker_corrupt_approvals_file_is_a_hard_error_not_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("approvals.json");
    std::fs::write(&path, "{not json").unwrap();
    assert!(load_approvals_file(&path).is_err());
    // And the broker snapshot reports zero grants rather than
    // silently inventing a clean store.
    let broker = broker_in(dir.path());
    assert!(broker.grants_snapshot().is_empty());
}

#[test]
fn broker_revoke_grant_persists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("approvals.json");
    let grant = BrokerGrant {
        id: "grant_revoke_me".to_string(),
        bot_id: "bot_a".to_string(),
        tool: "shell_run".to_string(),
        args_sha256: "cd".repeat(32),
        summary: "ls".to_string(),
        created_at: 7,
    };
    save_approvals_file(&path, &[grant]).unwrap();
    let broker = broker_in(dir.path());
    assert_eq!(broker.grants_snapshot().len(), 1);
    assert!(broker.revoke_grant("grant_revoke_me"));
    assert!(broker.grants_snapshot().is_empty());
    // Persisted: a fresh broker over the same dir sees it gone.
    let broker2 = broker_in(dir.path());
    assert!(broker2.grants_snapshot().is_empty());
    assert!(!broker.revoke_grant("grant_revoke_me"));
}

#[test]
fn broker_audit_append_writes_jsonl() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("approval-decisions.jsonl");
    append_audit_at(&path, &json!({"event": "requested", "request_id": "brok_1"}));
    append_audit_at(&path, &json!({"event": "denied", "request_id": "brok_1"}));
    let text = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["event"], "requested");
    assert_eq!(lines[1]["event"], "denied");
}

