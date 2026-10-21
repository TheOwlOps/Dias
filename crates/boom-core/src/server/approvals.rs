//! Approval gate for consequential tool calls (Grok Bot parity:
//! "Ask first" rules win over "Allow automatically"; approvals arising
//! from unattended work expire after ~10 minutes).
//!
//! The ReAct loop consults [`ApprovalGatePolicy`] before executing a
//! tool. Read-only tools always pass. Consequential tools (shell/process
//! execution, external sends/posts/deletes/publishes, skill installs)
//! are blocked until the user approves — the block is recorded as a
//! pending request the UI/API can decide:
//!   * `allow_once` → a one-shot grant for that tool, valid 10 minutes.
//!   * `always`     → the tool joins the persisted allow list.
//!   * `deny`       → the request is dropped.
//! Rules persist at `$BOOM_HOME/approvals.json`:
//! `{ "enabled": bool, "allow_always": [..], "ask_first": [..] }`.
//! `ask_first` forces the gate even for otherwise-safe tools. Rule
//! entries are exact tool names or prefix patterns ending in `*`.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::harness::react::ToolPolicy;
use crate::harness::types::ToolCall;
use crate::server::state::boom_home_dir;

/// How long a pending request (and an allow-once grant) stays valid.
pub const APPROVAL_WINDOW_SECS: u64 = 600;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRules {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub allow_always: Vec<String>,
    #[serde(default)]
    pub ask_first: Vec<String>,
}

fn default_true() -> bool {
    true
}

impl Default for ApprovalRules {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_always: Vec::new(),
            ask_first: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingApproval {
    pub id: String,
    pub tool: String,
    pub args_digest: String,
    pub created_at: u64,
    pub expires_at: u64,
}

#[derive(Debug, Clone)]
struct Grant {
    tool: String,
    expires_at: u64,
}

#[derive(Default)]
struct ApprovalState {
    pending: Vec<PendingApproval>,
    grants: Vec<Grant>,
    seq: u64,
}

fn state() -> &'static RwLock<ApprovalState> {
    static STATE: OnceLock<RwLock<ApprovalState>> = OnceLock::new();
    STATE.get_or_init(|| RwLock::new(ApprovalState::default()))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn rules_path() -> PathBuf {
    boom_home_dir().join("approvals.json")
}

pub fn load_rules_at(path: &std::path::Path) -> ApprovalRules {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn load_rules() -> ApprovalRules {
    load_rules_at(&rules_path())
}

pub fn save_rules_at(path: &std::path::Path, rules: &ApprovalRules) -> std::io::Result<()> {
    let body = serde_json::to_string_pretty(rules).unwrap_or_else(|_| "{}".to_string());
    std::fs::write(path, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn save_rules(rules: &ApprovalRules) -> std::io::Result<()> {
    save_rules_at(&rules_path(), rules)
}

fn rule_matches(rules: &[String], tool: &str) -> bool {
    rules.iter().any(|r| {
        if let Some(prefix) = r.strip_suffix('*') {
            tool.starts_with(prefix)
        } else {
            r == tool
        }
    })
}

/// Tools whose effects leave the machine or change state in ways a user
/// would want to sanction: execution, external sends, deletes,
/// publishes, installs. Everything else (reads, searches, local
/// analysis) is treated as safe and never gated unless `ask_first`
/// names it.
fn is_consequential(tool: &str) -> bool {
    const EXACT: &[&str] = &[
        "shell_run",
        "install_skill",
        "install_skill_pack",
        "approve_skill",
        "approve_all_staged_skills",
        "reject_skill",
        // Spends a stored password from the user's vault into a web
        // form — gated like the other credential-touching actions.
        "browser_fill_saved_login",
    ];
    if EXACT.contains(&tool) {
        return true;
    }
    tool.starts_with("shell_")
        || tool.starts_with("process_")
        || tool.ends_with("_send")
        || tool.ends_with("_post")
        || tool.ends_with("_delete")
        || tool.ends_with("_publish")
}

fn args_digest(args: &Value) -> String {
    let s = args.to_string();
    let short: String = s.chars().take(160).collect();
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    format!("{short} (#{:x})", h.finish() & 0xffff)
}

/// The gate itself. `Ok(())` = the call may proceed.
pub fn gate_check_at(path: &std::path::Path, tool: &str, args: &Value) -> Result<(), String> {
    let rules = load_rules_at(path);
    if !rules.enabled {
        return Ok(());
    }
    if rule_matches(&rules.allow_always, tool) {
        return Ok(());
    }
    let now = now_secs();
    {
        let mut st = state().write().unwrap();
        // A live allow-once grant is consumed by the first gated call.
        if let Some(pos) = st
            .grants
            .iter()
            .position(|g| g.tool == tool && g.expires_at > now)
        {
            st.grants.remove(pos);
            return Ok(());
        }
        st.grants.retain(|g| g.expires_at > now);
        st.pending.retain(|p| p.expires_at > now);
    }
    let gated = rule_matches(&rules.ask_first, tool) || is_consequential(tool);
    if !gated {
        return Ok(());
    }
    let digest = args_digest(args);
    let mut st = state().write().unwrap();
    if let Some(existing) = st
        .pending
        .iter()
        .find(|p| p.tool == tool && p.args_digest == digest)
    {
        return Err(blocked_message(tool, &existing.id));
    }
    st.seq += 1;
    let id = format!("appr_{}_{}", now, st.seq);
    st.pending.push(PendingApproval {
        id: id.clone(),
        tool: tool.to_string(),
        args_digest: digest,
        created_at: now,
        expires_at: now + APPROVAL_WINDOW_SECS,
    });
    Err(blocked_message(tool, &id))
}

fn blocked_message(tool: &str, id: &str) -> String {
    format!(
        "approval required: tool '{tool}' is blocked pending the user's approval \
         (request {id}, expires in {} minutes). Do NOT retry it. Tell the user in one \
         short sentence what you were about to do and ask them to approve request \
         {id} (Allow once / Always allow / Deny) in Settings → Approvals, then continue \
         with anything else that does not need this tool.",
        APPROVAL_WINDOW_SECS / 60
    )
}

/// `ToolPolicy` implementation installed on every live ReAct turn.
pub struct ApprovalGatePolicy;

#[async_trait]
impl ToolPolicy for ApprovalGatePolicy {
    async fn check(&self, call: &ToolCall) -> Result<(), String> {
        gate_check_at(&rules_path(), &call.name, &call.arguments)
    }
}

// ---------------------------------------------------------------------------
// API surface (used by routes/approvals.rs)
// ---------------------------------------------------------------------------

pub fn snapshot() -> Value {
    let now = now_secs();
    let rules = load_rules();
    let st = state().read().unwrap();
    let pending: Vec<Value> = st
        .pending
        .iter()
        .filter(|p| p.expires_at > now)
        .map(|p| {
            json!({
                "id": p.id,
                "tool": p.tool,
                "args_digest": p.args_digest,
                "created_at": p.created_at,
                "expires_at": p.expires_at,
            })
        })
        .collect();
    json!({
        "enabled": rules.enabled,
        "allow_always": rules.allow_always,
        "ask_first": rules.ask_first,
        "pending": pending,
        "window_secs": APPROVAL_WINDOW_SECS,
    })
}

pub enum DecideOutcome {
    GrantedOnce,
    GrantedAlways,
    Denied,
    NotFound,
}

pub fn decide(id: &str, decision: &str) -> DecideOutcome {
    let now = now_secs();
    let mut st = state().write().unwrap();
    let pos = st.pending.iter().position(|p| p.id == id && p.expires_at > now);
    let Some(pos) = pos else {
        return DecideOutcome::NotFound;
    };
    let pending = st.pending.remove(pos);
    match decision {
        "allow_once" => {
            st.grants.push(Grant {
                tool: pending.tool,
                expires_at: now + APPROVAL_WINDOW_SECS,
            });
            DecideOutcome::GrantedOnce
        }
        "always" => {
            drop(st);
            let mut rules = load_rules();
            if !rules.allow_always.iter().any(|r| r == &pending.tool) {
                rules.allow_always.push(pending.tool);
                let _ = save_rules(&rules);
            }
            DecideOutcome::GrantedAlways
        }
        _ => DecideOutcome::Denied,
    }
}

#[cfg(test)]
#[path = "approvals_tests.rs"]
mod tests;
