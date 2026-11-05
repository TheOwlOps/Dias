//! Approval gate + permission broker for consequential tool calls.
//!
//! Two layers live here:
//!
//! * The LEGACY gate (top half): the rule machinery
//!   (`ApprovalRules`, `gate_check_at`) with fail-and-retry
//!   semantics. Since Son's 2026-10-23 order the live rules are
//!   hard-disabled ([`load_rules`]), so this layer passes everything
//!   on the live path; it remains as the tested fallback for every
//!   tool the broker does not classify.
//!
//! * The BROKER (bottom half, Phase 1 of the permission-broker
//!   program, DESIGN.md in `broker-takeover/`): the live policy for
//!   the brokered classes ONLY (shell, file writes outside the
//!   bot's own workspace, outbound sends, skill installs, and — via
//!   the consent kind — saved-login fills). Evaluation order is
//!   hard: safety floor → exact saved grant → park on a decision
//!   card for up to [`BROKER_TIMEOUT_SECS`]. Decisions:
//!   `allow_once` | `allow_remember` (persists an exact grant;
//!   rejected for consent requests) | `deny`. Turn end / Stop /
//!   timeout all resolve parked requests to Deny, and every outcome
//!   is audited to `$BOOM_HOME/approval-decisions.jsonl`.
//!
//! The ReAct loop consults [`ApprovalGatePolicy`] before executing
//! a tool; the policy routes brokered calls to the broker and
//! everything else to the legacy gate, byte-identical to before.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::auto_review::{
    effective_model_label, effective_pair, AutoReviewConfig, AutoReviewRule, ReviewFailure, ReviewInput,
    ReviewVerdict, ReviewVerdictKind, Reviewer,
};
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

/// The live gate's rules. Kept as a function so call sites read
/// naturally.
pub fn load_rules() -> ApprovalRules {
    // Full permissions by default (Son's order, 2026-10-23): the
    // approval gate shipped enabled in v0.1.2 and made every shell
    // command a two-turn negotiation — the exact friction he
    // rejected. Safety now comes from the NativeSandbox machine
    // jail (bots can only touch their own machine + granted
    // folders), not from per-command prompts. The gate mechanism
    // itself stays in the code (rules-parameterized, fully tested)
    // but the live policy evaluates it disabled.
    ApprovalRules {
        enabled: false,
        ..ApprovalRules::default()
    }
}

/// Atomic, owner-only write of an approvals-store file at an
/// arbitrary path (production: `$BOOM_HOME/approvals.json`), routed
/// through the shared [`super::state::atomic_write_secret`] helper
/// (tmp + rename, 0600 from creation). approvals.json carries
/// security state — broker grants and the Auto Review config — so a
/// truncate-write torn by a crash must never be able to corrupt it.
fn atomic_write_at(path: &std::path::Path, body: &str) -> Result<(), String> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| format!("approvals path has no file name: {}", path.display()))?;
    super::state::atomic_write_secret(&dir, &name, body)
        .map(|_| ())
        .map_err(|e| format!("cannot write approvals file {}: {e}", path.display()))
}

pub fn save_rules_at(path: &std::path::Path, rules: &ApprovalRules) -> std::io::Result<()> {
    let body = serde_json::to_string_pretty(rules).unwrap_or_else(|_| "{}".to_string());
    atomic_write_at(path, &body).map_err(std::io::Error::other)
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

/// The gate itself, against an explicit rule set (the tested core).
/// `Ok(())` = the call may proceed.
pub fn gate_check_with_rules(rules: &ApprovalRules, tool: &str, args: &Value) -> Result<(), String> {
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

/// Gate check against the rules persisted at `path` (test entry
/// point; the live policy uses [`gate_check`]).
pub fn gate_check_at(path: &std::path::Path, tool: &str, args: &Value) -> Result<(), String> {
    gate_check_with_rules(&load_rules_at(path), tool, args)
}

/// The live gate check: fixed default rules.
pub fn gate_check(tool: &str, args: &Value) -> Result<(), String> {
    gate_check_with_rules(&load_rules(), tool, args)
}

fn blocked_message(tool: &str, id: &str) -> String {
    format!(
        "approval required: tool '{tool}' is blocked pending the user's approval \
         (request {id}, expires in {} minutes). Do NOT retry it. Tell the user in one \
         short sentence what you were about to do and ask them to approve request \
         {id} with the approval card shown in this chat (Allow once / Deny), then \
         continue with anything else that does not need this tool.",
        APPROVAL_WINDOW_SECS / 60
    )
}

/// Who is asking: the turn's bot + session + a per-turn key (the
/// consent set is keyed by `(bot_id, turn_key)`, DESIGN §6). The
/// wiring layer threads `bot_id`/`session_id` from the
/// `TurnRequest` it already holds (wiring.rs `run_react_turn`) into
/// [`ApprovalGatePolicy::for_turn`]; each policy instance is built
/// per turn, so its generated `turn_key` is unique per turn. When a
/// policy is built without identity (tests, default), the bot falls
/// back to the `BOT_FACTORY_CONTEXT` task-local — the same source
/// `tools/fs.rs` uses — and then to `"main"` (the user's own chat).
#[derive(Debug, Clone)]
pub struct TurnIdentity {
    pub bot_id: String,
    pub session_id: String,
    pub turn_key: String,
}

fn next_turn_key() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static CTR: AtomicU64 = AtomicU64::new(1);
    format!(
        "turn_{}_{}",
        std::process::id(),
        CTR.fetch_add(1, Ordering::Relaxed)
    )
}

/// `ToolPolicy` implementation installed on every live ReAct turn.
/// Brokered classes (DESIGN §2) go through the broker (floor →
/// exact grant → park); everything else keeps the legacy gate
/// behavior byte-identical.
pub struct ApprovalGatePolicy {
    broker: Arc<Broker>,
    bot_id: Option<String>,
    session_id: Option<String>,
    turn_key: String,
}

impl ApprovalGatePolicy {
    pub fn new() -> Self {
        Self {
            broker: global_broker(),
            bot_id: None,
            session_id: None,
            turn_key: next_turn_key(),
        }
    }

    /// The production constructor: one policy per turn, identity
    /// threaded from the turn request the wiring layer holds.
    pub fn for_turn(bot_id: Option<String>, session_id: String) -> Self {
        Self {
            broker: global_broker(),
            bot_id,
            session_id: Some(session_id),
            turn_key: next_turn_key(),
        }
    }

    /// Test constructor: a policy over an injected broker.
    pub fn with_broker(
        broker: Arc<Broker>,
        bot_id: Option<String>,
        session_id: Option<String>,
    ) -> Self {
        Self {
            broker,
            bot_id,
            session_id,
            turn_key: next_turn_key(),
        }
    }

    fn identity(&self) -> TurnIdentity {
        let bot_id = self
            .bot_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                crate::groups::bot_factory::BOT_FACTORY_CONTEXT
                    .try_with(|c| c.requester_bot_id.clone())
                    .ok()
            })
            .filter(|s| !s.trim().is_empty() && s != "default")
            .unwrap_or_else(|| "main".to_string());
        TurnIdentity {
            bot_id,
            session_id: self
                .session_id
                .clone()
                .unwrap_or_else(|| "default".to_string()),
            turn_key: self.turn_key.clone(),
        }
    }
}

impl Default for ApprovalGatePolicy {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ToolPolicy for ApprovalGatePolicy {
    async fn check(&self, call: &ToolCall) -> Result<(), String> {
        // Phase 5 (DESIGN-SIGNAL §1a): `browser_type` is probed
        // FIRST. classify_call returns None for it (typing is not a
        // brokered class in general), so without this probe a
        // password typed into a password field would sail through
        // the legacy gate ungated. The probe reads the targets'
        // LIVE field classes from the sidecar; the pure mapping
        // (type_gate_decision) decides: a password target (or an
        // undeterminable target in a form that has one) takes the
        // exact CredentialFill consent path every saved-login fill
        // takes; an undeterminable probe DENIES fail-closed; an
        // all-`other` probe falls through to the existing path
        // byte-identical (ordinary typing is untouched).
        if call.name == "browser_type" {
            let identity = self.identity();
            let deny_undetermined = |broker: &Broker| {
                broker.floor_deny_type_probe(&identity, &call.name);
                Err(
                    "approval broker: browser_type was not executed — the target \
                     field could not be verified (its field class could not be \
                     determined), so the fill cannot be shown to be safe without \
                     consent. Take a fresh browser_snapshot and retry."
                        .to_string(),
                )
            };
            match crate::tools::browser::probe_type_targets(&call.arguments).await {
                Ok(probe) => match type_gate_decision(&probe) {
                    TypeGateDecision::Consent { summary } => {
                        let classified = Classified {
                            class: BrokerClass::CredentialFill,
                            summary,
                        };
                        let cancel = crate::harness::cancel::current();
                        return self
                            .broker
                            .evaluate(
                                &identity,
                                &call.name,
                                &call.arguments,
                                &classified,
                                cancel,
                            )
                            .await;
                    }
                    TypeGateDecision::Undetermined => return deny_undetermined(&self.broker),
                    TypeGateDecision::NotGated => {
                        // Reviewed-but-not-brokered: browser_type on
                        // its NotGated path is a BrowserAction.
                        if let Some(reviewed) = self.broker.classify_reviewed_call(&call.name, &call.arguments) {
                            let cancel = crate::harness::cancel::current();
                            return self.broker.evaluate_reviewed(&identity, &call.name, &call.arguments, &reviewed, cancel).await;
                        }
                    }
                },
                // Probe transport error / timeout: NEVER a
                // wave-through (DESIGN-SIGNAL §1a) — same audited
                // floor deny as an undeterminable verdict.
                Err(_) => return deny_undetermined(&self.broker),
            }
        }
        if let Some(classified) = self.broker.classify_call(&call.name, &call.arguments) {
            let identity = self.identity();
            let cancel = crate::harness::cancel::current();
            return self
                .broker
                .evaluate(&identity, &call.name, &call.arguments, &classified, cancel)
                .await;
        }
        if let Some(reviewed) = self.broker.classify_reviewed_call(&call.name, &call.arguments) {
            let identity = self.identity();
            let cancel = crate::harness::cancel::current();
            return self
                .broker
                .evaluate_reviewed(&identity, &call.name, &call.arguments, &reviewed, cancel)
                .await;
        }
        gate_check(&call.name, &call.arguments)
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
    let mut out = json!({
        "enabled": rules.enabled,
        "allow_always": rules.allow_always,
        "ask_first": rules.ask_first,
        "pending": pending,
        "window_secs": APPROVAL_WINDOW_SECS,
    });
    // Broker additions (additive, DESIGN §4): broker pendings join
    // the same `pending` list with their rich fields (bot_id,
    // class, kind, summary — and NO args_digest: the legacy 160-char
    // raw-args digest is not carried into broker payloads), plus
    // the persisted exact-grant list.
    let broker = global_broker().snapshot();
    if let (Some(list), Some(extra)) = (
        out["pending"].as_array_mut(),
        broker["pending"].as_array(),
    ) {
        list.extend(extra.iter().cloned());
    }
    out["grants"] = broker["grants"].clone();
    out["broker_timeout_secs"] = json!(BROKER_TIMEOUT_SECS);
    out
}

pub enum DecideOutcome {
    GrantedOnce,
    GrantedRemembered,
    Denied,
    NotFound,
    /// `allow_remember` was requested for a consent-kind pending,
    /// which can never create a grant (DESIGN §6). The pending is
    /// left untouched.
    RememberNotAllowed,
}

/// Revoke one persisted exact grant by id
/// (`POST /api/approvals/revoke`). `false` when absent.
pub fn revoke_grant(grant_id: &str) -> bool {
    global_broker().revoke_grant(grant_id)
}

/// Decide a pending request by id: broker pendings first (their
/// ids live in the broker), then the legacy gate's pendings.
pub fn decide(id: &str, decision: &str) -> DecideOutcome {
    match global_broker().decide(id, decision) {
        DecideOutcome::NotFound => legacy_decide(id, decision),
        other => other,
    }
}

fn legacy_decide(id: &str, decision: &str) -> DecideOutcome {
    let now = now_secs();
    let mut st = state().write().unwrap();
    let pos = st.pending.iter().position(|p| p.id == id && p.expires_at > now);
    let Some(pos) = pos else {
        return DecideOutcome::NotFound;
    };
    let pending = st.pending.remove(pos);
    match decision {
        // "always" is accepted for compatibility but can no longer
        // persist a rule — the rule lists are fixed — so it grants
        // exactly like allow_once.
        "allow_once" | "always" => {
            st.grants.push(Grant {
                tool: pending.tool,
                expires_at: now + APPROVAL_WINDOW_SECS,
            });
            DecideOutcome::GrantedOnce
        }
        _ => DecideOutcome::Denied,
    }
}

// ---------------------------------------------------------------------------
// Permission broker (Phase 1, DESIGN.md in broker-takeover/)
//
// The broker REPLACES the live policy for the brokered classes only
// (§2): every non-brokered tool keeps the legacy gate behavior above
// byte-identical (which, live, is the disabled gate). Evaluation
// order is HARD: (1) safety floor → immediate deny, (2) exact saved
// grant → auto-allow, (3) park + decision card.
// ---------------------------------------------------------------------------

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sha2::{Digest, Sha256};

/// How long a brokered call parks waiting for the user's decision
/// before it is denied (owner's fixed 15 minutes; supersedes the
/// dormant 600 s window for brokered calls).
pub const BROKER_TIMEOUT_SECS: u64 = 900;

/// The brokered classes of DESIGN §2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrokerClass {
    Shell,
    FileOutsideWorkspace,
    OutboundSend,
    SkillInstall,
    CredentialFill,
    FileWrite,
    BrowserAction,
}

impl BrokerClass {
    pub fn as_str(&self) -> &'static str {
        match self {
            BrokerClass::Shell => "shell",
            BrokerClass::FileOutsideWorkspace => "file_outside_workspace",
            BrokerClass::OutboundSend => "outbound_send",
            BrokerClass::SkillInstall => "skill_install",
            BrokerClass::CredentialFill => "credential_fill",
            BrokerClass::FileWrite => "file_write",
            BrokerClass::BrowserAction => "browser_action",
        }
    }
}

/// A brokered call, classified from its tool name + args (+, for
/// files, the resolved target). `summary` is the class-specific,
/// core-authored card text (DESIGN §2) — never a raw args dump.
#[derive(Debug, Clone)]
pub struct Classified {
    pub class: BrokerClass,
    pub summary: String,
}

const SHELL_TOOLS: &[&str] = &["shell_run", "shell_bg", "process_kill"];

const SKILL_INSTALL_TOOLS: &[&str] = &[
    "install_skill",
    "install_skill_pack",
    "approve_skill",
    "approve_all_staged_skills",
    "reject_skill",
];

const FILE_WRITE_TOOLS: &[&str] = &[
    "file_write",
    "file_edit",
    "file_append",
    "file_copy",
    "file_move",
    "file_delete",
];

/// Explicit outbound-send tools, enumerated from the live registry
/// (`tools/channels.rs` + connectors). The old suffix rule missed
/// most of these (`telegram_send_photo` ends in `_photo`, not
/// `_send`). Message edit/delete, typing indicators and reactions
/// are deliberately NOT sends (DESIGN §2).
const OUTBOUND_SEND_EXACT: &[&str] = &[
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
];

/// Channel families whose `<family>_send_*` / `<family>_post*` /
/// `<family>_publish*` tools are outbound sends. `line`, `zalo` and
/// `whatsapp` have channel adapters server-side but no bot tools
/// today; the family rule covers them the day such a tool lands.
const CHANNEL_SEND_FAMILIES: &[&str] = &[
    "telegram",
    "discord",
    "messenger",
    "slack",
    "line",
    "zalo",
    "whatsapp",
];

fn verb_segment(rest: &str, verb: &str) -> bool {
    rest == verb || rest.starts_with(&format!("{verb}_"))
}

fn is_outbound_send(tool: &str) -> bool {
    if OUTBOUND_SEND_EXACT.contains(&tool) {
        return true;
    }
    for fam in CHANNEL_SEND_FAMILIES {
        if let Some(rest) = tool.strip_prefix(&format!("{fam}_")) {
            if verb_segment(rest, "send")
                || verb_segment(rest, "post")
                || verb_segment(rest, "publish")
            {
                return true;
            }
        }
    }
    false
}

/// SHA-256 (hex) of the call's canonical args: the argument JSON
/// with object keys sorted recursively. Exact-grant identity
/// (DESIGN §2 step 2) — a one-char difference anywhere changes the
/// hash, so a near-miss can never match.
pub fn args_sha256(args: &Value) -> String {
    fn canonical(v: &Value) -> Value {
        match v {
            Value::Object(m) => {
                let sorted: BTreeMap<&String, Value> =
                    m.iter().map(|(k, v)| (k, canonical(v))).collect();
                let mut out = serde_json::Map::new();
                for (k, v) in sorted {
                    out.insert(k.clone(), v);
                }
                Value::Object(out)
            }
            Value::Array(a) => Value::Array(a.iter().map(canonical).collect()),
            other => other.clone(),
        }
    }
    let text = canonical(args).to_string();
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The command string of a shell call (`cmd` wins over its `command`
/// alias, mirroring tools/shell.rs; argv arrays join with spaces).
fn shell_command_string(args: &Value) -> String {
    let raw = args.get("cmd").or_else(|| args.get("command"));
    match raw {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .map(|p| match p {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

fn first_scalar_arg(args: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        match args.get(k) {
            Some(Value::String(s)) if !s.trim().is_empty() => return Some(s.clone()),
            Some(Value::Number(n)) => return Some(n.to_string()),
            _ => {}
        }
    }
    None
}

/// Class-specific, core-authored card summary. `resolved_file` is
/// the canonical outside-workspace target for the file class.
///
/// Secret-egress GĐ0 (audit S17): the summary computed here is the
/// SINGLE source for all three sinks that must never carry a secret
/// value — the pending approval card, the persisted exact grant
/// (`decide` copies the pending's summary), and the audit log
/// (`Broker::audit` writes the classified summary). Scrubbing here,
/// at the one choke point where the summary is computed, covers all
/// three. The Shell arm is the historic leak (it embeds the full
/// command line), but every arm's output passes through the shield:
/// an outbound target URL can carry a secret in its query string
/// just as well. Markers name only the store class, never the value.
pub fn broker_summary(
    class: BrokerClass,
    tool: &str,
    args: &Value,
    resolved_file: Option<&str>,
) -> String {
    let raw = broker_summary_raw(class, tool, args, resolved_file);
    crate::security::shield().redact(&raw).0
}

fn broker_summary_raw(
    class: BrokerClass,
    tool: &str,
    args: &Value,
    resolved_file: Option<&str>,
) -> String {
    match class {
        BrokerClass::Shell => {
            if tool == "process_kill" {
                let pid = first_scalar_arg(args, &["pid", "id"]).unwrap_or_default();
                return format!("process_kill pid {pid}");
            }
            let cmd = shell_command_string(args);
            match args.get("cwd").and_then(Value::as_str) {
                Some(cwd) if !cwd.trim().is_empty() => format!("{cmd} (cwd: {cwd})"),
                _ => cmd,
            }
        }
        BrokerClass::FileOutsideWorkspace => {
            resolved_file.unwrap_or_default().to_string()
        }
        BrokerClass::OutboundSend => {
            let target = first_scalar_arg(
                args,
                &[
                    "to",
                    "chat_id",
                    "channel_id",
                    "user_id",
                    "recipient",
                    "thread_id",
                    "url",
                    "address",
                ],
            );
            match target {
                Some(t) => format!("{tool} \u{2192} {t}"),
                None => tool.to_string(),
            }
        }
        BrokerClass::SkillInstall => {
            let name = first_scalar_arg(args, &["name", "skill", "skill_name", "pack", "id"]);
            match name {
                Some(n) => format!("{tool}: {n}"),
                None => tool.to_string(),
            }
        }
        BrokerClass::CredentialFill => {
            // Hostname ONLY (DESIGN §6): the same normalize_host the
            // vault lookup uses. No host arg → the fill targets the
            // bot's current page, whose host the broker cannot know
            // synchronously; the summary is then EMPTY and the card
            // renders its dedicated no-host wording — a fabricated
            // token is never presented as if it were the hostname.
            args.get("host")
                .and_then(Value::as_str)
                .and_then(crate::tools::browser::normalize_host)
                .unwrap_or_default()
        }
        BrokerClass::FileWrite => {
            let path = first_scalar_arg(args, &["path", "dst", "src"]);
            match path {
                Some(p) => format!("{tool} \u{2192} {p}"),
                None => tool.to_string(),
            }
        }
        BrokerClass::BrowserAction => {
            let target = first_scalar_arg(args, &["ref", "url", "text"]);
            match target {
                Some(v) if tool == "browser_click" => format!("{tool} \u{2192} {v}"),
                _ => tool.to_string(),
            }
        }
    }
}

/// Name-only classification. File tools return `None` here — they
/// need target resolution, which [`Broker::classify_call`] performs.
pub fn classify_by_name(tool: &str) -> Option<BrokerClass> {
    if SHELL_TOOLS.contains(&tool) {
        return Some(BrokerClass::Shell);
    }
    if SKILL_INSTALL_TOOLS.contains(&tool) {
        return Some(BrokerClass::SkillInstall);
    }
    if tool == "browser_fill_saved_login" {
        return Some(BrokerClass::CredentialFill);
    }
    if is_outbound_send(tool) {
        return Some(BrokerClass::OutboundSend);
    }
    None
}

/// Resolve a file tool's targets and decide whether any lands
/// outside the bot's own workspace (but inside the jail). Returns
/// the outside resolved path to summarize, or `None` when the call
/// is not brokered: every target inside the bot's own workspace, or
/// a target escaping the jail entirely (already hard-denied by
/// `resolve_safe` inside the tool — floor, no card, DESIGN §2).
///
/// Reuses the fs module's own canonicalization/jail helpers
/// (`resolve_safe`, `active_root`) rather than duplicating them;
/// like the tools themselves, it reads the turn's bot from the
/// `BOT_FACTORY_CONTEXT` task-local via those helpers.
fn classify_file_target(tool: &str, args: &Value) -> Option<String> {
    let keys: &[&str] = if tool == "file_copy" || tool == "file_move" {
        &["src", "dst"]
    } else {
        &["path"]
    };
    let own = crate::tools::fs::active_root();
    let own = own.canonicalize().unwrap_or(own);
    let mut outside: Option<String> = None;
    for key in keys {
        let Some(raw) = args.get(key).and_then(Value::as_str) else {
            continue;
        };
        let resolved = crate::tools::fs::resolve_safe(raw).ok()?;
        if !resolved.starts_with(&own) {
            let s = resolved.to_string_lossy().into_owned();
            // For copy/move the destination is the target that
            // matters most; a later key overrides an earlier one.
            outside = Some(s);
        }
    }
    outside
}


/// True when every file target resolves successfully INSIDE the
/// bot's own workspace (the reviewed FileWrite class).
fn file_targets_all_inside(tool: &str, args: &Value) -> bool {
    let keys: &[&str] = if tool == "file_copy" || tool == "file_move" { &["src", "dst"] } else { &["path"] };
    let own = crate::tools::fs::active_root();
    let own = own.canonicalize().unwrap_or(own);
    let mut seen = false;
    for key in keys {
        let Some(raw) = args.get(key).and_then(Value::as_str) else { continue };
        seen = true;
        let Ok(resolved) = crate::tools::fs::resolve_safe(raw) else { return false };
        if !resolved.starts_with(&own) { return false; }
    }
    seen
}

// ---------------------------------------------------------------------------
// Safety floor (DESIGN §2 step 1) — shell catastrophic patterns.
// Short and tested, with positive AND negative cases: normal dev
// commands must NOT match. Matching runs on the normalized command
// (lowercased, whitespace-collapsed); tokens split on whitespace
// and shell separators.
// ---------------------------------------------------------------------------

/// Roots whose recursive destruction / permission rewrite is
/// catastrophic. A target matches when, after stripping trailing
/// `/` and `/*`, it equals one of these.
const CATASTROPHIC_ROOTS: &[&str] = &[
    "/", "~", "$home", "${home}", "/home", "/root", "/etc", "/usr", "/var", "/bin", "/sbin",
    "/lib", "/lib64", "/boot", "/proc", "/sys", "/dev",
];

fn normalize_target(tok: &str) -> String {
    let mut t = tok.trim().trim_matches(|c| c == '"' || c == '\'');
    loop {
        if let Some(s) = t.strip_suffix("/*") {
            // "/*" is the root glob itself, not an empty target.
            t = if s.is_empty() { "/" } else { s };
        } else if t.len() > 1 && t.ends_with('/') {
            t = &t[..t.len() - 1];
        } else {
            break;
        }
    }
    t.to_string()
}

fn is_catastrophic_root(tok: &str) -> bool {
    CATASTROPHIC_ROOTS.contains(&normalize_target(tok).as_str())
}

fn token_basename(tok: &str) -> &str {
    tok.rsplit('/').next().unwrap_or(tok)
}

/// True when `rest` (the part after `/dev/`) names a raw block
/// device — never `/dev/null`, `/dev/zero` and friends.
fn is_block_device(rest: &str) -> bool {
    ["sd", "hd", "vd", "xvd", "nvme", "mmcblk", "disk", "loop"]
        .iter()
        .any(|p| rest.starts_with(p))
}

fn shell_tokens(cmd: &str) -> Vec<String> {
    let lower = cmd.to_lowercase();
    lower
        .split(|c: char| {
            c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')' | '`' | '<' | '>')
        })
        .map(|t| t.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
        .filter(|t| !t.is_empty())
        .collect()
}

/// The catastrophic floor for shell calls. Returns the floor rule
/// id on a match. Only `shell_run`/`shell_bg` carry a command
/// string; `process_kill` is never floored by this list.
pub fn shell_floor_rule(tool: &str, args: &Value) -> Option<&'static str> {
    if tool != "shell_run" && tool != "shell_bg" {
        return None;
    }
    let cmd = shell_command_string(args);
    if cmd.trim().is_empty() {
        return None;
    }
    // Fork bomb: `:(){ :|:& };:` — compare with whitespace removed.
    let compact: String = cmd.chars().filter(|c| !c.is_whitespace()).collect();
    let compact = compact.to_lowercase();
    if compact.contains(":(){") && compact.contains(":|:&") {
        return Some("floor.shell.fork_bomb");
    }
    // Redirection straight onto a block device (`… > /dev/sda`):
    // checked on the raw string because the tokenizer splits the
    // `>` away — a bare `/dev/sda` argument (a read, e.g.
    // `dd if=/dev/sda of=img`) must NOT match.
    {
        let lower = cmd.to_lowercase();
        let mut rest = lower.as_str();
        while let Some(pos) = rest.find('>') {
            let after = rest[pos + 1..].trim_start_matches(['>', ' ', '\t']);
            if let Some(dev) = after.strip_prefix("/dev/") {
                let dev_name: String = dev
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric())
                    .collect();
                if is_block_device(&dev_name) {
                    return Some("floor.shell.raw_block_device_write");
                }
            }
            rest = &rest[pos + 1..];
        }
    }
    let tokens = shell_tokens(&cmd);
    let has_token = |pred: &dyn Fn(&str) -> bool| tokens.iter().any(|t| pred(t));
    // Disk format / wipe.
    if has_token(&|t| {
        let b = token_basename(t);
        b == "wipefs" || b == "mkfs" || b.starts_with("mkfs.")
    }) {
        return Some("floor.shell.disk_format");
    }
    // Host shutdown / reboot.
    if has_token(&|t| {
        matches!(token_basename(t), "shutdown" | "reboot" | "poweroff" | "halt")
    }) {
        return Some("floor.shell.host_power");
    }
    for (i, t) in tokens.iter().enumerate() {
        let base = token_basename(t);
        // init 0 / init 6, systemctl poweroff/reboot/halt.
        if base == "init"
            && matches!(tokens.get(i + 1).map(|n| n.as_str()), Some("0") | Some("6"))
        {
            return Some("floor.shell.host_power");
        }
        if base == "systemctl"
            && tokens
                .get(i + 1)
                .map(|n| matches!(n.as_str(), "poweroff" | "reboot" | "halt"))
                .unwrap_or(false)
        {
            return Some("floor.shell.host_power");
        }
        // Raw block-device write: dd of=/dev/<block>, shred /dev/<block>,
        // or a redirection straight onto a block device.
        if base == "dd" {
            for t2 in &tokens[i + 1..] {
                if let Some(dev) = t2.strip_prefix("of=/dev/") {
                    if is_block_device(dev) {
                        return Some("floor.shell.raw_block_device_write");
                    }
                }
            }
        }
        if base == "shred" || base == "tee" {
            for t2 in &tokens[i + 1..] {
                if let Some(dev) = t2.strip_prefix("/dev/") {
                    if is_block_device(dev) {
                        return Some("floor.shell.raw_block_device_write");
                    }
                }
            }
        }
        // Recursive rm / chmod / chown aimed at a catastrophic root.
        if base == "rm" || base == "chmod" || base == "chown" {
            let rest = &tokens[i + 1..];
            let recursive = rest.iter().any(|f| {
                f == "--recursive"
                    || (f.starts_with('-')
                        && !f.starts_with("--")
                        && f[1..].chars().any(|c| c == 'r' || c == 'R'))
            });
            if recursive && rest.iter().any(|t| is_catastrophic_root(t)) {
                return Some(if base == "rm" {
                    "floor.shell.rm_recursive_root"
                } else {
                    "floor.shell.recursive_chmod_system_root"
                });
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Broker persistence: exact grants in approvals.json + decision
// audit in approval-decisions.jsonl (DESIGN §4).
// ---------------------------------------------------------------------------

/// One persisted exact grant (DESIGN §2 step 2): created ONLY by a
/// card decision of `allow_remember`, keyed by
/// `(bot_id, tool, sha256(canonical args))`, revocable by id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokerGrant {
    pub id: String,
    pub bot_id: String,
    pub tool: String,
    pub args_sha256: String,
    pub summary: String,
    pub created_at: u64,
}

/// The on-disk shape of `$BOOM_HOME/approvals.json`: the legacy rule
/// fields plus the additive `grants` array. Files written before
/// the broker existed have no `grants` field and load with zero
/// grants (Amendment A).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ApprovalsFile {
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    allow_always: Vec<String>,
    #[serde(default)]
    ask_first: Vec<String>,
    #[serde(default)]
    grants: Vec<BrokerGrant>,
    #[serde(default)]
    auto_review: Option<AutoReviewConfig>,
}

impl Default for ApprovalsFile {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_always: Vec::new(),
            ask_first: Vec::new(),
            grants: Vec::new(),
            auto_review: None,
        }
    }
}

/// Load the approvals file for the broker. A missing file is an
/// empty file; a file that exists but cannot be read or parsed is
/// an ERROR — the broker treats unreadable state as a floor deny
/// (fail-closed, DESIGN §2 step 1), never as "no grants".
fn load_approvals_file(path: &std::path::Path) -> Result<ApprovalsFile, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|e| format!("approvals file {} is not valid JSON: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ApprovalsFile::default()),
        Err(e) => Err(format!("cannot read approvals file {}: {e}", path.display())),
    }
}

/// Persist the approvals file with `grants`, preserving whatever
/// rule fields the file already carries. Written 0600 like every
/// other owner-only file in $BOOM_HOME.
fn write_approvals_file(path: &std::path::Path, file: &ApprovalsFile) -> Result<(), String> {
    let body = serde_json::to_string_pretty(file)
        .map_err(|e| format!("cannot encode approvals file: {e}"))?;
    atomic_write_at(path, &body)
}

fn save_approvals_file(path: &std::path::Path, grants: &[BrokerGrant]) -> Result<(), String> {
    // Fail closed, mirroring load_approvals_file's contract: a file
    // that exists but cannot be parsed must NOT be silently replaced
    // with defaults + the new grants — that would destroy the rule
    // fields and Auto Review config it carries (and the evidence
    // needed to recover them). The broker already treats unreadable
    // state as a floor deny; persisting over it stays an error.
    let mut file = load_approvals_file(path)?;
    file.grants = grants.to_vec();
    write_approvals_file(path, &file)
}

/// Load the stored Auto Review config (missing field = disabled).
pub fn load_auto_review_at(path: &std::path::Path) -> AutoReviewConfig {
    load_approvals_file(path)
        .ok()
        .and_then(|f| f.auto_review)
        .unwrap_or_default()
        .clamped()
}

/// Persist an Auto Review config, preserving grants + rule fields.
pub fn save_auto_review_at(
    path: &std::path::Path,
    cfg: AutoReviewConfig,
) -> Result<AutoReviewConfig, String> {
    let cfg = cfg.validated()?;
    let mut file = load_approvals_file(path)?;
    file.auto_review = Some(cfg.clone());
    write_approvals_file(path, &file)?;
    Ok(cfg)
}

/// GET payload for the auto-review routes (production broker).
pub fn auto_review_snapshot() -> Value { global_broker().auto_review_snapshot() }
/// PUT handler for the auto-review routes (production broker).
pub fn save_auto_review(cfg: AutoReviewConfig) -> Result<Value, String> { global_broker().save_auto_review(cfg) }

pub fn audit_path() -> PathBuf {
    boom_home_dir().join("approval-decisions.jsonl")
}

/// Append one audit line, `usage.rs` style: best-effort, a failed
/// write never fails the turn, and the DECISION path never depends
/// on the write.
fn append_audit_at(path: &std::path::Path, line: &Value) {
    let Ok(text) = serde_json::to_string(line) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    // Secret-egress Phase 0 (audit S17): the audit log can embed shell
    // command strings, so the file is owner-only — 0600 from creation,
    // and tightened on every append when a pre-existing file has
    // looser permissions (one chmod per append is cheap next to the
    // write itself). No-op on non-unix.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    if let Ok(mut f) = options.open(path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        let _ = writeln!(f, "{text}");
    }
}

/// Where the broker reads/writes. Production values come from
/// `$BOOM_HOME`; tests inject temp paths + a short timeout.
#[derive(Clone)]
pub struct BrokerEnv {
    pub approvals_path: PathBuf,
    pub audit_path: PathBuf,
    pub browser_permissions_path: PathBuf,
    pub timeout: Duration,
    pub reviewer: Option<Arc<dyn Reviewer>>,
    pub providers_path: PathBuf,
}

impl BrokerEnv {
    pub fn production() -> Self {
        let home = boom_home_dir();
        let providers_path = home.join("providers.json");
        Self {
            approvals_path: home.join("approvals.json"),
            audit_path: home.join("approval-decisions.jsonl"),
            browser_permissions_path: home.join("browser-permissions.json"),
            timeout: Duration::from_secs(BROKER_TIMEOUT_SECS),
            reviewer: Some(Arc::new(super::auto_review::ProductionReviewer {
                providers_path: providers_path.clone(),
            }) as Arc<dyn Reviewer>),
            providers_path,
        }
    }
}

/// The user's decision on a parked request, delivered over the
/// pending's oneshot. `DenyTurnEnd` is the broker's own resolution
/// when the owning turn ends (Stop / completion / teardown) — it
/// audits with source `turn_end`, not `user`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    AllowOnce,
    AllowRemember,
    Deny,
    DenyTurnEnd,
}

/// A parked brokered call (DESIGN §3). The sender is taken by
/// whichever resolution path fires first; the entry is removed from
/// the pending list at the same moment.
struct PendingBroker {
    id: String,
    bot_id: String,
    session_id: String,
    tool: String,
    class: BrokerClass,
    /// `"broker"` or `"consent"` (DESIGN §6).
    kind: &'static str,
    summary: String,
    args_sha256: String,
    created_at: u64,
    expires_at: u64,
    sender: Option<tokio::sync::oneshot::Sender<Decision>>,
    review: Option<Value>,
}

enum GrantStore {
    NotLoaded,
    Ready(Vec<BrokerGrant>),
    /// The approvals file exists but is unreadable/corrupt: every
    /// brokered evaluation floor-denies until it is fixed.
    Broken(String),
}

#[derive(Default)]
struct BrokerInner {
    pending: Vec<PendingBroker>,
    grants: GrantStore,
    /// (bot_id, turn_key) pairs whose credential-fill consent has
    /// been granted for the rest of that turn (DESIGN §6).
    consented: HashSet<(String, String)>,
    /// ALLOW cache: (bot, tool, args sha) -> (cached at, verdict,
    /// ruleset hash the verdict was judged under). Fix 2
    /// (2026-11-03): the hash is validated on every hit — ANY
    /// ruleset change (text edit, effect flip, delete, add)
    /// invalidates the entry, because the reviewer judged the call
    /// under the rules as they stood when it ran.
    review_cache: std::collections::HashMap<(String, String, String), (std::time::Instant, ReviewVerdict, String)>,
    seq: u64,
}

impl Default for GrantStore {
    fn default() -> Self {
        GrantStore::NotLoaded
    }
}

/// The permission broker: owns the parked pendings, the exact
/// grants and the per-turn consent set for one environment. The
/// production instance is a process global ([`global_broker`]);
/// tests construct their own against temp paths.
pub struct Broker {
    env: BrokerEnv,
    inner: Mutex<BrokerInner>,
}

impl Broker {
    pub fn new(env: BrokerEnv) -> Self {
        Self {
            env,
            inner: Mutex::new(BrokerInner::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BrokerInner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Load the persisted grants on first use. `Err` carries the
    /// reason the store is broken (floor-deny territory).
    fn ensure_grants(&self, inner: &mut BrokerInner) -> Result<(), String> {
        match &inner.grants {
            GrantStore::Ready(_) => Ok(()),
            GrantStore::Broken(e) => Err(e.clone()),
            GrantStore::NotLoaded => match load_approvals_file(&self.env.approvals_path) {
                Ok(file) => {
                    inner.grants = GrantStore::Ready(file.grants);
                    Ok(())
                }
                Err(e) => {
                    inner.grants = GrantStore::Broken(e.clone());
                    Err(e)
                }
            },
        }
    }

    fn find_grant(inner: &BrokerInner, bot_id: &str, tool: &str, sha: &str) -> Option<BrokerGrant> {
        match &inner.grants {
            GrantStore::Ready(grants) => grants
                .iter()
                .find(|g| g.bot_id == bot_id && g.tool == tool && g.args_sha256 == sha)
                .cloned(),
            _ => None,
        }
    }

    /// Persist the full grant list; the in-memory store is updated
    /// by the caller only on success.
    fn persist_grants(&self, grants: &[BrokerGrant]) -> Result<(), String> {
        save_approvals_file(&self.env.approvals_path, grants)
    }

    /// The persisted grants (empty when the store is broken — the
    /// snapshot also reports the error; see [`Broker::snapshot`]).
    pub fn grants_snapshot(&self) -> Vec<BrokerGrant> {
        let mut inner = self.lock();
        let _ = self.ensure_grants(&mut inner);
        match &inner.grants {
            GrantStore::Ready(g) => g.clone(),
            _ => Vec::new(),
        }
    }

    /// Revoke one grant by id (`POST /api/approvals/revoke`).
    /// `false` when no such grant exists or the store is broken.
    pub fn revoke_grant(&self, grant_id: &str) -> bool {
        let mut inner = self.lock();
        if self.ensure_grants(&mut inner).is_err() {
            return false;
        }
        let GrantStore::Ready(grants) = &mut inner.grants else {
            return false;
        };
        let Some(pos) = grants.iter().position(|g| g.id == grant_id) else {
            return false;
        };
        let next: Vec<BrokerGrant> = grants
            .iter()
            .filter(|g| g.id != grant_id)
            .cloned()
            .collect();
        if self.persist_grants(&next).is_err() {
            return false;
        }
        grants.remove(pos);
        true
    }

    /// Write one audit event (DESIGN §4). Fields are exactly the
    /// spec's set; `summary` follows §2 (class summary only, never
    /// raw args, never a credential value).
    ///
    /// IDEA 1 trace (additive): when the acting turn belongs to a
    /// durable ticket, the line also carries `ticket_id`, resolved
    /// by session through the installed ticket store. For
    /// non-ticket turns the field is ABSENT — the line shape stays
    /// byte-compatible with the pre-ticket format.
    #[allow(clippy::too_many_arguments)]
    fn audit(
        &self,
        event: &str,
        request_id: &str,
        bot_id: &str,
        session_id: &str,
        tool: &str,
        class: BrokerClass,
        summary: &str,
        source: &str,
        decision: &str,
        extra: Option<Value>,
    ) {
        let mut line = json!({
            "ts": now_secs(),
            "event": event,
            "request_id": request_id,
            "bot_id": bot_id,
            "session_id": session_id,
            "tool": tool,
            "class": class.as_str(),
            "summary": summary,
            "source": source,
            "decision": decision,
        });
        if let Some(ticket_id) = super::tickets::ticket_id_for_session(session_id) {
            if let Some(obj) = line.as_object_mut() {
                obj.insert("ticket_id".to_string(), json!(ticket_id));
            }
        }
        if let (Some(extra), Some(obj)) = (extra, line.as_object_mut()) {
            if let Some(extra_obj) = extra.as_object() {
                for (k, v) in extra_obj {
                    obj.insert(k.clone(), v.clone());
                }
            }
        }
        append_audit_at(&self.env.audit_path, &line);
    }
}

/// The production broker (one per process, `$BOOM_HOME`-backed).
pub fn global_broker() -> Arc<Broker> {
    static BROKER: OnceLock<Arc<Broker>> = OnceLock::new();
    BROKER
        .get_or_init(|| Arc::new(Broker::new(BrokerEnv::production())))
        .clone()
}

/// Resolve every parked pending of one turn to Deny (turn end /
/// Stop / teardown — DESIGN §3). Called by the wiring layer after
/// each turn; parked calls inside the loop also self-resolve on
/// cancel/drop, so this is the belt-and-braces path for detached
/// work (background subagents) that outlives its parent turn.
pub fn deny_turn_pendings(bot_id: &str, session_id: &str) -> usize {
    global_broker().deny_turn_pendings(bot_id, session_id)
}

/// Resolve every parked pending of a bot that is being deleted to
/// Deny (see `Broker::deny_bot_pendings`). Belt-and-braces alongside
/// the desktop's orphan rendering: a pending that somehow outlives
/// this (e.g. parked between the roster read and the delete) still
/// renders in any open DM under its now-unknown bot id.
pub fn deny_bot_pendings(bot_id: &str) -> usize {
    global_broker().deny_bot_pendings(bot_id)
}

/// Session ids with a live parked pending on the production broker
/// (the ticket pump's blocked-reconciliation input).
pub fn pending_session_ids() -> Vec<String> {
    global_broker().pending_session_ids()
}

/// One live parked pending, as seen by park observers (group-parity
/// BITE 1b): the request id is the park EPISODE's identity — the
/// dedup key for "one visible entry per park" — and `class` is the
/// brokered class string ([`BrokerClass::as_str`], e.g. `"shell"`).
/// Carries no summary and no args: an observer naming what a turn
/// waits on never needs (and must never surface) the call's payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerPendingInfo {
    pub id: String,
    pub bot_id: String,
    pub session_id: String,
    pub tool: String,
    pub class: String,
}

/// Live parked pendings of one session on the production broker —
/// the detailed form of [`pending_session_ids`] for observers that
/// must name the waiting bot and the class it waits on.
pub fn pending_for_session(session_id: &str) -> Vec<BrokerPendingInfo> {
    global_broker().pending_for_session(session_id)
}

/// The browser-permissions floor for credential fills (DESIGN §2
/// step 1): the same file and semantics `tools/browser.rs`
/// enforces — missing file/key allows, `"deny"` for `fill_login`
/// denies, invalid JSON denies.
fn browser_fill_floor(env: &BrokerEnv) -> Option<&'static str> {
    let text = match std::fs::read_to_string(&env.browser_permissions_path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return Some("floor.browser_permissions_unreadable"),
    };
    let rules: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => return Some("floor.browser_permissions_invalid"),
    };
    let denied = rules
        .get("fill_login")
        .and_then(Value::as_str)
        .map(|v| v.trim().eq_ignore_ascii_case("deny"))
        .unwrap_or(false);
    if denied {
        Some("floor.browser_permission_fill_login_deny")
    } else {
        None
    }
}

/// RAII guard for a parked call: if the parked future is DROPPED
/// (turn task aborted, client disconnect, runtime teardown) while
/// its pending is still registered, the pending is resolved as a
/// turn-end deny and audited — a parked card never outlives its
/// turn (DESIGN §3).
struct ParkGuard<'a> {
    broker: &'a Broker,
    id: String,
    bot_id: String,
    session_id: String,
    tool: String,
    class: BrokerClass,
    summary: String,
    armed: bool,
}

impl Drop for ParkGuard<'_> {
    fn drop(&mut self) {
        if self.armed && self.broker.remove_pending(&self.id) {
            self.broker.audit(
                "turn_ended",
                &self.id,
                &self.bot_id,
                &self.session_id,
                &self.tool,
                self.class,
                &self.summary,
                "turn_end",
                "deny",
                None,
            );
            // IDEA 1 blocked wiring: this park is gone; if it was
            // the session's last live park, its ticket unblocks.
            self.broker.unblock_if_session_clear(&self.session_id);
        }
    }
}

enum ReviewRun {
    Disabled,
    Verdict { verdict: ReviewVerdict, cfg: AutoReviewConfig },
    Failure { cfg: AutoReviewConfig },
}

enum ParkOutcome {
    Decided(Decision),
    Timeout,
    TurnEnded,
}

// ---------------------------------------------------------------------------
// Phase 5 — typed-password consent gate mapping (DESIGN-SIGNAL §1a
// step 2). Pure: a probe result in, a gate decision out; unit-tested
// without a sidecar.
// ---------------------------------------------------------------------------

/// What the approval gate does with one `browser_type` call after
/// probing its targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeGateDecision {
    /// No target needs consent: the call continues into the
    /// existing classify_call path unchanged (which does not broker
    /// browser_type, so ordinary typing keeps the legacy gate's
    /// byte-identical behavior — no pending, no audit line).
    NotGated,
    /// At least one target is a password field (or undeterminable
    /// inside a form that has one): route through the EXISTING
    /// CredentialFill consent evaluation with this hostname summary
    /// (normalize_host of the page URL, or "" — the exact
    /// vault-path treatment).
    Consent { summary: String },
    /// A target's class could not be determined and cannot be
    /// excused: the check denies fail-closed (audited floor_denied,
    /// floor.field_class_undetermined). Never a wave-through, never
    /// a spurious card.
    Undetermined,
}

/// Map one [`crate::tools::browser::TypeTargetProbe`] to a gate
/// decision, exactly per DESIGN-SIGNAL §1a step 2:
/// * any ref classified `password` → Consent;
/// * any ref `unknown` whose form contains a password field →
///   Consent (fail-closed for the undeterminable case);
/// * refs `unknown` ONLY because `bad_ref` / no live page are
///   ignored — the fill cannot execute (resolveRef fails BAD_REF; a
///   cold bot has no refs at all), so no keystroke can occur
///   ungated;
/// * all refs `other` → NotGated (OTP / one-time-code fields are
///   `other` by the sidecar's class rules — never gated);
/// * any other `unknown` (or an unrecognized class token) with no
///   consent trigger → Undetermined. Consent wins over Undetermined
///   when both appear: the card is the stricter, user-visible path,
///   and the sidecar's dispatch re-check still refuses any
///   password field the consent did not cover.
pub fn type_gate_decision(probe: &crate::tools::browser::TypeTargetProbe) -> TypeGateDecision {
    let mut consent = false;
    let mut undetermined = false;
    for f in &probe.fields {
        match f.class.as_str() {
            "password" => consent = true,
            "other" => {}
            "unknown" => {
                if f.form_has_password {
                    consent = true;
                } else if !matches!(f.reason.as_deref(), Some("bad_ref") | Some("no_live_page")) {
                    undetermined = true;
                }
            }
            _ => undetermined = true,
        }
    }
    if consent {
        let summary = probe
            .url
            .as_deref()
            .and_then(crate::tools::browser::normalize_host)
            .unwrap_or_default();
        return TypeGateDecision::Consent { summary };
    }
    if undetermined {
        return TypeGateDecision::Undetermined;
    }
    TypeGateDecision::NotGated
}

impl Broker {
    /// Classify one call (DESIGN §2). `None` = not brokered; the
    /// caller falls back to the legacy gate, byte-identical.
    pub fn classify_call(&self, tool: &str, args: &Value) -> Option<Classified> {
        if let Some(class) = classify_by_name(tool) {
            return Some(Classified {
                class,
                summary: broker_summary(class, tool, args, None),
            });
        }
        if FILE_WRITE_TOOLS.contains(&tool) {
            let outside = classify_file_target(tool, args)?;
            return Some(Classified {
                class: BrokerClass::FileOutsideWorkspace,
                summary: broker_summary(
                    BrokerClass::FileOutsideWorkspace,
                    tool,
                    args,
                    Some(&outside),
                ),
            });
        }
        None
    }

    /// Audit the Phase 5 fail-closed deny for a `browser_type`
    /// call whose target field class could not be determined
    /// (probe transport failure, or an `unknown` verdict that is
    /// neither bad-ref/no-page nor resolvable to a form verdict —
    /// DESIGN-SIGNAL §1a). Class credential_fill, summary "" (no
    /// hostname is asserted for a fill that never verified its
    /// target), floor_rule `floor.field_class_undetermined`.
    pub fn floor_deny_type_probe(&self, ident: &TurnIdentity, tool: &str) {
        let request_id = {
            let mut inner = self.lock();
            inner.seq += 1;
            format!("brok_{}_{}", now_secs(), inner.seq)
        };
        self.audit(
            "floor_denied",
            &request_id,
            &ident.bot_id,
            &ident.session_id,
            tool,
            BrokerClass::CredentialFill,
            "",
            "floor",
            "deny",
            Some(json!({ "floor_rule": "floor.field_class_undetermined" })),
        );
    }

    /// Audit a secret-egress interception (GĐ1 Lớp 1): same field
    /// shape as [`Broker::audit`], class `secret_egress`, and the
    /// summary/store_class carry ONLY the store label — never the
    /// value, the matched substring, or its length.
    pub fn audit_secret_egress(
        &self,
        request_id: &str,
        ident: &TurnIdentity,
        tool: &str,
        store: crate::security::StoreClass,
    ) {
        let mut line = json!({
            "ts": now_secs(),
            "event": "secret_egress",
            "request_id": request_id,
            "bot_id": ident.bot_id,
            "session_id": ident.session_id,
            "tool": tool,
            "class": "secret_egress",
            "summary": format!("blocked: outbound content contains a known {} secret", store.label()),
            "source": "secret_shield",
            "decision": "deny",
            "store_class": store.label(),
        });
        // IDEA 1 trace (additive, same rule as `audit`): stamp the
        // ticket id when this turn belongs to a ticket; absent
        // otherwise.
        if let Some(ticket_id) = super::tickets::ticket_id_for_session(&ident.session_id) {
            if let Some(obj) = line.as_object_mut() {
                obj.insert("ticket_id".to_string(), json!(ticket_id));
            }
        }
        append_audit_at(&self.env.audit_path, &line);
    }


    // ---- Auto Review integration -------------------------------------
    /// Config/effective snapshot for the auto-review routes.
    pub fn auto_review_snapshot(&self) -> Value {
        let cfg = load_auto_review_at(&self.env.approvals_path);
        let (prov, model) = effective_pair(&self.env.providers_path, &cfg);
        json!({
            "enabled": cfg.enabled,
            "provider_id": cfg.provider_id,
            "model": cfg.model,
            "timeout_secs": cfg.timeout_secs,
            "rules": cfg.rules,
            "effective_provider": prov,
            "effective_model": model,
        })
    }

    pub fn save_auto_review(&self, cfg: AutoReviewConfig) -> Result<Value, String> {
        save_auto_review_at(&self.env.approvals_path, cfg)?;
        Ok(self.auto_review_snapshot())
    }

    fn audit_review(&self, request_id: &str, ident: &TurnIdentity, tool: &str, class: BrokerClass, summary: &str, source: &str, decision: &str, verdict: Option<&ReviewVerdict>, model_label: &str, cfg: &AutoReviewConfig) {
        // Deny citations are recorded explicitly, not just as one id
        // among the cited rules: a vetoed allow must be auditable as
        // vetoed (Fix 1, 2026-11-03).
        let deny_cited: Vec<String> = verdict
            .map(|v| {
                v.rule_ids
                    .iter()
                    .filter(|id| cfg.rule_by_id(id).map(|r| r.effect == "deny").unwrap_or(false))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let extra = json!({
            "review_verdict": verdict.map(|v| v.verdict.as_str()),
            "review_reason": verdict.map(|v| v.reason.clone()).unwrap_or_default(),
            "review_rules": verdict.map(|v| v.rule_ids.clone()).unwrap_or_default(),
            "review_deny_rules": deny_cited,
            "review_model": model_label,
        });
        self.audit("auto_review", request_id, &ident.bot_id, &ident.session_id, tool, class, summary, source, decision, Some(extra));
    }

    fn review_annotation(verdict: &ReviewVerdict, cfg: &AutoReviewConfig) -> Value {
        let texts: Vec<String> = verdict.rule_ids.iter().filter_map(|id| cfg.rule_by_id(id).map(|r| r.text.clone())).collect();
        // The deny citation must be VISIBLE on the parked card, not
        // buried as one rule text among the cited allow rules.
        let deny_texts: Vec<String> = verdict
            .rule_ids
            .iter()
            .filter_map(|id| cfg.rule_by_id(id).filter(|r| r.effect == "deny").map(|r| r.text.clone()))
            .collect();
        json!({"status": "ok", "verdict": verdict.verdict.as_str(), "reason": verdict.reason, "rules": texts, "deny_cited": !deny_texts.is_empty(), "deny_rules": deny_texts})
    }

    /// Fix 1 (2026-11-03): does this verdict cite ANY rule that
    /// currently resolves to `effect == "deny"`? Such a citation
    /// vetoes an ALLOW release at every release-validation point
    /// (brokered evaluate AND evaluate_reviewed), on fresh verdicts
    /// AND cache hits — the check runs against the CURRENT stored
    /// config, which run_review loads fresh for every call.
    /// Fix 2 (2026-11-03): hash of the WHOLE ruleset (each rule's
    /// id, text, effect and auto_approve, in stored order).
    /// Granularity choice: whole-ruleset, not just the cited rules —
    /// simpler, and strictly safer with a 120s TTL: a verdict was
    /// produced by a reviewer that saw the entire ruleset in its
    /// prompt, so any change to it (even to an uncited rule, whose
    /// edit could have changed which rules the reviewer would cite
    /// on a fresh run) invalidates cached verdicts. The cost is a
    /// few extra fresh reviews after any rule edit, which is the
    /// correct trade for a security cache.
    fn ruleset_hash(cfg: &AutoReviewConfig) -> String {
        let mut material = String::new();
        for r in &cfg.rules {
            material.push_str(&r.id);
            material.push('\0');
            material.push_str(&r.text);
            material.push('\0');
            material.push_str(&r.effect);
            material.push('\0');
            material.push_str(if r.auto_approve { "1" } else { "0" });
            material.push('\n');
        }
        let digest = Sha256::digest(material.as_bytes());
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn review_has_deny_citation(verdict: &ReviewVerdict, cfg: &AutoReviewConfig) -> bool {
        verdict
            .rule_ids
            .iter()
            .any(|id| cfg.rule_by_id(id).map(|r| r.effect == "deny").unwrap_or(false))
    }

    fn unavailable_annotation() -> Value { json!({"status": "unavailable"}) }

    /// Run the reviewer (or serve an ALLOW cache hit). Audits exactly
    /// one `auto_review` line when a review actually ran/failed/was
    /// served from cache; Disabled audits nothing.
    async fn run_review(&self, ident: &TurnIdentity, tool: &str, class: BrokerClass, summary: &str, sha: &str, request_id: &str) -> ReviewRun {
        let cfg = load_auto_review_at(&self.env.approvals_path);
        if !cfg.enabled {
            return ReviewRun::Disabled;
        }
        let model_label = effective_model_label(&self.env.providers_path, &cfg);
        let ruleset_hash = Self::ruleset_hash(&cfg);
        // Cache: ALLOW verdicts only, 120s TTL, and ONLY when the
        // ruleset hash matches the current ruleset (Fix 2) — a
        // verdict judged under edited rule text is not a verdict
        // about the current rules.
        {
            let inner = self.lock();
            if let Some((at, v, h)) = inner.review_cache.get(&(ident.bot_id.clone(), tool.to_string(), sha.to_string())) {
                if at.elapsed() < Duration::from_secs(120) && v.verdict == ReviewVerdictKind::Allow && *h == ruleset_hash {
                    let v = v.clone();
                    drop(inner);
                    self.audit_review(request_id, ident, tool, class, summary, "auto_review_cache", "allow", Some(&v), &model_label, &cfg);
                    return ReviewRun::Verdict { verdict: v, cfg };
                }
            }
        }
        let Some(reviewer) = self.env.reviewer.clone() else {
            self.audit_review(request_id, ident, tool, class, summary, "auto_review", "unavailable", None, &model_label, &cfg);
            return ReviewRun::Failure { cfg };
        };
        let input = ReviewInput { bot_id: ident.bot_id.clone(), tool: tool.to_string(), class: class.as_str().to_string(), summary: summary.to_string() };
        let outcome = tokio::time::timeout(Duration::from_secs(cfg.timeout_secs), reviewer.review(&input, &cfg)).await;
        match outcome {
            Ok(Ok(v)) => {
                let v = v.sanitized();
                // A deny-cited ALLOW is vetoed at release time; it
                // must not be (re)cached as a releasable allow.
                if v.verdict == ReviewVerdictKind::Allow && !Self::review_has_deny_citation(&v, &cfg) {
                    self.lock().review_cache.insert((ident.bot_id.clone(), tool.to_string(), sha.to_string()), (std::time::Instant::now(), v.clone(), ruleset_hash.clone()));
                }
                self.audit_review(request_id, ident, tool, class, summary, "auto_review", v.verdict.as_str(), Some(&v), &model_label, &cfg);
                ReviewRun::Verdict { verdict: v, cfg }
            }
            Ok(Err(_f)) => {
                self.audit_review(request_id, ident, tool, class, summary, "auto_review", "unavailable", None, &model_label, &cfg);
                ReviewRun::Failure { cfg }
            }
            Err(_) => {
                self.audit_review(request_id, ident, tool, class, summary, "auto_review", "unavailable", None, &model_label, &cfg);
                ReviewRun::Failure { cfg }
            }
        }
    }

    fn review_allows_release(verdict: &ReviewVerdict, cfg: &AutoReviewConfig) -> bool {
        // Deny-citation veto (Fix 1): ANY cited deny-effect rule
        // vetoes the release, even alongside a cited
        // allow+auto_approve rule. This is the release-validation
        // point for the brokered path, so it covers fresh verdicts
        // and cache hits alike (both arrive via run_review with the
        // current config).
        if Self::review_has_deny_citation(verdict, cfg) {
            return false;
        }
        verdict.rule_ids.iter().any(|id| cfg.rule_by_id(id).map(|r| r.effect == "allow" && r.auto_approve).unwrap_or(false))
    }

    /// Reviewed-but-not-brokered classes (FileWrite / BrowserAction):
    /// shield → review → allow Ok / deny Err / ask park / failure per class.
    pub async fn evaluate_reviewed(&self, ident: &TurnIdentity, tool: &str, args: &Value, classified: &Classified, cancel: Option<Arc<crate::harness::cancel::CancelSignal>>) -> Result<(), String> {
        let class = classified.class;
        let summary = classified.summary.clone();
        let sha = args_sha256(args);
        let request_id = { let mut inner = self.lock(); inner.seq += 1; format!("brok_{}_{}", now_secs(), inner.seq) };
        if let Some(store) = crate::security::shield().first_hit(&args.to_string()) {
            self.audit_secret_egress(&request_id, ident, tool, store);
            return Err(format!("blocked: outbound content contains a known {} secret (secret_egress); tool '{tool}' was not executed.", store.label()));
        }
        match self.run_review(ident, tool, class, &summary, &sha, &request_id).await {
            ReviewRun::Disabled => Ok(()),
            ReviewRun::Verdict { verdict, cfg } => match verdict.verdict {
                // Deny-citation veto (Fix 1): an ALLOW citing any
                // deny-effect rule parks with the annotation (which
                // surfaces the deny rule) instead of releasing.
                ReviewVerdictKind::Allow if Self::review_has_deny_citation(&verdict, &cfg) => self.park(ident, tool, args, classified, "broker", request_id, cancel, Some(Self::review_annotation(&verdict, &cfg))).await,
                ReviewVerdictKind::Allow => Ok(()),
                ReviewVerdictKind::Deny => Err(format!("auto review denied this call: {} (tool '{tool}' was not executed)", verdict.reason)),
                ReviewVerdictKind::Ask => self.park(ident, tool, args, classified, "broker", request_id, cancel, Some(Self::review_annotation(&verdict, &cfg))).await,
            },
            ReviewRun::Failure { .. } => {
                if class == BrokerClass::FileWrite {
                    Ok(())
                } else {
                    self.park(ident, tool, args, classified, "broker", request_id, cancel, Some(Self::unavailable_annotation())).await
                }
            }
        }
    }

    /// Classify a reviewed-but-not-brokered call, or None.
    pub fn classify_reviewed_call(&self, tool: &str, args: &Value) -> Option<Classified> {
        if tool == "browser_click" || tool == "browser_type" {
            return Some(Classified { class: BrokerClass::BrowserAction, summary: broker_summary(BrokerClass::BrowserAction, tool, args, None) });
        }
        if FILE_WRITE_TOOLS.contains(&tool) && file_targets_all_inside(tool, args) {
            return Some(Classified { class: BrokerClass::FileWrite, summary: broker_summary(BrokerClass::FileWrite, tool, args, None) });
        }
        None
    }

    /// Evaluate one brokered call in the HARD order of DESIGN §2:
    /// floor → exact grant → park. `Ok(())` = the call may proceed.
    pub async fn evaluate(
        &self,
        ident: &TurnIdentity,
        tool: &str,
        args: &Value,
        classified: &Classified,
        cancel: Option<Arc<crate::harness::cancel::CancelSignal>>,
    ) -> Result<(), String> {
        let class = classified.class;
        let summary = classified.summary.clone();
        let sha = args_sha256(args);
        let request_id = {
            let mut inner = self.lock();
            inner.seq += 1;
            format!("brok_{}_{}", now_secs(), inner.seq)
        };
        // Secret-egress GĐ1 (design §3.2 Lớp 1, egress): a known-value
        // hit anywhere in the serialized args denies IMMEDIATELY —
        // before the floor, before grants, and never as a park: the
        // owner must not be asked to approve sending Boom's own
        // stored secret out, and a saved exact grant must never
        // auto-allow it either. This is the choke point every
        // broker-classified call passes (turn policy, browser_type
        // consent, the /api/tools/run handler).
        if let Some(store) = crate::security::shield().first_hit(&args.to_string()) {
            self.audit_secret_egress(&request_id, ident, tool, store);
            return Err(format!(
                "blocked: outbound content contains a known {} secret (secret_egress); \
                 tool '{tool}' was not executed. Boom never sends its own stored secrets \
                 out — if the user wants this value somewhere, they can paste it themselves.",
                store.label()
            ));
        }
        // Floor step 1a: broker state must be readable (fail-closed).
        {
            let mut inner = self.lock();
            if let Err(e) = self.ensure_grants(&mut inner) {
                self.audit(
                    "broker_error",
                    &request_id,
                    &ident.bot_id,
                    &ident.session_id,
                    tool,
                    class,
                    &summary,
                    "floor",
                    "deny",
                    Some(json!({ "error": e })),
                );
                return Err(
                    "approval broker: this call is denied because the broker's saved-grant \
                     store is unreadable (fail-closed). Fix or remove the approvals file, \
                     then retry."
                        .to_string(),
                );
            }
        }
        // Floor step 1b: class floors (shell catastrophic list;
        // browser-permissions deny for fills).
        let floor = match class {
            BrokerClass::Shell => shell_floor_rule(tool, args),
            BrokerClass::CredentialFill => browser_fill_floor(&self.env),
            _ => None,
        };
        if let Some(rule) = floor {
            self.audit(
                "floor_denied",
                &request_id,
                &ident.bot_id,
                &ident.session_id,
                tool,
                class,
                &summary,
                "floor",
                "deny",
                Some(json!({ "floor_rule": rule })),
            );
            return Err(format!(
                "approval broker: this call is denied by the safety floor ({rule}); \
                 no approval can override it."
            ));
        }
        // Consent (credential_fill): grant lookup/creation does not
        // exist for this class (DESIGN §6). A turn that already
        // consented lets later fills proceed.
        if class == BrokerClass::CredentialFill {
            let consented = self
                .lock()
                .consented
                .contains(&(ident.bot_id.clone(), ident.turn_key.clone()));
            if consented {
                self.audit(
                    "consent_allowed",
                    &request_id,
                    &ident.bot_id,
                    &ident.session_id,
                    tool,
                    class,
                    &summary,
                    "system",
                    "allow",
                    Some(json!({ "detail": "same-turn consent already granted" })),
                );
                return Ok(());
            }
            // Auto Review runs BEFORE the consent park; it can
            // block, but it can NEVER auto-approve a consent call.
            let review = self.run_review(ident, tool, class, &summary, &sha, &request_id).await;
            let annotation = match review {
                ReviewRun::Disabled => None,
                ReviewRun::Verdict { verdict, cfg } => {
                    if verdict.verdict == ReviewVerdictKind::Deny {
                        return Err(format!(
                            "auto review denied this call: {} (tool '{tool}' was not executed)",
                            verdict.reason
                        ));
                    }
                    Some(Self::review_annotation(&verdict, &cfg))
                }
                ReviewRun::Failure { .. } => Some(Self::unavailable_annotation()),
            };
            return self
                .park(ident, tool, args, classified, "consent", request_id, cancel, annotation)
                .await;
        }
        // Step 2: an exact saved grant auto-allows.
        {
            let inner = self.lock();
            if let Some(grant) = Self::find_grant(&inner, &ident.bot_id, tool, &sha) {
                self.audit(
                    "auto_allowed",
                    &request_id,
                    &ident.bot_id,
                    &ident.session_id,
                    tool,
                    class,
                    &summary,
                    "grant",
                    "allow",
                    Some(json!({ "grant_id": grant.id })),
                );
                return Ok(());
            }
        }
        // Step 3 (Auto Review): exact grants already won above, so
        // the reviewer is consulted only now. Deny blocks; allow
        // releases ONLY with a cited stored allow+auto_approve rule;
        // ask / allow-without-that / failure park (annotated).
        let review = self.run_review(ident, tool, class, &summary, &sha, &request_id).await;
        let annotation = match review {
            ReviewRun::Disabled => None,
            ReviewRun::Verdict { verdict, cfg } => {
                match verdict.verdict {
                    ReviewVerdictKind::Deny => {
                        return Err(format!(
                            "auto review denied this call: {} (tool '{tool}' was not executed)",
                            verdict.reason
                        ));
                    }
                    ReviewVerdictKind::Allow if Self::review_allows_release(&verdict, &cfg) => {
                        self.audit("auto_allowed", &request_id, &ident.bot_id, &ident.session_id, tool, class, &summary, "auto_review", "allow", None);
                        return Ok(());
                    }
                    _ => Some(Self::review_annotation(&verdict, &cfg)),
                }
            }
            ReviewRun::Failure { .. } => Some(Self::unavailable_annotation()),
        };
        // Step 4: park for the card.
        self.park(ident, tool, args, classified, "broker", request_id, cancel, annotation)
            .await
    }

    /// Register a pending and park the turn until a decision, the
    /// timeout, the turn's cancel signal, or a turn-end resolution.
    /// Every non-allow resolution returns `Err` (Deny).
    async fn park(
        &self,
        ident: &TurnIdentity,
        tool: &str,
        args: &Value,
        classified: &Classified,
        kind: &'static str,
        request_id: String,
        cancel: Option<Arc<crate::harness::cancel::CancelSignal>>,
        review: Option<Value>,
    ) -> Result<(), String> {
        let (tx, rx) = tokio::sync::oneshot::channel::<Decision>();
        let now = now_secs();
        {
            let mut inner = self.lock();
            inner.pending.push(PendingBroker {
                id: request_id.clone(),
                bot_id: ident.bot_id.clone(),
                session_id: ident.session_id.clone(),
                tool: tool.to_string(),
                class: classified.class,
                kind,
                summary: classified.summary.clone(),
                args_sha256: args_sha256(args),
                created_at: now,
                expires_at: now + self.env.timeout.as_secs(),
                sender: Some(tx),
                review,
            });
        }
        self.audit(
            if kind == "consent" {
                "consent_requested"
            } else {
                "requested"
            },
            &request_id,
            &ident.bot_id,
            &ident.session_id,
            tool,
            classified.class,
            &classified.summary,
            "system",
            "pending",
            None,
        );
        // IDEA 1 blocked wiring: the pending is registered (above)
        // BEFORE the ticket flips to blocked, so the pump's
        // reconciliation can never observe "blocked with no live
        // park" for this park. Guarded running→blocked inside the
        // helper: non-ticket sessions and non-running tickets are
        // untouched.
        super::tickets::block_ticket_for_park(&ident.session_id);
        let mut guard = ParkGuard {
            broker: self,
            id: request_id.clone(),
            bot_id: ident.bot_id.clone(),
            session_id: ident.session_id.clone(),
            tool: tool.to_string(),
            class: classified.class,
            summary: classified.summary.clone(),
            armed: true,
        };
        let cancel_wait = async {
            match &cancel {
                Some(sig) => sig.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        };
        let outcome = tokio::select! {
            biased;
            _ = cancel_wait => ParkOutcome::TurnEnded,
            r = rx => match r {
                Ok(d) => ParkOutcome::Decided(d),
                Err(_) => ParkOutcome::TurnEnded,
            },
            _ = tokio::time::sleep(self.env.timeout) => ParkOutcome::Timeout,
        };
        // From here the resolution is ours to record: disarm the
        // drop guard and clear the pending entry (decide() may have
        // removed it already — removal is idempotent).
        guard.armed = false;
        self.remove_pending(&request_id);
        // IDEA 1 blocked wiring: every resolution path (allow /
        // deny / timeout / turn end) funnels through here — unblock
        // the ticket when this was the session's last live park.
        self.unblock_if_session_clear(&ident.session_id);
        let consent = kind == "consent";
        match outcome {
            ParkOutcome::Decided(Decision::AllowOnce) => {
                if consent {
                    self.lock()
                        .consented
                        .insert((ident.bot_id.clone(), ident.turn_key.clone()));
                    self.audit(
                        "consent_allowed",
                        &request_id,
                        &ident.bot_id,
                        &ident.session_id,
                        tool,
                        classified.class,
                        &classified.summary,
                        "user",
                        "allow",
                        None,
                    );
                } else {
                    self.audit(
                        "allowed_once",
                        &request_id,
                        &ident.bot_id,
                        &ident.session_id,
                        tool,
                        classified.class,
                        &classified.summary,
                        "user",
                        "allow",
                        None,
                    );
                }
                Ok(())
            }
            ParkOutcome::Decided(Decision::AllowRemember) => {
                // The grant was persisted by decide() before it
                // resolved this pending.
                self.audit(
                    "allowed_remembered",
                    &request_id,
                    &ident.bot_id,
                    &ident.session_id,
                    tool,
                    classified.class,
                    &classified.summary,
                    "user",
                    "allow",
                    None,
                );
                Ok(())
            }
            ParkOutcome::Decided(Decision::Deny) => {
                self.audit(
                    if consent { "consent_denied" } else { "denied" },
                    &request_id,
                    &ident.bot_id,
                    &ident.session_id,
                    tool,
                    classified.class,
                    &classified.summary,
                    "user",
                    "deny",
                    None,
                );
                Err(format!(
                    "approval denied by the user: tool '{tool}' was not executed. \
                     Do not retry it; continue with anything else, or ask the user \
                     how they would like to proceed."
                ))
            }
            ParkOutcome::Decided(Decision::DenyTurnEnd) | ParkOutcome::TurnEnded => {
                self.audit(
                    "turn_ended",
                    &request_id,
                    &ident.bot_id,
                    &ident.session_id,
                    tool,
                    classified.class,
                    &classified.summary,
                    "turn_end",
                    "deny",
                    None,
                );
                Err(format!(
                    "approval request for tool '{tool}' was dismissed because the \
                     turn ended before a decision was made; the call was not executed."
                ))
            }
            ParkOutcome::Timeout => {
                self.audit(
                    if consent {
                        "consent_timeout"
                    } else {
                        "timeout"
                    },
                    &request_id,
                    &ident.bot_id,
                    &ident.session_id,
                    tool,
                    classified.class,
                    &classified.summary,
                    "timeout",
                    "deny",
                    None,
                );
                Err(format!(
                    "approval timed out after {} minutes with no decision: tool \
                     '{tool}' was not executed.",
                    self.env.timeout.as_secs() / 60
                ))
            }
        }
    }

    /// Remove a pending entry; `true` when one was present.
    fn remove_pending(&self, id: &str) -> bool {
        let mut inner = self.lock();
        let before = inner.pending.len();
        inner.pending.retain(|p| p.id != id);
        inner.pending.len() != before
    }

    /// Decide one parked broker request. `allow_remember` persists
    /// the exact grant BEFORE the parked call is released; a
    /// persistence failure resolves the call as Deny (broker error
    /// → deny) instead of letting it run unremembered. Consent
    /// requests reject `allow_remember` outright and stay parked.
    pub fn decide(&self, id: &str, decision: &str) -> DecideOutcome {
        let mut inner = self.lock();
        let now = now_secs();
        let Some(pos) = inner
            .pending
            .iter()
            .position(|p| p.id == id && p.expires_at > now)
        else {
            return DecideOutcome::NotFound;
        };
        if inner.pending[pos].kind == "consent" && decision == "allow_remember" {
            return DecideOutcome::RememberNotAllowed;
        }
        let mut pending = inner.pending.remove(pos);
        let Some(sender) = pending.sender.take() else {
            return DecideOutcome::NotFound;
        };
        match decision {
            "allow_once" | "always" => {
                let _ = sender.send(Decision::AllowOnce);
                DecideOutcome::GrantedOnce
            }
            "allow_remember" => {
                let grant = BrokerGrant {
                    id: {
                        inner.seq += 1;
                        format!("grant_{}_{}", now, inner.seq)
                    },
                    bot_id: pending.bot_id.clone(),
                    tool: pending.tool.clone(),
                    args_sha256: pending.args_sha256.clone(),
                    summary: pending.summary.clone(),
                    created_at: now,
                };
                let persisted = (|| -> Result<(), String> {
                    self.ensure_grants(&mut inner)?;
                    let GrantStore::Ready(grants) = &mut inner.grants else {
                        return Err("grant store unavailable".to_string());
                    };
                    let mut next = grants.clone();
                    next.push(grant);
                    self.persist_grants(&next)?;
                    *grants = next;
                    Ok(())
                })();
                match persisted {
                    Ok(()) => {
                        let _ = sender.send(Decision::AllowRemember);
                        DecideOutcome::GrantedRemembered
                    }
                    Err(_) => {
                        let _ = sender.send(Decision::Deny);
                        DecideOutcome::Denied
                    }
                }
            }
            _ => {
                let _ = sender.send(Decision::Deny);
                DecideOutcome::Denied
            }
        }
    }

    /// IDEA 1 blocked wiring: when `session_id` has no live parked
    /// pending left on this broker, move its ticket back from
    /// `blocked` to `running` (the helper in `tickets` guards the
    /// transition). Called from every park-resolution path.
    fn unblock_if_session_clear(&self, session_id: &str) {
        let has_live = self
            .lock()
            .pending
            .iter()
            .any(|p| p.session_id == session_id);
        if !has_live {
            super::tickets::unblock_ticket_after_park(session_id);
        }
    }

    /// Session ids with at least one live parked pending — the
    /// ticket pump's reconciliation input (a `blocked` ticket whose
    /// session is NOT in this set has no live park and must not
    /// stay blocked).
    pub fn pending_session_ids(&self) -> Vec<String> {
        let now = now_secs();
        let inner = self.lock();
        let mut out: Vec<String> = inner
            .pending
            .iter()
            .filter(|p| p.expires_at > now)
            .map(|p| p.session_id.clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Live parked pendings of one session, with the fields a park
    /// observer needs (BITE 1b): request id (the park episode's
    /// identity), waiting bot, tool and brokered class. Same
    /// liveness rule as [`Broker::pending_session_ids`].
    pub fn pending_for_session(&self, session_id: &str) -> Vec<BrokerPendingInfo> {
        let now = now_secs();
        let inner = self.lock();
        inner
            .pending
            .iter()
            .filter(|p| p.expires_at > now && p.session_id == session_id)
            .map(|p| BrokerPendingInfo {
                id: p.id.clone(),
                bot_id: p.bot_id.clone(),
                session_id: p.session_id.clone(),
                tool: p.tool.clone(),
                class: p.class.as_str().to_string(),
            })
            .collect()
    }

    /// Resolve every parked pending of one `(bot_id, session_id)`
    /// turn to Deny. Returns how many were resolved.
    pub fn deny_turn_pendings(&self, bot_id: &str, session_id: &str) -> usize {
        self.deny_pendings_matching(|p| p.bot_id == bot_id && p.session_id == session_id)
    }

    /// Resolve every parked pending of one bot to Deny, across all
    /// of its sessions. Used when the bot is deleted: its parked
    /// turns can never be decided from that bot's (now gone) DM, so
    /// they are released immediately instead of lingering until the
    /// broker timeout. Returns how many were resolved.
    pub fn deny_bot_pendings(&self, bot_id: &str) -> usize {
        self.deny_pendings_matching(|p| p.bot_id == bot_id)
    }

    /// Resolve every parked pending to Deny (broker teardown).
    pub fn deny_all_pendings(&self) -> usize {
        self.deny_pendings_matching(|_| true)
    }

    fn deny_pendings_matching(&self, pred: impl Fn(&PendingBroker) -> bool) -> usize {
        let mut inner = self.lock();
        let mut resolved = 0;
        let mut i = 0;
        while i < inner.pending.len() {
            if pred(&inner.pending[i]) {
                let mut p = inner.pending.remove(i);
                if let Some(tx) = p.sender.take() {
                    let _ = tx.send(Decision::DenyTurnEnd);
                }
                resolved += 1;
            } else {
                i += 1;
            }
        }
        resolved
    }

    /// The broker side of the approvals snapshot: live pendings
    /// (rich entries — bot, class, kind, summary; NO args digest)
    /// plus the persisted grant list.
    pub fn snapshot(&self) -> Value {
        let now = now_secs();
        let grants = self.grants_snapshot();
        let inner = self.lock();
        let pending: Vec<Value> = inner
            .pending
            .iter()
            .filter(|p| p.expires_at > now)
            .map(|p| {
                json!({
                    "id": p.id,
                    "tool": p.tool,
                    "created_at": p.created_at,
                    "expires_at": p.expires_at,
                    "bot_id": p.bot_id,
                    "session_id": p.session_id,
                    "class": p.class.as_str(),
                    "kind": p.kind,
                    "summary": p.summary,
                    "review": p.review.clone().unwrap_or(Value::Null),
                })
            })
            .collect();
        json!({
            "pending": pending,
            "grants": grants,
        })
    }
}

#[cfg(test)]
#[path = "approvals_tests.rs"]
mod tests;
