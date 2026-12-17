//! Approval gate + permission broker for consequential tool calls.
//!
//! Two layers live here:
//!
//! * The LEGACY gate (top half): the rule machinery
//!   (`ApprovalRules`, `gate_check_at`) with fail-and-retry
//!   semantics. The live rules are hard-disabled
//!   ([`load_rules`]), so this layer passes everything
//!   on the live path; it remains as the tested fallback for every
//!   tool the broker does not classify.
//!
//! * The BROKER (bottom half, Phase 1 of the permission-broker
//!   program, DESIGN.md in `broker-takeover/`): **payments-only
//!   policy since the owner's 2026-11-07 directive** — every
//!   classified call still classifies and audits, but only
//!   [`BrokerClass::Payment`] parks on a decision card (up to
//!   [`BROKER_TIMEOUT_SECS`]); all other classes resolve immediately
//!   with an `auto_allowed` audit event. The secret shield and the
//!   class deny floors still deny outright (protections, not
//!   approvals). Decisions: `allow_once` | `deny` — remembered
//!   approvals are retired (`allow_remember` is rejected for every
//!   pending; the grant store remains as approvals.json / API
//!   compatibility and gates nothing). Turn end / Stop / timeout
//!   all resolve parked requests to Deny, and every outcome is
//!   audited to `$DIAS_HOME/approval-decisions.jsonl`.
//!
//! * The SETTLED LEDGER (Q11/Q18): every park resolution also
//!   lands in `$DIAS_HOME/approval-settled.json`, so a decided
//!   card keeps its final state (approved / denied / expired)
//!   instead of vanishing with the pending. An expired record can
//!   be decided late inside [`LATE_DECISION_WINDOW_SECS`]; the
//!   late decision executes nothing — it is recorded, audited, and
//!   a continuation turn (`approval_followup`) wakes the bot with
//!   the verdict.
//!
//! The ReAct loop consults [`ApprovalGatePolicy`] before executing
//! a tool; the policy routes brokered calls to the broker and
//! everything else to the legacy gate, byte-identical to before.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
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
use crate::server::state::dias_home_dir;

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
    dias_home_dir().join("approvals.json")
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
    // Full permissions by default: the approval gate shipped
    // enabled in v0.1.2 and made every shell command a two-turn
    // negotiation. Safety now comes from the NativeSandbox machine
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
/// arbitrary path (production: `$DIAS_HOME/approvals.json`), routed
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
    /// True when an autonomous engine (Goal Runner continuation,
    /// long run) opened this turn rather than the owner chatting.
    /// Only autonomous turns are subject to the broker's sticky
    /// payment denial; every other identity defaults to `false`.
    pub autonomous: bool,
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
    autonomous: bool,
    /// Payments this policy released in `check` (owner-approved on
    /// the card, or released by Auto Review), keyed by call id,
    /// valued by the amount shown on the card when one was known.
    /// Consumed by `after_execution`: an approved payment whose
    /// result carries no confirmation signal gets an explicit
    /// not-confirmed note appended to its observation, so the
    /// model cannot present an ambiguous checkout result as a
    /// completed purchase. Per-turn like the policy itself.
    approved_payments: std::sync::Mutex<HashMap<String, Option<String>>>,
}

impl ApprovalGatePolicy {
    pub fn new() -> Self {
        Self {
            broker: global_broker(),
            bot_id: None,
            session_id: None,
            turn_key: next_turn_key(),
            autonomous: false,
            approved_payments: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// The production constructor: one policy per turn, identity
    /// threaded from the turn request the wiring layer holds.
    pub fn for_turn(bot_id: Option<String>, session_id: String) -> Self {
        Self::for_turn_scoped(bot_id, session_id, false)
    }

    /// [`for_turn`](Self::for_turn) with the turn's autonomous
    /// scope attached: the wiring layer passes the scope it read
    /// from its task-local, so the broker can apply the sticky
    /// payment denial to self-started turns only.
    pub fn for_turn_scoped(
        bot_id: Option<String>,
        session_id: String,
        autonomous: bool,
    ) -> Self {
        Self {
            broker: global_broker(),
            bot_id,
            session_id: Some(session_id),
            turn_key: next_turn_key(),
            autonomous,
            approved_payments: std::sync::Mutex::new(HashMap::new()),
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
            autonomous: false,
            approved_payments: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// Remember that `check` released this call as a Payment, with
    /// the amount the card showed (None when the card carried no
    /// amount — browser seams). One-shot: `after_execution`
    /// consumes the entry.
    fn record_approved_payment(&self, call: &ToolCall, amount: Option<String>) {
        if let Ok(mut map) = self.approved_payments.lock() {
            map.insert(call.id.clone(), amount);
        }
    }

    /// Take the released-payment record for this call, if any:
    /// `Some(amount)` — the outer Option is "was released as a
    /// payment", the inner one the card amount.
    fn take_approved_payment(&self, call: &ToolCall) -> Option<Option<String>> {
        self.approved_payments.lock().ok()?.remove(&call.id)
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
            autonomous: self.autonomous,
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
    /// The bot this gate attributes its turns to — the same
    /// identity the broker cards carry. Lets per-bot budgets (the
    /// subagent fan-out cap) key on the enforced identity rather
    /// than a parallel guess.
    fn bot_id(&self) -> Option<String> {
        Some(self.identity().bot_id)
    }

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
                Ok(probe) => {
                    // Payments-only (2026-11-07): submitting a form
                    // that carries payment-card fields IS a payment,
                    // whichever field was typed into — it parks
                    // before any other browser_type path.
                    if call.arguments.get("submit").and_then(Value::as_bool) == Some(true)
                        && probe
                            .fields
                            .iter()
                            .any(|f| f.form_has_card_fields && !payment_field_excused(f))
                    {
                        let classified = Classified {
                            class: BrokerClass::Payment,
                            summary: broker_summary(
                                BrokerClass::Payment,
                                &call.name,
                                &call.arguments,
                                None,
                            ),
                            // Browser args are never mined for the
                            // card (a typed `text` can be a card
                            // number): no structured details here.
                            payment: None,
                        };
                        let cancel = crate::harness::cancel::current();
                        let result = self
                            .broker
                            .evaluate(
                                &identity,
                                &call.name,
                                &call.arguments,
                                &classified,
                                cancel,
                            )
                            .await;
                        if result.is_ok() {
                            self.record_approved_payment(call, None);
                        }
                        return result;
                    }
                    match type_gate_decision(&probe) {
                    TypeGateDecision::Consent { summary } => {
                        let classified = Classified {
                            class: BrokerClass::CredentialFill,
                            summary,
                            payment: None,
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
                    }
                }
                // Probe transport error / timeout: NEVER a
                // wave-through (DESIGN-SIGNAL §1a) — same audited
                // floor deny as an undeterminable verdict.
                Err(_) => return deny_undetermined(&self.broker),
            }
        }
        // Payments-only (2026-11-07): a `browser_click` that submits
        // a payment or an order is a Payment and parks. The click
        // target is probed through the same classify_refs seam; a
        // probe transport error classifies as Payment (fail-closed
        // for money — the unreadable target might be the pay
        // button). A click that is not a payment falls through to
        // the ordinary reviewed path below, unchanged.
        if call.name == "browser_click" {
            let identity = self.identity();
            let (is_payment, pay_label) =
                match crate::tools::browser::probe_type_targets(&call.arguments).await {
                    Ok(probe) => (payment_click_decision(&probe), payment_field_label(&probe)),
                    Err(_) => (true, None),
                };
            if is_payment {
                let (summary, payment) = match pay_label {
                    // The probed button label is the one human fact
                    // the browser seam has: it becomes the card's
                    // description line.
                    Some(label) => (
                        format!("browser_click \u{2192} {label}"),
                        Some(PaymentDetails {
                            amount: None,
                            currency: None,
                            description: Some(label),
                        }),
                    ),
                    None => (
                        broker_summary(
                            BrokerClass::Payment,
                            &call.name,
                            &call.arguments,
                            None,
                        ),
                        None,
                    ),
                };
                let card_amount = payment.as_ref().and_then(|p| p.amount.clone());
                let classified = Classified {
                    class: BrokerClass::Payment,
                    summary,
                    payment,
                };
                let cancel = crate::harness::cancel::current();
                let result = self
                    .broker
                    .evaluate(&identity, &call.name, &call.arguments, &classified, cancel)
                    .await;
                if result.is_ok() {
                    self.record_approved_payment(call, card_amount);
                }
                return result;
            }
            if let Some(reviewed) = self.broker.classify_reviewed_call(&call.name, &call.arguments) {
                let cancel = crate::harness::cancel::current();
                return self
                    .broker
                    .evaluate_reviewed(&identity, &call.name, &call.arguments, &reviewed, cancel)
                    .await;
            }
        }
        if let Some(classified) = self.broker.classify_call(&call.name, &call.arguments) {
            let identity = self.identity();
            let cancel = crate::harness::cancel::current();
            let is_payment = classified.class == BrokerClass::Payment;
            let card_amount = classified
                .payment
                .as_ref()
                .and_then(|p| p.amount.clone());
            let result = self
                .broker
                .evaluate(&identity, &call.name, &call.arguments, &classified, cancel)
                .await;
            if is_payment && result.is_ok() {
                self.record_approved_payment(call, card_amount);
            }
            return result;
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

    /// Honest post-payment state (Q21): a Payment this policy
    /// released was executed, but its result is the only evidence
    /// the model has. When that result carries no confirmation
    /// signal (no total matching the card amount, no order /
    /// transaction / receipt identifier), append the
    /// not-confirmed note so every surface fed by the observation
    /// — the chat answer, proactive and shift reports — states
    /// plainly that nothing was paid or ordered yet. The tool
    /// result itself is never altered or blocked; the note is
    /// appended after it. Conservative by design: when in doubt,
    /// flag — one redundant honest sentence is cheaper than one
    /// false "paid" report.
    async fn after_execution(&self, call: &ToolCall, observation: String) -> String {
        let Some(card_amount) = self.take_approved_payment(call) else {
            return observation;
        };
        if payment_result_confirmed(&observation, card_amount.as_deref()) {
            observation
        } else {
            format!("{observation}\n\n{PAYMENT_UNCONFIRMED_NOTE}")
        }
    }
}

/// Appended to the observation of an owner-approved payment whose
/// execution result confirms nothing. Bilingual because the owner
/// reads the answer in either language; the instruction is to the
/// model, the wording it must use is stated in both.
pub const PAYMENT_UNCONFIRMED_NOTE: &str = "[SYSTEM NOTE — PAYMENT NOT CONFIRMED / THANH TOÁN CHƯA ĐƯỢC XÁC NHẬN] \
The tool result above does NOT confirm that this payment or order was completed: it carries neither \
the approved total nor an order, transaction or receipt identifier. Tell the owner plainly that it is \
NOT yet paid and NOT yet ordered (chưa trả / chưa đặt) — never present it as a completed purchase. \
Verify the actual payment/order status before claiming otherwise. \
(Kết quả trên CHƯA xác nhận đã thanh toán hay đã đặt hàng: không có tổng tiền khớp với số đã duyệt, \
cũng không có mã đơn / mã giao dịch / biên nhận. Phải nói thẳng với chủ là chưa trả / chưa đặt.)";

/// Identifier keys whose presence WITH a value confirms a payment
/// or order landed: order / transaction / receipt / booking
/// references, in the shapes tool results actually use (JSON keys,
/// `key: value` lines, Vietnamese labels).
const PAYMENT_ID_KEYS: &[&str] = &[
    "order_id",
    "orderid",
    "order id",
    "order_number",
    "order_no",
    "transaction_id",
    "transactionid",
    "transaction id",
    "txn_id",
    "payment_id",
    "payment id",
    "charge_id",
    "charge id",
    "receipt_id",
    "receipt id",
    "receipt_no",
    "invoice_id",
    "invoice id",
    "confirmation_code",
    "confirmation code",
    "booking_id",
    "booking id",
    "transaction_ref",
    "payment_ref",
    "mã đơn hàng",
    "mã đơn",
    "mã giao dịch",
    "số biên nhận",
];

/// True when the observation names one of the identifier keys
/// followed by an actual value (a bare key, or `null` / `pending`,
/// confirms nothing).
fn observation_has_payment_identifier(observation: &str) -> bool {
    let lower = observation.to_lowercase();
    for key in PAYMENT_ID_KEYS {
        let mut from = 0;
        while let Some(pos) = lower[from..].find(key) {
            let start = from + pos;
            // Word-boundary guard: `border_id` must not read as
            // `order_id`.
            if start > 0 {
                let prev = lower.as_bytes()[start - 1];
                if prev.is_ascii_alphanumeric() || prev == b'_' {
                    from = start + key.len();
                    continue;
                }
            }
            let after = &lower[start + key.len()..];
            let value: String = after
                .trim_start_matches(|c: char| {
                    c.is_whitespace() || matches!(c, ':' | '=' | '"' | '\'')
                })
                .chars()
                .take_while(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
                .collect();
            if value.len() >= 3
                && !matches!(
                    value.as_str(),
                    "null" | "none" | "pending" | "undefined" | "false"
                )
            {
                return true;
            }
            from = start + key.len();
        }
    }
    false
}

/// Numeric candidates in a text: maximal digit runs with `,` / `.`
/// separators, read under the common groupings (plain, comma
/// thousands, dot thousands, decimal comma) so a formatted total
/// can match the card amount whichever locale rendered it.
fn observation_amount_candidates(observation: &str) -> Vec<f64> {
    let chars: Vec<char> = observation.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        let mut end = i;
        while end < chars.len()
            && (chars[end].is_ascii_digit() || matches!(chars[end], ',' | '.'))
        {
            end += 1;
        }
        while end > start && !chars[end - 1].is_ascii_digit() {
            end -= 1;
        }
        let token: String = chars[start..end].iter().collect();
        i = end;
        if token.is_empty() {
            continue;
        }
        let plain = token.replace(',', "");
        if let Ok(v) = plain.parse::<f64>() {
            out.push(v);
        }
        // Dot-thousands (1.299.000) and decimal-comma (1299,50)
        // readings of the same token.
        if token.matches('.').count() > 1 {
            if let Ok(v) = token.replace('.', "").replace(',', "").parse::<f64>() {
                out.push(v);
            }
        }
        if token.contains(',') && !token.contains('.') {
            if let Ok(v) = token.replace(',', ".").parse::<f64>() {
                out.push(v);
            }
        }
    }
    out
}

/// Whether an executed approved payment's result confirms the
/// charge landed: an order / transaction / receipt identifier
/// with a value, OR a number matching the amount the owner
/// approved on the card. No card amount (browser seams) means
/// only an identifier can confirm. Anything else — a bare success
/// word, a page snapshot, a "submitted" message — confirms
/// nothing.
pub fn payment_result_confirmed(observation: &str, card_amount: Option<&str>) -> bool {
    if observation_has_payment_identifier(observation) {
        return true;
    }
    let Some(target) = card_amount
        .and_then(clean_amount_string)
        .and_then(|a| a.parse::<f64>().ok())
    else {
        return false;
    };
    // Tolerance is float noise only: a one-cent difference is a
    // DIFFERENT total and must not confirm.
    observation_amount_candidates(observation)
        .iter()
        .any(|v| (v - target).abs() < 0.001)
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
    // Plan-approval pendings (P3, opt-in per bot) join the same
    // list in the broker shape (class "plan_gate") so the owner's
    // existing surfaces show them; decisions route back through
    // the same decide endpoint. NOT a broker class — the broker
    // never sees these; this is presentation merging only.
    if let Some(list) = out["pending"].as_array_mut() {
        list.extend(super::plan_gate::snapshot_entries());
    }
    out["grants"] = broker["grants"].clone();
    // Settled ledger (Q11): resolved cards with their final state,
    // merged the same way as the broker pendings above — additive;
    // surfaces that predate it ignore the key.
    out["settled"] = broker["settled"].clone();
    out["broker_timeout_secs"] = json!(BROKER_TIMEOUT_SECS);
    // Owner questions (MRTR) ride the same snapshot under their own
    // key — additive; desktops that predate questions ignore it.
    out["questions"] = Value::Array(questions_snapshot());
    // Durable pending questions for every owner-waiting park
    // (payment, challenge, tool questions) — additive; surfaces
    // that predate it ignore it.
    out["park_questions"] = Value::Array(super::park_questions::snapshot());
    out
}

// ---------------------------------------------------------------------------
// Owner questions (MRTR)
//
// A modern MCP server can ask the call's owner for more input
// mid-call (`resultType: "input_required"`). Questions park here,
// beside the broker, and ride the SAME surface the desktop already
// polls: they appear under a `questions` key in [`snapshot`] and are
// answered through `POST /api/approvals/answer`. A question is NOT
// an approval and never becomes one: a Payment-classified retry is
// parked on the broker BEFORE any question is asked (see
// tools/mcp_adapter.rs), and denying a question fails the call —
// it cannot approve anything.
// ---------------------------------------------------------------------------

struct PendingQuestion {
    id: String,
    bot_id: String,
    session_id: String,
    tool: String,
    /// Human-readable prompt lines extracted from the request.
    messages: Vec<String>,
    input_requests: Value,
    created_at: u64,
    expires_at: u64,
    /// Every waiter on this question, keyed by a per-waiter token:
    /// re-raising the SAME question joins the standing entry
    /// instead of stacking a second prompt (pending-question
    /// lifecycle — see [`ask_question`]).
    responders: Vec<(u64, tokio::sync::oneshot::Sender<Result<Value, String>>)>,
}

#[derive(Default)]
struct QuestionState {
    pending: Vec<PendingQuestion>,
    seq: u64,
    waiter_seq: u64,
}

fn questions_state() -> &'static RwLock<QuestionState> {
    static STATE: OnceLock<RwLock<QuestionState>> = OnceLock::new();
    STATE.get_or_init(|| RwLock::new(QuestionState::default()))
}

/// Displayable prompt lines from an MRTR `inputRequests` value:
/// each entry's `params.message` (elicitation-style) is what the
/// owner reads; entries without one fall back to their key name.
fn question_messages(input_requests: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(map) = input_requests.as_object() {
        for (key, req) in map {
            let msg = req
                .get("params")
                .and_then(|p| p.get("message"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| key.clone());
            out.push(msg);
        }
    }
    if out.is_empty() {
        out.push("The tool needs more input to continue.".to_string());
    }
    out
}

/// Removes THIS waiter when its asking future goes away without
/// an answer (turn cancelled, caller dropped): a parked question
/// must never outlive its askers. With several waiters joined on
/// one question (a re-raised duplicate), only the departing waiter
/// leaves; the question itself is removed — and its durable
/// pending-question record cleared — when the last waiter goes.
struct QuestionGuard {
    id: String,
    waiter: u64,
    bot_id: String,
    session_id: String,
    tool: String,
}

impl Drop for QuestionGuard {
    fn drop(&mut self) {
        let mut cleared = false;
        if let Ok(mut st) = questions_state().write() {
            if let Some(q) = st.pending.iter_mut().find(|q| q.id == self.id) {
                q.responders.retain(|(w, _)| *w != self.waiter);
                if q.responders.is_empty() {
                    cleared = true;
                }
            }
            if cleared {
                st.pending.retain(|q| q.id != self.id);
            }
        }
        if cleared {
            super::park_questions::clear(
                super::park_questions::KIND_QUESTION,
                &self.bot_id,
                &self.session_id,
                &self.tool,
            );
        }
    }
}

/// Park a question for the turn's owner and wait for the answer.
/// Ok resolves with the owner's `inputResponses` value; Err on
/// timeout, on the owner declining, or if the question is closed
/// underneath the waiter.
///
/// Pending-question lifecycle (one live question per
/// `(bot, session, tool)` slot):
/// - re-raising the SAME question (same prompt lines) joins the
///   standing entry — every waiter resolves with the one answer,
///   and the owner never sees a duplicate prompt;
/// - raising a DIFFERENT question in the same slot withdraws the
///   standing one: its waiters fail as superseded and only the
///   new question stays live;
/// - the question is mirrored as a durable record in
///   [`super::park_questions`] and cleared when it resolves.
pub async fn ask_question(
    identity: &TurnIdentity,
    tool: &str,
    input_requests: &Value,
    timeout: Duration,
) -> Result<Value, String> {
    let now = now_secs();
    let messages = question_messages(input_requests);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let (id, waiter) = {
        let mut st = questions_state().write().unwrap();
        st.waiter_seq += 1;
        let waiter = st.waiter_seq;
        st.pending.retain(|q| q.expires_at > now);
        let same_slot = |q: &PendingQuestion| {
            q.bot_id == identity.bot_id && q.session_id == identity.session_id && q.tool == tool
        };
        if let Some(existing) = st
            .pending
            .iter_mut()
            .find(|q| same_slot(q) && q.messages == messages)
        {
            // Same question again: join the standing entry.
            existing.responders.push((waiter, tx));
            (existing.id.clone(), waiter)
        } else {
            // A different question in this slot withdraws the
            // standing one: its waiters fail as superseded and
            // only the new question stays live.
            let mut superseded: Vec<tokio::sync::oneshot::Sender<Result<Value, String>>> =
                Vec::new();
            let mut i = 0;
            while i < st.pending.len() {
                if same_slot(&st.pending[i]) {
                    let old = st.pending.remove(i);
                    superseded.extend(old.responders.into_iter().map(|(_, s)| s));
                } else {
                    i += 1;
                }
            }
            for sender in superseded {
                let _ = sender.send(Err(
                    "this question was replaced by a newer question from the same \
                     tool before it was answered — the call was not retried. \
                     Continue with the newer question's answer when it comes, or \
                     ask the owner directly in your reply what you still need."
                        .to_string(),
                ));
            }
            st.seq += 1;
            let id = format!("ques_{now}_{}", st.seq);
            st.pending.push(PendingQuestion {
                id: id.clone(),
                bot_id: identity.bot_id.clone(),
                session_id: identity.session_id.clone(),
                tool: tool.to_string(),
                messages: messages.clone(),
                input_requests: input_requests.clone(),
                created_at: now,
                expires_at: now + timeout.as_secs().max(1),
                responders: vec![(waiter, tx)],
            });
            (id, waiter)
        }
    };
    super::park_questions::raise(
        super::park_questions::KIND_QUESTION,
        &identity.bot_id,
        &identity.session_id,
        tool,
        &messages.join(" "),
        timeout.as_secs().max(1) as i64,
    );
    let _guard = QuestionGuard {
        id,
        waiter,
        bot_id: identity.bot_id.clone(),
        session_id: identity.session_id.clone(),
        tool: tool.to_string(),
    };
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(
            "the question was closed before it was answered — the call was not \
             retried. Continue without the extra input if you can, or ask the \
             owner directly in your reply what you still need."
                .to_string(),
        ),
        Err(_) => Err(format!(
            "no answer from the owner within {}s — the call was not retried. \
             Continue without the extra input if you can, or ask the owner \
             directly in your reply what you still need.",
            timeout.as_secs()
        )),
    }
}

fn resolve_question(id: &str, result: Result<Value, String>) -> bool {
    let question = {
        let mut st = questions_state().write().unwrap();
        let Some(pos) = st.pending.iter().position(|q| q.id == id) else {
            return false;
        };
        st.pending.remove(pos)
    };
    // Resolution clears the durable pending-question record too.
    super::park_questions::clear(
        super::park_questions::KIND_QUESTION,
        &question.bot_id,
        &question.session_id,
        &question.tool,
    );
    // Every joined waiter resolves with the same outcome.
    let mut delivered = false;
    for (_, tx) in question.responders {
        if tx.send(result.clone()).is_ok() {
            delivered = true;
        }
    }
    delivered
}

/// The owner answered: hand the `inputResponses` to the waiter.
/// False when the question is unknown, expired, or its waiter is
/// already gone.
pub fn answer_question(id: &str, input_responses: Value) -> bool {
    resolve_question(id, Ok(input_responses))
}

/// The owner declined to answer: the waiting call fails (denying a
/// question approves nothing — it only stops the retry).
pub fn deny_question(id: &str) -> bool {
    resolve_question(
        id,
        Err(
            "the owner declined to answer the tool's question — the call was \
             not retried. Continue without the extra input if you can, or \
             explain in your reply what you needed and why."
                .to_string(),
        ),
    )
}

/// Live questions for the snapshot (expired entries pruned).
pub fn questions_snapshot() -> Vec<Value> {
    let now = now_secs();
    let mut st = questions_state().write().unwrap();
    st.pending.retain(|q| q.expires_at > now);
    st.pending
        .iter()
        .map(|q| {
            json!({
                "id": q.id,
                "kind": "question",
                "bot_id": q.bot_id,
                "session_id": q.session_id,
                "tool": q.tool,
                "messages": q.messages,
                "input_requests": q.input_requests,
                "created_at": q.created_at,
                "expires_at": q.expires_at,
            })
        })
        .collect()
}

/// The acting identity for work that runs INSIDE a tool call, where
/// no `ApprovalGatePolicy` instance is in scope: the same fallback
/// chain the policy uses (BOT_FACTORY_CONTEXT's requester bot, else
/// "main"; session "default"). The turn key is fresh — question
/// parking does not join a turn's consent set.
/// The TurnPool turn id of the turn running right now, when the
/// call runs inside a TurnPool turn scope (parallel-chat §2.4):
/// the stamp every park record and approval card carries, so a
/// decision can only ever release the turn that owns the park —
/// sibling turns of the same bot/session are separate parks with
/// separate stamps. `None` outside a pool turn (legacy surfaces):
/// the park then behaves exactly as before.
pub fn current_park_turn_id() -> Option<String> {
    super::turn_pool::current_turn_id()
}

pub fn current_turn_identity() -> TurnIdentity {
    let bot_id = crate::groups::bot_factory::BOT_FACTORY_CONTEXT
        .try_with(|c| c.requester_bot_id.clone())
        .ok()
        .filter(|s| !s.trim().is_empty() && s != "default")
        .unwrap_or_else(|| "main".to_string());
    TurnIdentity {
        bot_id,
        session_id: "default".to_string(),
        turn_key: next_turn_key(),
        autonomous: false,
    }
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

/// Decide an expired approval late on the production broker
/// (Q11/Q18; see [`Broker::decide_late`]).
pub fn decide_late(id: &str, decision: &str) -> LateDecideOutcome {
    global_broker().decide_late(id, decision)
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
// byte-identical (which, live, is the disabled gate). Since the
// owner's 2026-11-07 payments-only directive, evaluation is:
// (1) secret shield + class deny floors → immediate deny,
// (2) Payment → Auto Review, then park + decision card,
// (3) every other class → immediate auto-allow (audited).
// ---------------------------------------------------------------------------

use std::collections::BTreeMap;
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
    /// Money movement / purchase commitment: the ONLY class
    /// that still parks for a decision.
    /// Every other class auto-executes (see `Broker::evaluate`).
    Payment,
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
            BrokerClass::Payment => "payment",
        }
    }
}

/// Structured payment facts extracted from a Payment-classified
/// call's args (payment-card polish, 2026-11-08). Served on the
/// pending-approval payload next to the human summary string so the
/// card can render amount / currency / description prominently
/// instead of a raw tool line. Every field is optional: arg-less
/// calls degrade to the summary one-liner. Amounts are the call's
/// own values, verbatim — never rescaled (a connector's minor-unit
/// amount is shown as given; inventing a conversion could misstate
/// money on a confirmation card).
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct PaymentDetails {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A brokered call, classified from its tool name + args (+, for
/// files, the resolved target). `summary` is the class-specific,
/// core-authored card text (DESIGN §2) — never a raw args dump.
/// `payment` carries the structured payment facts for the card
/// when the class is Payment (None for every other class).
#[derive(Debug, Clone)]
pub struct Classified {
    pub class: BrokerClass,
    pub summary: String,
    pub payment: Option<PaymentDetails>,
}

const SHELL_TOOLS: &[&str] = &[
    "shell_run",
    "shell_bg",
    "process_kill",
    // SSH bot tools run commands / move files on the owner's own
    // servers: same broker class and secret-shield scan as local
    // shell. (Under the payments-only policy this class auto-runs
    // with an audit record, like every non-payment class.)
    "ssh_exec",
    "ssh_upload",
    "ssh_download",
    // External-agent delegation runs commands on the owner's machine
    // through the agent's own CLI: same class as Shell — shield scan
    // + audit like shell; under the payments-only policy this class
    // auto-runs with an audit record.
    "agent_run",
];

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
    // X (Twitter) DM send through the bot's own browser: an
    // ordinary outbound message — classified + audited, and
    // auto-allowed under the payments-only policy (never Payment).
    "x_dm_send",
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

fn connector_display(token: &str) -> String {
    match token {
        "paypal" => "PayPal".to_string(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        }
    }
}

/// Plain-language action phrase for a payment tool NAME — the card
/// never shows the raw identifier (payment-card polish, 2026-11-08).
/// Name-only mapping: the first matching money verb wins, and a
/// payment-connector route appends "via Stripe" / "via PayPal".
/// Browser tools get form/submit phrasing (their args are never
/// mined for details — a typed `text` can be a card number).
fn human_payment_action(tool: &str) -> String {
    if tool == "browser_click" {
        return "Submit a payment or order".to_string();
    }
    if tool == "browser_type" {
        return "Submit a payment form".to_string();
    }
    let tokens = tool_tokens(tool);
    let has = |t: &str| tokens.iter().any(|x| x == t);
    let action = if has("refund") || has("refunds") {
        "Refund a payment"
    } else if has("payout") || has("payouts") {
        "Send a payout"
    } else if has("withdraw") || has("withdraws") || has("withdrawal") || has("withdrawals") {
        "Withdraw funds"
    } else if has("transfer") || has("transfers") {
        "Transfer money"
    } else if has("charge") || has("charges") {
        "Charge a card"
    } else if tokens.windows(2).any(|w| {
        matches!(w[0].as_str(), "place" | "create" | "submit")
            && matches!(w[1].as_str(), "order" | "orders")
    }) {
        "Place an order"
    } else if has("checkout") {
        "Complete a checkout"
    } else if has("purchase") || has("purchases") {
        "Complete a purchase"
    } else if has("subscribe") || has("subscription") || has("subscriptions") {
        "Start a subscription"
    } else {
        "Make a payment"
    };
    let connector = if !tokens.is_empty() && PAYMENT_CONNECTORS.contains(&tokens[0].as_str()) {
        Some(tokens[0].clone())
    } else if tokens.first().map(String::as_str) == Some("mcp")
        && tokens.len() > 1
        && PAYMENT_CONNECTORS.contains(&tokens[1].as_str())
    {
        Some(tokens[1].clone())
    } else {
        None
    };
    match connector {
        Some(c) => format!("{action} via {}", connector_display(&c)),
        None => action.to_string(),
    }
}

const PAYMENT_AMOUNT_KEYS: &[&str] = &["amount", "amount_total", "total", "price", "cost"];
const PAYMENT_CONTAINER_KEYS: &[&str] = &["payment", "params", "data", "order", "charge"];
const PAYMENT_DESCRIPTION_KEYS: &[&str] = &[
    "description",
    "desc",
    "name",
    "product",
    "item",
    "item_name",
    "title",
    "memo",
    "purpose",
    "note",
    "merchant",
    "payee",
    "recipient",
    "customer_name",
    "customer",
    "to",
];

/// Objects the payment extractor looks inside: the args object
/// itself, then one level into the common wrapper objects.
fn payment_containers(args: &Value) -> Vec<&Value> {
    let mut out = vec![args];
    for key in PAYMENT_CONTAINER_KEYS {
        if let Some(inner) = args.get(key) {
            if inner.is_object() {
                out.push(inner);
            }
        }
    }
    out
}

fn clean_amount_string(s: &str) -> Option<String> {
    let cleaned: String = s
        .chars()
        .filter(|c| *c != ',' && !c.is_whitespace())
        .collect();
    if !cleaned.is_empty() && cleaned.parse::<f64>().is_ok() {
        Some(cleaned)
    } else {
        None
    }
}

fn payment_currency_in(obj: &Value) -> Option<String> {
    for key in ["currency", "currency_code", "curr"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            let code = s.trim().to_uppercase();
            if (2..=8).contains(&code.len()) && code.chars().all(|c| c.is_ascii_alphabetic()) {
                return Some(code);
            }
        }
    }
    None
}

/// (amount, currency-from-the-same-object) from one container.
/// Amount shapes: a JSON number, a numeric string, or a
/// PayPal-style object `{ value, currency_code }`.
fn payment_amount_in(obj: &Value) -> Option<(String, Option<String>)> {
    for key in PAYMENT_AMOUNT_KEYS {
        let Some(v) = obj.get(key) else { continue };
        match v {
            Value::Number(n) => return Some((n.to_string(), None)),
            Value::String(s) => {
                if let Some(cleaned) = clean_amount_string(s) {
                    return Some((cleaned, None));
                }
            }
            Value::Object(_) => {
                let amount = match v.get("value") {
                    Some(Value::Number(n)) => Some(n.to_string()),
                    Some(Value::String(s)) => clean_amount_string(s),
                    _ => None,
                };
                if let Some(amount) = amount {
                    return Some((amount, payment_currency_in(v)));
                }
            }
            _ => {}
        }
    }
    None
}

fn payment_description_in(obj: &Value) -> Option<String> {
    for key in PAYMENT_DESCRIPTION_KEYS {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            let cleaned = s.split_whitespace().collect::<Vec<_>>().join(" ");
            if !cleaned.is_empty() {
                let capped: String = cleaned.chars().take(140).collect();
                // Args are model-authored and can carry secrets;
                // the description is display text, so it passes the
                // same shield scrub as every other card string.
                return Some(crate::security::shield().redact(&capped).0);
            }
        }
    }
    None
}

/// Extract the structured payment facts for the card. Returns None
/// for browser tools (their args are never mined — see
/// [`human_payment_action`]); the browser seams author their own
/// details from the probed button label instead. For tool-classified
/// payments the description falls back to the human action phrase,
/// so the details always carry one plain line.
pub fn payment_details_for(tool: &str, args: &Value) -> Option<PaymentDetails> {
    if tool.starts_with("browser_") {
        return None;
    }
    let containers = payment_containers(args);
    let mut amount = None;
    let mut currency = None;
    for obj in &containers {
        if let Some((a, c)) = payment_amount_in(obj) {
            amount = Some(a);
            currency = c;
            break;
        }
    }
    if currency.is_none() {
        for obj in &containers {
            if let Some(c) = payment_currency_in(obj) {
                currency = Some(c);
                break;
            }
        }
    }
    let action = human_payment_action(tool);
    let description = containers
        .iter()
        .find_map(|obj| payment_description_in(obj))
        .filter(|d| d != &action)
        .or(Some(action));
    Some(PaymentDetails {
        amount,
        currency,
        description,
    })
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
        BrokerClass::Payment => {
            // Humanized (payment-card polish, 2026-11-08): the card
            // never shows a raw tool identifier or a bare arg dump.
            // Compose the plain action phrase + the extracted
            // description + amount/currency; the structured fields
            // ride on the payload separately (PaymentDetails).
            let action = human_payment_action(tool);
            match payment_details_for(tool, args) {
                Some(details) => {
                    let mut out = action.clone();
                    if let Some(desc) = &details.description {
                        if *desc != action {
                            out = format!("{out} \u{2014} {desc}");
                        }
                    }
                    match (&details.amount, &details.currency) {
                        (Some(a), Some(c)) => out = format!("{out} ({a} {c})"),
                        (Some(a), None) => out = format!("{out} ({a})"),
                        _ => {}
                    }
                    out
                }
                None => action,
            }
        }
    }
}

/// Money-movement / purchase-commitment tokens (payments are
/// the ONLY calls that still park). Matching
/// is by whole token — the tool name split on non-alphanumerics — so
/// `payload` never matches `pay` and `reorder` never matches `order`.
const PAYMENT_TOKENS: &[&str] = &[
    "charge", "charges", "refund", "refunds", "payout", "payouts", "transfer",
    "transfers", "withdraw", "withdraws", "withdrawal", "withdrawals",
    "purchase", "purchases", "checkout", "pay", "repay", "subscribe",
    "subscription", "subscriptions",
];

/// Mutation verbs: combined with a `payment(s)` token (anywhere), or
/// with payment-connector routing, they mark a call as money-moving.
const PAYMENT_MUTATION_VERBS: &[&str] = &[
    "create", "make", "send", "process", "capture", "authorize", "initiate",
    "submit", "take", "issue", "finalize", "complete", "cancel", "update",
    "delete", "void",
];

/// Payment connectors: a call routed through one of these (the tool
/// name's first token, or the MCP server segment of
/// `mcp_<server>_<tool>`) is money-adjacent by construction.
const PAYMENT_CONNECTORS: &[&str] = &["stripe", "paypal"];

fn tool_tokens(tool: &str) -> Vec<String> {
    tool.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// True when a tool NAME denotes money movement or a purchase
/// commitment. Three rules, all token-boundary based:
/// 1. a money token (`charge`, `refund`, `pay`, `checkout`, …), or an
///    order-placement pair (`place_order`, `create_order`,
///    `submit_order` — a bare `order`/`orders` token is NOT money:
///    listing orders moves nothing), or a `payment(s)` token combined
///    with a mutation verb (`create_payment_intent`, `pay_invoice`
///    already hits `pay`);
/// 2. routed through a payment connector (`stripe_*`, `paypal_*`,
///    `mcp_stripe_*`, …) AND carrying a mutation verb — read-only
///    connector lists (`stripe_payments`, `stripe_customers`) stay
///    ungated, exactly as their own descriptions pin them.
pub fn is_payment_tool_name(tool: &str) -> bool {
    let tokens = tool_tokens(tool);
    if tokens.is_empty() {
        return false;
    }
    let has = |t: &str| tokens.iter().any(|x| x == t);
    let has_mutation = tokens
        .iter()
        .any(|t| PAYMENT_MUTATION_VERBS.contains(&t.as_str()));
    let tier1 = tokens.iter().any(|t| PAYMENT_TOKENS.contains(&t.as_str()))
        || tokens.windows(2).any(|w| {
            matches!(w[0].as_str(), "place" | "create" | "submit")
                && matches!(w[1].as_str(), "order" | "orders")
        })
        || ((has("payment") || has("payments")) && has_mutation);
    if tier1 {
        return true;
    }
    let routed = PAYMENT_CONNECTORS.contains(&tokens[0].as_str())
        || (tokens[0] == "mcp"
            && tokens.len() > 1
            && PAYMENT_CONNECTORS.contains(&tokens[1].as_str()));
    routed && has_mutation
}

/// Name-only classification. File tools return `None` here — they
/// need target resolution, which [`Broker::classify_call`] performs.
/// Payment is checked FIRST: a money call must never be shadowed by
/// a broader family rule (e.g. a channel `*_send_payment` is a
/// payment before it is an outbound send).
pub fn classify_by_name(tool: &str) -> Option<BrokerClass> {
    if is_payment_tool_name(tool) {
        return Some(BrokerClass::Payment);
    }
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

/// The on-disk shape of `$DIAS_HOME/approvals.json`: the legacy rule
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
/// other owner-only file in $DIAS_HOME.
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
    dias_home_dir().join("approval-decisions.jsonl")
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

/// How long after a parked request expires the owner may still
/// decide it late (Q11/Q18). The owner normally answers within the
/// day; past 24 h the context of the charge (price, cart,
/// recipient) is stale, so asking fresh is the honest path. The
/// window also bounds the settled ledger's useful life: records
/// are pruned after 30 days regardless.
pub const LATE_DECISION_WINDOW_SECS: u64 = 24 * 3600;

/// The settled-ledger state of a late-decision continuation turn
/// (Q11): queued when the late decision lands, then running /
/// done / failed as the follow-up turn proceeds, or skipped when
/// there is no bot to wake (the owner's own main chat).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContinuationState {
    pub state: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub finished_at: Option<u64>,
}

/// One resolved broker park, kept in the durable settled ledger
/// (`approval-settled.json`) after the pending itself is gone.
/// The pending list only ever shows LIVE parks, so without this
/// ledger a decided card would vanish and an expired card could
/// never be decided late — the card's final state
/// (approved / denied / expired) and any late decision live here.
/// The audit JSONL remains the forensic source of truth; this
/// ledger is the surface-facing record derived from it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettledApproval {
    pub id: String,
    pub bot_id: String,
    pub session_id: String,
    #[serde(default)]
    pub turn_id: Option<String>,
    pub tool: String,
    pub class: String,
    pub kind: String,
    pub summary: String,
    #[serde(default)]
    pub payment: Option<PaymentDetails>,
    #[serde(default)]
    pub review: Option<Value>,
    pub created_at: u64,
    pub expires_at: u64,
    /// "approved" | "denied" | "expired"
    pub state: String,
    /// "decided" | "timeout" | "turn_end"
    pub resolution: String,
    #[serde(default)]
    pub decided_at: Option<u64>,
    /// The owner's late decision on an expired record:
    /// "allow" | "deny". Set at most once.
    #[serde(default)]
    pub late_decision: Option<String>,
    #[serde(default)]
    pub late_decided_at: Option<u64>,
    #[serde(default)]
    pub continuation: Option<ContinuationState>,
}

/// Whether an expired settled record can still be decided late
/// at `now`: only expired records, only once, and only inside
/// [`LATE_DECISION_WINDOW_SECS`] past the park's expiry. Pure so
/// the window rule is unit-testable without a broker.
pub fn late_decidable_at(rec: &SettledApproval, now: u64) -> bool {
    rec.state == "expired"
        && rec.late_decision.is_none()
        && now <= rec.expires_at + LATE_DECISION_WINDOW_SECS
}

/// Outcome of a late decision on an expired approval
/// ([`Broker::decide_late`]).
#[derive(Debug, Clone)]
pub enum LateDecideOutcome {
    /// The late decision was recorded; carries the updated record
    /// so the caller can open the continuation turn from it.
    LateDecided(SettledApproval),
    /// The record already carries a final (or late) decision.
    AlreadyDecided,
    /// The record expired beyond the late-decision window.
    TooLate,
    /// No settled record with this id.
    NotFound,
}

/// Map a settled record's stored class string back to the enum
/// the audit writer takes. Settled records are only written from
/// parks, whose classes are the brokered set; an unknown string
/// (hand-edited file) falls back to Payment, the only class that
/// parks under the current policy.
fn broker_class_from_str(s: &str) -> BrokerClass {
    match s {
        "shell" => BrokerClass::Shell,
        "file_outside_workspace" => BrokerClass::FileOutsideWorkspace,
        "outbound_send" => BrokerClass::OutboundSend,
        "skill_install" => BrokerClass::SkillInstall,
        "credential_fill" => BrokerClass::CredentialFill,
        "file_write" => BrokerClass::FileWrite,
        "browser_action" => BrokerClass::BrowserAction,
        _ => BrokerClass::Payment,
    }
}

/// Where the broker reads/writes. Production values come from
/// `$DIAS_HOME`; tests inject temp paths + a short timeout.
#[derive(Clone)]
pub struct BrokerEnv {
    pub approvals_path: PathBuf,
    pub settled_path: PathBuf,
    pub audit_path: PathBuf,
    pub browser_permissions_path: PathBuf,
    pub timeout: Duration,
    pub reviewer: Option<Arc<dyn Reviewer>>,
    pub providers_path: PathBuf,
}

impl BrokerEnv {
    pub fn production() -> Self {
        let home = dias_home_dir();
        let providers_path = home.join("providers.json");
        Self {
            approvals_path: home.join("approvals.json"),
            settled_path: home.join("approval-settled.json"),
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
    /// The TurnPool turn that owns this park (parallel-chat
    /// §2.4), stamped at park time from the TURN_META task-local.
    /// Decisions resolve by request id, so they can only ever
    /// release this turn; the stamp is what cards and observers
    /// use to attribute the park to its turn.
    turn_id: Option<String>,
    tool: String,
    class: BrokerClass,
    /// `"broker"` or `"consent"` (DESIGN §6).
    kind: &'static str,
    summary: String,
    /// Structured payment facts for the card (Payment class only).
    payment: Option<PaymentDetails>,
    created_at: u64,
    expires_at: u64,
    sender: Option<tokio::sync::oneshot::Sender<Decision>>,
    review: Option<Value>,
}

enum SettledStore {
    NotLoaded,
    Ready(Vec<SettledApproval>),
}

impl Default for SettledStore {
    fn default() -> Self {
        SettledStore::NotLoaded
    }
}

enum GrantStore {
    NotLoaded,
    Ready(Vec<BrokerGrant>),
    /// The approvals file exists but is unreadable/corrupt. Under
    /// the payments-only policy evaluations never consult this store
    /// (grants gate nothing); the snapshot reports the error and
    /// revoke fails until the file is fixed. (Auto Review config
    /// sharing the file degrades to defaults on load and stays
    /// fail-closed on save — see `load_auto_review_at`.)
    Broken(String),
}

#[derive(Default)]
struct BrokerInner {
    pending: Vec<PendingBroker>,
    grants: GrantStore,
    settled: SettledStore,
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

/// The permission broker: owns the parked pendings (payments only,
/// since the 2026-11-07 policy change) and the persisted grant store
/// (kept for approvals.json / API compatibility — grants no longer
/// gate anything) for one environment. The production instance is a
/// process global ([`global_broker`]); tests construct their own
/// against temp paths.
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

    /// Persist the full grant list; the in-memory store is updated
    /// by the caller only on success.
    fn persist_grants(&self, grants: &[BrokerGrant]) -> Result<(), String> {
        save_approvals_file(&self.env.approvals_path, grants)
    }

    /// Load the settled ledger on first use. A missing file is an
    /// empty ledger. A CORRUPT file also starts empty — safe
    /// because the ledger fabricates nothing: a late decision
    /// requires a record to exist, and the audit JSONL (written
    /// independently at every resolution) remains the forensic
    /// original from which the truth can always be recovered.
    fn ensure_settled(&self, inner: &mut BrokerInner) {
        if matches!(inner.settled, SettledStore::NotLoaded) {
            let records = std::fs::read_to_string(&self.env.settled_path)
                .ok()
                .and_then(|s| serde_json::from_str::<Vec<SettledApproval>>(&s).ok())
                .unwrap_or_default();
            inner.settled = SettledStore::Ready(records);
        }
    }

    /// Persist the settled ledger (whole-array JSON via the shared
    /// tmp+rename writer), pruning first: records older than 30
    /// days are dropped and at most the 200 newest are kept, so
    /// the file stays a small recent window, not an archive — the
    /// audit JSONL is the archive.
    fn persist_settled(&self, inner: &mut BrokerInner) {
        let SettledStore::Ready(records) = &mut inner.settled else {
            return;
        };
        let cutoff = now_secs().saturating_sub(30 * 24 * 3600);
        records.retain(|r| r.created_at >= cutoff);
        if records.len() > 200 {
            records.sort_by_key(|r| r.created_at);
            let excess = records.len() - 200;
            records.drain(..excess);
        }
        if let Ok(body) = serde_json::to_string_pretty(&*records) {
            // Best-effort like the audit append: a failed persist
            // must never fail the owner's decision or the parked
            // turn; the audit line for the same event is already
            // on disk.
            let _ = atomic_write_at(&self.env.settled_path, &body);
        }
    }

    /// Record one resolved park in the settled ledger. Called
    /// from `park()` — the choke point every resolution
    /// (decided / timeout / turn end) funnels through — and from
    /// `ParkGuard::drop` for a park whose future was aborted
    /// before it could reach that match.
    fn record_settled(&self, rec: SettledApproval) {
        let mut inner = self.lock();
        self.ensure_settled(&mut inner);
        if let SettledStore::Ready(records) = &mut inner.settled {
            records.push(rec);
        }
        self.persist_settled(&mut inner);
    }

    /// The settled records for the snapshot: oldest first, each
    /// annotated with its late-decision eligibility computed at
    /// snapshot time (the window is time-relative, so it is never
    /// stored on the record itself).
    fn settled_snapshot(&self) -> Vec<Value> {
        let now = now_secs();
        let mut inner = self.lock();
        self.ensure_settled(&mut inner);
        let SettledStore::Ready(records) = &inner.settled else {
            return Vec::new();
        };
        let mut sorted: Vec<&SettledApproval> = records.iter().collect();
        sorted.sort_by_key(|r| r.created_at);
        sorted
            .into_iter()
            .map(|rec| {
                let mut v = serde_json::to_value(rec).unwrap_or(Value::Null);
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("late_decidable".to_string(), json!(late_decidable_at(rec, now)));
                    obj.insert(
                        "late_window_ends_at".to_string(),
                        if rec.state == "expired" {
                            json!(rec.expires_at + LATE_DECISION_WINDOW_SECS)
                        } else {
                            Value::Null
                        },
                    );
                }
                v
            })
            .collect()
    }

    /// Decide an EXPIRED approval late (Q11/Q18): the pending is
    /// long gone (its turn timed out and was denied), but the
    /// settled record still stands, and inside
    /// [`LATE_DECISION_WINDOW_SECS`] the owner may settle it for
    /// real. The decision itself executes nothing — it is recorded
    /// on the record, audited, and the caller opens a continuation
    /// turn so the bot learns the outcome and may re-ask through
    /// the normal approval path if the work is still wanted.
    pub fn decide_late(&self, id: &str, decision: &str) -> LateDecideOutcome {
        let now = now_secs();
        let rec = {
            let mut inner = self.lock();
            self.ensure_settled(&mut inner);
            let SettledStore::Ready(records) = &mut inner.settled else {
                return LateDecideOutcome::NotFound;
            };
            let Some(rec) = records.iter_mut().find(|r| r.id == id) else {
                return LateDecideOutcome::NotFound;
            };
            if rec.state != "expired" || rec.late_decision.is_some() {
                return LateDecideOutcome::AlreadyDecided;
            }
            if !late_decidable_at(rec, now) {
                return LateDecideOutcome::TooLate;
            }
            let late = if matches!(decision, "allow_once" | "always") {
                "allow"
            } else {
                "deny"
            };
            rec.late_decision = Some(late.to_string());
            rec.late_decided_at = Some(now);
            rec.continuation = Some(ContinuationState {
                state: "queued".to_string(),
                error: None,
                finished_at: None,
            });
            let cloned = rec.clone();
            self.persist_settled(&mut inner);
            cloned
        };
        self.audit(
            "late_decision",
            &rec.id,
            &rec.bot_id,
            &rec.session_id,
            &rec.tool,
            broker_class_from_str(&rec.class),
            &rec.summary,
            "user",
            rec.late_decision.as_deref().unwrap_or("deny"),
            Some(json!({
                "late": true,
                "expired_at": rec.expires_at,
                "resolution": rec.resolution,
            })),
        );
        LateDecideOutcome::LateDecided(rec)
    }

    /// Advance one settled record's continuation state (Q11) as
    /// the follow-up turn progresses. Terminal states
    /// (done / failed / skipped) stamp `finished_at`.
    pub fn update_continuation(&self, id: &str, state: &str, error: Option<String>) {
        let mut inner = self.lock();
        self.ensure_settled(&mut inner);
        let SettledStore::Ready(records) = &mut inner.settled else {
            return;
        };
        let Some(rec) = records.iter_mut().find(|r| r.id == id) else {
            return;
        };
        let terminal = matches!(state, "done" | "failed" | "skipped");
        match &mut rec.continuation {
            Some(cont) => {
                cont.state = state.to_string();
                cont.error = error;
                if terminal {
                    cont.finished_at = Some(now_secs());
                }
            }
            None => {
                rec.continuation = Some(ContinuationState {
                    state: state.to_string(),
                    error,
                    finished_at: if terminal { Some(now_secs()) } else { None },
                });
            }
        }
        self.persist_settled(&mut inner);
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

/// The production broker (one per process, `$DIAS_HOME`-backed).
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

/// One live parked pending, as seen by park observers: the
/// request id is the park EPISODE's identity — the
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

/// Live parked pendings of one BOT on the production broker, any
/// session (P1: the Goal Runner's payment-park oracle — a parked
/// payment pauses the bot's continuation engine until the owner
/// resolves it). Same observer shape as [`pending_for_session`].
pub fn pending_for_bot(bot_id: &str) -> Vec<BrokerPendingInfo> {
    global_broker()
        .pending_infos()
        .into_iter()
        .filter(|p| p.bot_id == bot_id)
        .collect()
}

/// Whether the bot currently has a parked PAYMENT approval
/// (P1 hard stop: the Goal Runner never starts — and never
/// auto-proceeds past — a payment waiting on the owner).
pub fn bot_has_parked_payment(bot_id: &str) -> bool {
    pending_for_bot(bot_id)
        .iter()
        .any(|p| p.class == BrokerClass::Payment.as_str())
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
    /// The park's durable pending-question record id
    /// ([`super::park_questions`]): a dropped park clears its
    /// record too, so a dead wait never leaves a live question.
    pq_id: String,
    bot_id: String,
    session_id: String,
    tool: String,
    class: BrokerClass,
    summary: String,
    armed: bool,
    // Settled-ledger capture (Q11): the same fields `park()`
    // records at its outcome match, kept here so a park whose
    // future is DROPPED while armed (turn task aborted — the one
    // resolution path that never reaches the match) still lands
    // in the ledger as expired/turn_end instead of vanishing.
    turn_id: Option<String>,
    kind: &'static str,
    payment: Option<PaymentDetails>,
    review: Option<Value>,
    created_at: u64,
    expires_at: u64,
}

impl Drop for ParkGuard<'_> {
    fn drop(&mut self) {
        if self.armed && self.broker.remove_pending(&self.id) {
            super::park_questions::clear_by_id(&self.pq_id);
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
            // Settled ledger (Q11): the dropped park resolves as
            // expired/turn_end — the same final state the outcome
            // match in `park()` records for a turn that ends under
            // a live park — so its card settles instead of
            // disappearing with the aborted turn.
            self.broker.record_settled(SettledApproval {
                id: self.id.clone(),
                bot_id: self.bot_id.clone(),
                session_id: self.session_id.clone(),
                turn_id: self.turn_id.clone(),
                tool: self.tool.clone(),
                class: self.class.as_str().to_string(),
                kind: self.kind.to_string(),
                summary: self.summary.clone(),
                payment: self.payment.clone(),
                review: self.review.clone(),
                created_at: self.created_at,
                expires_at: self.expires_at,
                state: "expired".to_string(),
                resolution: "turn_end".to_string(),
                decided_at: None,
                late_decision: None,
                late_decided_at: None,
                continuation: None,
            });
            // IDEA 1 blocked wiring: this park is gone; if it was
            // the session's last live park, its ticket unblocks.
            self.broker.unblock_if_session_clear(&self.session_id);
        }
    }
}

enum ReviewRun {
    Disabled,
    Verdict { verdict: ReviewVerdict, cfg: AutoReviewConfig },
    Failure,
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

// ---------------------------------------------------------------------------
// Payment-submit browser classification (payments-only, 2026-11-07):
// a browser action that SUBMITS a payment or an order is a Payment
// and parks, decided from the same classify_refs probe the Phase 5
// gate already runs. False positives cost one approval card; false
// negatives are the failure mode, so an unreadable probe is treated
// as a payment by the caller (fail-closed for money).
// ---------------------------------------------------------------------------

/// Accessible-name phrases that mark a control as a payment / order
/// submission (EN + VI, per the owner's directive). Matched as whole
/// token sequences, case-insensitively: "Pay" matches, the "pay"
/// inside "Payment methods" does not fire on its own — the bare
/// "payment" phrase covers a control actually labeled "Payment".
pub const PAYMENT_CLICK_PHRASES: &[&str] = &[
    "pay",
    "pay now",
    "payment",
    "place order",
    "complete purchase",
    "checkout",
    "check out",
    "buy now",
    "order now",
    "confirm order",
    "paypal",
    "apple pay",
    "google pay",
    "thanh toán",
    "đặt hàng",
    "mua ngay",
    "hoàn tất đơn hàng",
    "xác nhận đơn hàng",
];

fn label_tokens(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// True when `label` contains any payment phrase as a whole-token
/// sequence.
pub fn payment_label_matches(label: &str) -> bool {
    let tokens = label_tokens(label);
    if tokens.is_empty() {
        return false;
    }
    PAYMENT_CLICK_PHRASES.iter().any(|phrase| {
        let pt = label_tokens(phrase);
        !pt.is_empty()
            && pt.len() <= tokens.len()
            && tokens.windows(pt.len()).any(|w| w == pt.as_slice())
    })
}

/// Whether one probed field is excused from payment classification:
/// a ref the sidecar could not resolve (bad_ref) or a bot with no
/// live page — in both cases the click provably cannot execute, so
/// its (absent) facts must not park anything.
fn payment_field_excused(f: &crate::tools::browser::TypeTargetField) -> bool {
    matches!(f.reason.as_deref(), Some("bad_ref") | Some("no_live_page"))
}

/// Decide whether a probed browser target set is a payment/order
/// submission: any non-excused field whose label matches a payment
/// phrase, or which is a submit control inside a form carrying
/// payment-card fields.
pub fn payment_click_decision(probe: &crate::tools::browser::TypeTargetProbe) -> bool {
    probe.fields.iter().any(|f| {
        !payment_field_excused(f)
            && (f.label.as_deref().is_some_and(payment_label_matches)
                || (f.is_submit_control && f.form_has_card_fields))
    })
}

/// The payment phrase a probe field matched, for the card summary.
fn payment_field_label(probe: &crate::tools::browser::TypeTargetProbe) -> Option<String> {
    probe.fields.iter().find_map(|f| {
        if payment_field_excused(f) {
            return None;
        }
        f.label
            .clone()
            .filter(|l| payment_label_matches(l))
    })
}

impl Broker {
    /// Classify one call (DESIGN §2). `None` = not brokered; the
    /// caller falls back to the legacy gate, byte-identical.
    pub fn classify_call(&self, tool: &str, args: &Value) -> Option<Classified> {
        if let Some(class) = classify_by_name(tool) {
            let payment = if class == BrokerClass::Payment {
                payment_details_for(tool, args)
            } else {
                None
            };
            return Some(Classified {
                class,
                summary: broker_summary(class, tool, args, None),
                payment,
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
                payment: None,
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
            return ReviewRun::Failure;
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
                ReviewRun::Failure
            }
            Err(_) => {
                self.audit_review(request_id, ident, tool, class, summary, "auto_review", "unavailable", None, &model_label, &cfg);
                ReviewRun::Failure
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

    /// Reviewed-but-not-brokered classes (FileWrite / BrowserAction)
    /// under the payments-only policy:
    /// the secret shield still runs (a protection, not an approval);
    /// the call then proceeds immediately with an `auto_allowed`
    /// audit event — no review, no park. A payment-SUBMIT browser
    /// action never reaches this path: the policy layer classifies
    /// it Payment and parks it via [`Broker::evaluate`].
    pub async fn evaluate_reviewed(&self, ident: &TurnIdentity, tool: &str, args: &Value, classified: &Classified, cancel: Option<Arc<crate::harness::cancel::CancelSignal>>) -> Result<(), String> {
        let _ = cancel;
        let class = classified.class;
        let summary = classified.summary.clone();
        let request_id = { let mut inner = self.lock(); inner.seq += 1; format!("brok_{}_{}", now_secs(), inner.seq) };
        if let Some(store) = crate::security::shield().first_hit(&args.to_string()) {
            self.audit_secret_egress(&request_id, ident, tool, store);
            return Err(format!("blocked: outbound content contains a known {} secret (secret_egress); tool '{tool}' was not executed. Dias never sends its own stored secrets out — rewrite the content without the secret value (refer to the credential by name if it matters) and try again.", store.label()));
        }
        self.audit(
            "auto_allowed",
            &request_id,
            &ident.bot_id,
            &ident.session_id,
            tool,
            class,
            &summary,
            "policy",
            "auto_allowed",
            None,
        );
        Ok(())
    }

    /// Classify a reviewed-but-not-brokered call, or None.
    pub fn classify_reviewed_call(&self, tool: &str, args: &Value) -> Option<Classified> {
        if tool == "browser_click"
            || tool == "browser_type"
            || tool == "browser_dialog"
            || tool == "browser_upload"
            || tool == "browser_wait"
            || tool == "browser_scroll"
            || tool == "browser_close_tab"
        {
            // Browser actions (incl. the dialog/upload/wait/scroll/tab
            // tools): classified + audited, auto-allowed under the
            // payments-only policy. A payment click still parks in
            // `classify_call`'s probe path BEFORE dispatch, so a
            // dialog answered here can only belong to a click that
            // was already allowed — no second parking path.
            return Some(Classified { class: BrokerClass::BrowserAction, summary: broker_summary(BrokerClass::BrowserAction, tool, args, None), payment: None });
        }
        if FILE_WRITE_TOOLS.contains(&tool) && file_targets_all_inside(tool, args) {
            return Some(Classified { class: BrokerClass::FileWrite, summary: broker_summary(BrokerClass::FileWrite, tool, args, None), payment: None });
        }
        None
    }

    /// Evaluate one brokered call under the payments-only policy.
    /// Order:
    /// 1. Secret shield — a scanner, not an approval: a known-secret
    ///    hit denies immediately, for every class including Payment.
    /// 2. Class deny floors (shell catastrophic list;
    ///    browser-permissions fill deny) — protections that never
    ///    had an override; they deny without any card.
    /// 3. Payment: Auto Review may decide (deny blocks; allow
    ///    releases only with a cited allow+auto_approve rule,
    ///    deny-citation veto intact); otherwise the call parks for
    ///    the owner's Allow once / Deny (900s timeout → deny).
    /// 4. Every other class resolves immediately: audit event
    ///    `auto_allowed` (decision `auto_allowed`, source `policy`)
    ///    and `Ok(())` — classification + forensics survive, the
    ///    prompt does not. Remembered grants no longer gate anything
    ///    (retired with the prompt); the grant store code remains
    ///    only as approvals.json / API compatibility.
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
        // before the floor, and never as a park: the owner must not
        // be asked to approve sending Dias's own stored secret out.
        // This is the choke point every broker-classified call
        // passes (turn policy, the /api/tools/run handler).
        if let Some(store) = crate::security::shield().first_hit(&args.to_string()) {
            self.audit_secret_egress(&request_id, ident, tool, store);
            return Err(format!(
                "blocked: outbound content contains a known {} secret (secret_egress); \
                 tool '{tool}' was not executed. Dias never sends its own stored secrets \
                 out — if the user wants this value somewhere, they can paste it themselves.",
                store.label()
            ));
        }
        // Sticky payment denial (scoped repeat guard): on an
        // AUTONOMOUS turn, a payment call whose fingerprint matches
        // a charge the owner already denied for the bot's running
        // goal is refused outright — no review, no park, no second
        // card. Without this, a denied charge was retried verbatim
        // by the next self-started run and parked again, burning a
        // full turn per cycle on a question the owner had already
        // answered. Ordinary turns never take this branch: the
        // owner is present and a fresh park is the honest move.
        if ident.autonomous && class == BrokerClass::Payment {
            let fp = super::goal_runner::PaymentFingerprint {
                tool: tool.to_string(),
                amount: classified
                    .payment
                    .as_ref()
                    .and_then(|p| p.amount.clone()),
                currency: classified
                    .payment
                    .as_ref()
                    .and_then(|p| p.currency.clone()),
                description: classified
                    .payment
                    .as_ref()
                    .and_then(|p| p.description.clone()),
            };
            if let Some(record) =
                super::goal_runner::denied_payment_for(&ident.bot_id, &fp)
            {
                self.audit(
                    "denied_sticky_block",
                    &request_id,
                    &ident.bot_id,
                    &ident.session_id,
                    tool,
                    class,
                    &summary,
                    "goal_runner",
                    "deny",
                    Some(json!({
                        "denied_payment_id": record.id,
                        "goal_id": record.goal_id,
                        "goal_title": record.goal_title,
                        "denied_at": record.denied_at,
                    })),
                );
                return Err(format!(
                    "approval broker: this charge was already denied by the owner \
                     for the goal \"{}\" and will not be asked again (tool '{tool}' \
                     was not executed). The step stays blocked until the owner \
                     lifts the denial or changes the goal — do not retry this \
                     charge or rephrase it; work on something else, or report \
                     to the owner that the step is waiting on them.",
                    record.goal_title.as_deref().unwrap_or("the current goal")
                ));
            }
        }
        // Class deny floors (shell catastrophic list;
        // browser-permissions deny for fills). These are protections,
        // not approvals — under the old policy no approval could
        // override them either.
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
                 no approval can override it. Do not retry it or rephrase it to \
                 get around the floor — drop the destructive part, continue with \
                 a safe alternative that stays inside the bot's own workspace, \
                 or tell the owner plainly what could not be done."
            ));
        }
        // Payments-only: every non-payment class auto-allows here.
        if class != BrokerClass::Payment {
            self.audit(
                "auto_allowed",
                &request_id,
                &ident.bot_id,
                &ident.session_id,
                tool,
                class,
                &summary,
                "policy",
                "auto_allowed",
                None,
            );
            return Ok(());
        }
        // Payment: Auto Review first (it may auto-decide a payment
        // per the owner's rules; deny blocks), then park for the
        // owner. Fail-closed to asking: ask / allow-without-citation
        // / reviewer failure all park with the annotation.
        let review = self.run_review(ident, tool, class, &summary, &sha, &request_id).await;
        let annotation = match review {
            ReviewRun::Disabled => None,
            ReviewRun::Verdict { verdict, cfg } => {
                match verdict.verdict {
                    ReviewVerdictKind::Deny => {
                        return Err(format!(
                            "auto review denied this call: {} (tool '{tool}' was not executed). \
                             Do not retry it as-is — change what the review objected to \
                             (amount, recipient, or the payment itself), or tell the owner \
                             what was blocked and let them decide how to proceed.",
                            verdict.reason
                        ));
                    }
                    ReviewVerdictKind::Allow if Self::review_allows_release(&verdict, &cfg) => {
                        self.audit("auto_allowed", &request_id, &ident.bot_id, &ident.session_id, tool, class, &summary, "auto_review", "auto_allowed", None);
                        return Ok(());
                    }
                    _ => Some(Self::review_annotation(&verdict, &cfg)),
                }
            }
            ReviewRun::Failure => Some(Self::unavailable_annotation()),
        };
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
        _args: &Value,
        classified: &Classified,
        kind: &'static str,
        request_id: String,
        cancel: Option<Arc<crate::harness::cancel::CancelSignal>>,
        review: Option<Value>,
    ) -> Result<(), String> {
        let (tx, rx) = tokio::sync::oneshot::channel::<Decision>();
        let now = now_secs();
        // Settled-ledger capture (Q11): the pending's own
        // timestamps + turn stamp, taken at registration so the
        // record written at resolution below describes the park
        // exactly as the card showed it.
        let turn_id = current_park_turn_id();
        let expires_at = now + self.env.timeout.as_secs();
        {
            let mut inner = self.lock();
            inner.pending.push(PendingBroker {
                id: request_id.clone(),
                bot_id: ident.bot_id.clone(),
                session_id: ident.session_id.clone(),
                turn_id: turn_id.clone(),
                tool: tool.to_string(),
                class: classified.class,
                kind,
                summary: classified.summary.clone(),
                payment: classified.payment.clone(),
                created_at: now,
                expires_at,
                sender: Some(tx),
                review: review.clone(),
            });
        }
        self.audit(
            "requested",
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
        // Pending-question lifecycle: this park's question is a
        // durable record for as long as the park stands. Raising
        // the SAME question again (an identical parked call in the
        // same turn) reuses the record — the owner never sees two
        // live questions for the same parked work — and every
        // resolution path below clears exactly this record (by id,
        // so a replacement question is never cleared by mistake).
        let (pq_record, _pq_outcome) = super::park_questions::raise(
            super::park_questions::KIND_PAYMENT,
            &ident.bot_id,
            &ident.session_id,
            tool,
            &classified.summary,
            self.env.timeout.as_secs() as i64,
        );
        let mut guard = ParkGuard {
            broker: self,
            id: request_id.clone(),
            pq_id: pq_record.id.clone(),
            bot_id: ident.bot_id.clone(),
            session_id: ident.session_id.clone(),
            tool: tool.to_string(),
            class: classified.class,
            summary: classified.summary.clone(),
            armed: true,
            turn_id: turn_id.clone(),
            kind,
            payment: classified.payment.clone(),
            review: review.clone(),
            created_at: now,
            expires_at,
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
        // Every resolution (allow / deny / timeout / turn end)
        // clears the park's durable pending-question record.
        super::park_questions::clear_by_id(&pq_record.id);
        // IDEA 1 blocked wiring: every resolution path (allow /
        // deny / timeout / turn end) funnels through here — unblock
        // the ticket when this was the session's last live park.
        self.unblock_if_session_clear(&ident.session_id);
        // Settled ledger (Q11): this match is the single choke
        // point every resolution funnels through, so the record is
        // written here exactly once per park — decided parks close
        // as approved/denied, timeout and turn-end resolutions
        // close as expired (the only records a late decision can
        // later settle).
        let (settled_state, settled_resolution, settled_decided_at) = match &outcome {
            ParkOutcome::Decided(Decision::AllowOnce) => {
                ("approved", "decided", Some(now_secs()))
            }
            ParkOutcome::Decided(Decision::Deny) => ("denied", "decided", Some(now_secs())),
            ParkOutcome::Decided(Decision::DenyTurnEnd) | ParkOutcome::TurnEnded => {
                ("expired", "turn_end", None)
            }
            ParkOutcome::Timeout => ("expired", "timeout", None),
        };
        self.record_settled(SettledApproval {
            id: request_id.clone(),
            bot_id: ident.bot_id.clone(),
            session_id: ident.session_id.clone(),
            turn_id,
            tool: tool.to_string(),
            class: classified.class.as_str().to_string(),
            kind: kind.to_string(),
            summary: classified.summary.clone(),
            payment: classified.payment.clone(),
            review,
            created_at: now,
            expires_at,
            state: settled_state.to_string(),
            resolution: settled_resolution.to_string(),
            decided_at: settled_decided_at,
            late_decision: None,
            late_decided_at: None,
            continuation: None,
        });
        match outcome {
            ParkOutcome::Decided(Decision::AllowOnce) => {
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
                Ok(())
            }
            ParkOutcome::Decided(Decision::Deny) => {
                self.audit(
                    "denied",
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
                     turn ended before a decision was made; the call was not executed. \
                     Do not retry it in this turn — tell the owner the payment is \
                     still outstanding; if they still want it, they can ask again \
                     and a fresh approval card will be shown."
                ))
            }
            ParkOutcome::Timeout => {
                self.audit(
                    "timeout",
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
                     '{tool}' was not executed. Do not retry it in this turn — \
                     tell the owner the payment is still outstanding; if they \
                     still want it, they can ask again and a fresh approval \
                     card will be shown.",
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

    /// Decide one parked broker request. Under the payments-only
    /// policy (2026-11-07) remembered approvals are retired:
    /// `allow_remember` is rejected for EVERY pending
    /// (RememberNotAllowed — the request stays parked; nothing is
    /// persisted, nothing is released), because a payment must
    /// always be approved fresh. `allow_once` / `always` release
    /// once; anything else denies.
    pub fn decide(&self, id: &str, decision: &str) -> DecideOutcome {
        let (outcome, denied_payment) = {
            let mut inner = self.lock();
            let now = now_secs();
            let Some(pos) = inner
                .pending
                .iter()
                .position(|p| p.id == id && p.expires_at > now)
            else {
                return DecideOutcome::NotFound;
            };
            if decision == "allow_remember" {
                return DecideOutcome::RememberNotAllowed;
            }
            let mut pending = inner.pending.remove(pos);
            let Some(sender) = pending.sender.take() else {
                return DecideOutcome::NotFound;
            };
            let outcome = match decision {
                "allow_once" | "always" => {
                    let _ = sender.send(Decision::AllowOnce);
                    DecideOutcome::GrantedOnce
                }
                _ => {
                    let _ = sender.send(Decision::Deny);
                    DecideOutcome::Denied
                }
            };
            // Sticky payment denial (scoped repeat guard): an
            // explicit owner deny of a payment card is remembered
            // against the bot's running goal, so the next
            // autonomous run does not park the identical charge
            // again. Only this explicit decide path records —
            // timeouts and turn-end resolutions never reach here.
            // Whether the denial sticks (a goal is actually
            // running for this bot) is the store's call.
            let denied_payment = if matches!(outcome, DecideOutcome::Denied)
                && pending.class == BrokerClass::Payment
            {
                Some((
                    pending.bot_id.clone(),
                    super::goal_runner::PaymentFingerprint {
                        tool: pending.tool.clone(),
                        amount: pending
                            .payment
                            .as_ref()
                            .and_then(|p| p.amount.clone()),
                        currency: pending
                            .payment
                            .as_ref()
                            .and_then(|p| p.currency.clone()),
                        description: pending
                            .payment
                            .as_ref()
                            .and_then(|p| p.description.clone()),
                    },
                    pending.id.clone(),
                ))
            } else {
                None
            };
            (outcome, denied_payment)
        };
        if let Some((bot_id, fp, approval_id)) = denied_payment {
            // Best-effort: a failed record must never fail the
            // owner's decision itself.
            let _ = super::goal_runner::record_denied_payment(
                &bot_id,
                fp,
                &approval_id,
            );
        }
        outcome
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
        self.pending_infos()
            .into_iter()
            .filter(|p| p.session_id == session_id)
            .collect()
    }

    /// Every live parked pending on this broker, in the observer
    /// shape of [`Broker::pending_for_session`]. Same liveness
    /// rule (an expired-but-unswept pending is not live).
    pub fn pending_infos(&self) -> Vec<BrokerPendingInfo> {
        let now = now_secs();
        let inner = self.lock();
        inner
            .pending
            .iter()
            .filter(|p| p.expires_at > now)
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

    /// Live parked pendings owned by one TurnPool turn
    /// (parallel-chat §2.4): a park belongs to exactly one turn,
    /// so this is the observer a per-turn surface (bubble Stop,
    /// turn teardown) reads.
    pub fn pending_for_turn(&self, turn_id: &str) -> Vec<BrokerPendingInfo> {
        let now = now_secs();
        let inner = self.lock();
        inner
            .pending
            .iter()
            .filter(|p| p.expires_at > now && p.turn_id.as_deref() == Some(turn_id))
            .map(|p| BrokerPendingInfo {
                id: p.id.clone(),
                bot_id: p.bot_id.clone(),
                session_id: p.session_id.clone(),
                tool: p.tool.clone(),
                class: p.class.as_str().to_string(),
            })
            .collect()
    }

    /// Resolve every parked pending owned by one TurnPool turn
    /// to Deny (turn-scoped teardown). Parks of sibling turns —
    /// same bot, same session, different turn_id — are untouched.
    /// Returns how many were resolved.
    pub fn deny_turn_id_pendings(&self, turn_id: &str) -> usize {
        self.deny_pendings_matching(|p| p.turn_id.as_deref() == Some(turn_id))
    }

    /// Resolve every parked pending of one bot to Deny, across all
    /// of its sessions. Used when the bot is deleted: its parked
    /// turns can never be decided from that bot's (now gone) DM, so
    /// they are released immediately instead of lingering until the
    /// broker timeout. Returns how many were resolved.
    pub fn deny_bot_pendings(&self, bot_id: &str) -> usize {
        self.deny_pendings_matching(|p| p.bot_id == bot_id)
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
        let settled = self.settled_snapshot();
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
                    "turn_id": p.turn_id,
                    "class": p.class.as_str(),
                    "kind": p.kind,
                    "summary": p.summary,
                    "payment": p.payment.clone().map(|d| serde_json::to_value(d).unwrap_or(Value::Null)).unwrap_or(Value::Null),
                    "review": p.review.clone().unwrap_or(Value::Null),
                })
            })
            .collect();
        json!({
            "pending": pending,
            "grants": grants,
            "settled": settled,
        })
    }
}

#[cfg(test)]
#[path = "approvals_tests.rs"]
mod tests;
