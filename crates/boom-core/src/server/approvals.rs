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

/// `ToolPolicy` implementation installed on every live ReAct turn.
pub struct ApprovalGatePolicy;

#[async_trait]
impl ToolPolicy for ApprovalGatePolicy {
    async fn check(&self, call: &ToolCall) -> Result<(), String> {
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
}

impl BrokerClass {
    pub fn as_str(&self) -> &'static str {
        match self {
            BrokerClass::Shell => "shell",
            BrokerClass::FileOutsideWorkspace => "file_outside_workspace",
            BrokerClass::OutboundSend => "outbound_send",
            BrokerClass::SkillInstall => "skill_install",
            BrokerClass::CredentialFill => "credential_fill",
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
pub fn broker_summary(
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
            // synchronously; the card then names no variable at all.
            args.get("host")
                .and_then(Value::as_str)
                .and_then(crate::tools::browser::normalize_host)
                .unwrap_or_else(|| "current page".to_string())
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
}

impl Default for ApprovalsFile {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_always: Vec::new(),
            ask_first: Vec::new(),
            grants: Vec::new(),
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
fn save_approvals_file(path: &std::path::Path, grants: &[BrokerGrant]) -> Result<(), String> {
    let mut file = load_approvals_file(path).unwrap_or_default();
    file.grants = grants.to_vec();
    let body = serde_json::to_string_pretty(&file)
        .map_err(|e| format!("cannot encode approvals file: {e}"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    std::fs::write(path, body)
        .map_err(|e| format!("cannot write approvals file {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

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
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{text}");
    }
}

/// Where the broker reads/writes. Production values come from
/// `$BOOM_HOME`; tests inject temp paths + a short timeout.
#[derive(Debug, Clone)]
pub struct BrokerEnv {
    pub approvals_path: PathBuf,
    pub audit_path: PathBuf,
    pub browser_permissions_path: PathBuf,
    pub timeout: Duration,
}

impl BrokerEnv {
    pub fn production() -> Self {
        let home = boom_home_dir();
        Self {
            approvals_path: home.join("approvals.json"),
            audit_path: home.join("approval-decisions.jsonl"),
            browser_permissions_path: home.join("browser-permissions.json"),
            timeout: Duration::from_secs(BROKER_TIMEOUT_SECS),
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


#[cfg(test)]
#[path = "approvals_tests.rs"]
mod tests;
