//! Work contracts for bot-to-bot assignments.
//!
//! A plain DM assignment leaves the definition of "done" to the
//! receiving bot's model: a strong model writes the file, checks it,
//! and reports with evidence; a weaker one answers thin, in the
//! wrong shape, or claims work that never happened — the sender
//! cannot tell the difference. A work contract narrows the model's
//! freedom at exactly the points a machine can check, so the RESULT
//! converges across models on the dimensions that are verifiable:
//! completeness, evidence, shape, and real artifacts.
//!
//! The mechanism wraps the existing DM rails (it replaces none of
//! them — the secret shield, the cold-DM caps, the depth and
//! ping-pong guards all run first, unchanged):
//!
//! 1. **Typed assignment.** A `dm_bot` call may carry a contract:
//!    a `goal`, `inputs`, a `done_when` list of MACHINE-CHECKABLE
//!    conditions, and a `result_schema` of required result fields.
//!    Only three check kinds exist — an artifact exists (and is not
//!    empty) at a workspace path, a check command exits 0, a named
//!    result field is present and non-empty. Anything not declared
//!    is recorded as not checked; the contract never invents
//!    conditions the assigner did not state.
//! 2. **Fixed procedure frame.** The recipient's turn carries the
//!    same canonical procedure block for every model (rendered by
//!    [`contract_prompt_block`]): read the contract, work to each
//!    `done_when`, self-check, submit through `work_submit`.
//! 3. **Structured submission.** The recipient submits through the
//!    `work_submit` tool (status + result fields + evidence
//!    pointers). A free-text reply is not a submission.
//! 4. **Deterministic verification.** Core — never the model's word
//!    — measures every declared condition against the recipient's
//!    own workspace: files are stat'ed inside the jail, check
//!    commands run inside the jail through the same broker
//!    classification + audit as a normal `shell_run` call (a
//!    payment-class command parks exactly as usual and so is never
//!    run by the contract path without the owner's decision), and
//!    result fields are read from the recorded submission.
//! 5. **Bounded repair + honest escalation.** A failed verification
//!    is NOT accepted: the recipient gets the exact gap list back
//!    for a repair turn, at most [`MAX_REPAIR_ROUNDS`] rounds. Still
//!    failing after that, the contract stays OPEN, the DM resolves
//!    as failed with the true status and the gap list, and the
//!    escalation is logged for the owner — never marked done.
//!
//! Records persist to `$DIAS_HOME/work_contracts.json` (one record
//! per contracted DM, linked by `dm_id`), so an open contract and
//! its verification history survive a restart.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::state::{dias_home_dir, now_epoch};

/// Repair turns allowed after the first failed verification. The
/// recipient gets the initial turn plus at most this many repair
/// turns before the contract escalates to the owner.
pub const MAX_REPAIR_ROUNDS: u8 = 2;
/// Caps on contract size: a contract is a checklist, not a spec
/// document. Oversized contracts are rejected at parse time.
pub const MAX_DONE_CHECKS: usize = 12;
pub const MAX_RESULT_FIELDS: usize = 12;
pub const MAX_INPUTS: usize = 12;
/// Wall-clock allowance for one verification pass (check commands
/// carry their own per-command timeout; this bounds the whole
/// gate) — part of the contracted-DM leash arithmetic.
pub const VERIFY_ALLOWANCE_SECS: u64 = 120;
/// Total leash for a contracted DM exchange: every turn gets the
/// standard recipient leash, plus the verification allowance.
pub const CONTRACT_EXCHANGE_LEASH_SECS: u64 =
    (1 + MAX_REPAIR_ROUNDS as u64) * crate::groups::dm::DM_RECIPIENT_LEASH_SECS
        + VERIFY_ALLOWANCE_SECS;
/// Backstop wait for the synchronous `dm_bot` caller on a
/// contracted DM: the exchange leash plus the usual wait grace.
pub const CONTRACT_DM_TIMEOUT_SECS: u64 =
    CONTRACT_EXCHANGE_LEASH_SECS + crate::groups::dm::DM_WAIT_GRACE_SECS;

// ---------------------------------------------------------------------------
// Contract types
// ---------------------------------------------------------------------------

/// One machine-checkable completion condition. Only these three
/// kinds exist — a condition a machine cannot measure does not
/// belong in `done_when` (it belongs in the task text, where it is
/// guidance, not a gate).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DoneCheck {
    /// A file exists at this workspace-relative path and is not
    /// empty.
    ArtifactExists { path: String },
    /// This command, run in the recipient's workspace through the
    /// normal broker gate, exits with code 0.
    CommandExitZero { command: String },
    /// The named field is present and non-empty in the submitted
    /// result.
    ResultField { field: String },
}

impl DoneCheck {
    /// Stable kind label for records and reports.
    pub fn kind(&self) -> &'static str {
        match self {
            DoneCheck::ArtifactExists { .. } => "artifact_exists",
            DoneCheck::CommandExitZero { .. } => "command_exit_zero",
            DoneCheck::ResultField { .. } => "result_field",
        }
    }

    /// Human label naming the exact condition, used in the
    /// procedure frame, gap lists and the final structured result —
    /// one canonical wording everywhere.
    pub fn label(&self) -> String {
        match self {
            DoneCheck::ArtifactExists { path } => format!("artifact_exists \"{path}\""),
            DoneCheck::CommandExitZero { command } => {
                format!("command_exit_zero \"{command}\"")
            }
            DoneCheck::ResultField { field } => format!("result_field \"{field}\""),
        }
    }

    /// Sender-authored text carried by this check (scanned by the
    /// cold-DM secret shield together with the task text).
    fn scan_text(&self) -> String {
        match self {
            DoneCheck::ArtifactExists { path } => path.clone(),
            DoneCheck::CommandExitZero { command } => command.clone(),
            DoneCheck::ResultField { field } => field.clone(),
        }
    }
}

/// The parsed, validated contract argument of a `dm_bot` call —
/// the assigner's declaration, before it is bound to a DM row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractDraft {
    pub goal: String,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub done_when: Vec<DoneCheck>,
    #[serde(default)]
    pub result_fields: Vec<String>,
}

impl ContractDraft {
    /// All sender-authored contract text, for the cold-DM
    /// send-side secret-shield scan (the contract rides the same
    /// DM, so its text gets the same scan as the task text).
    pub fn shield_scan_text(&self) -> String {
        let mut parts = vec![self.goal.clone()];
        parts.extend(self.inputs.iter().cloned());
        parts.extend(self.done_when.iter().map(DoneCheck::scan_text));
        parts.extend(self.result_fields.iter().cloned());
        parts.join("\n")
    }
}

/// Parse + validate the `contract` argument of a `dm_bot` call.
/// `task` is the DM's task text: when the contract omits `goal`,
/// the goal IS the task (the assigner stated the work there).
/// Returns a human-readable rejection for malformed contracts —
/// a contract the machine cannot check exactly as written is
/// refused, never silently weakened.
pub fn parse_contract_arg(arg: &Value, task: &str) -> Result<ContractDraft, String> {
    let obj = arg
        .as_object()
        .ok_or("contract must be an object with goal / inputs / done_when / result_fields")?;
    let goal = obj
        .get("goal")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| task.trim())
        .to_string();
    if goal.is_empty() {
        return Err("contract goal is empty and the task text is empty too".to_string());
    }
    let inputs = parse_string_list(obj, "inputs", MAX_INPUTS)?;
    let result_fields = parse_string_list(obj, "result_fields", MAX_RESULT_FIELDS)?;
    let mut done_when = Vec::new();
    if let Some(raw) = obj.get("done_when") {
        let arr = raw
            .as_array()
            .ok_or("contract done_when must be an array of check objects")?;
        if arr.len() > MAX_DONE_CHECKS {
            return Err(format!(
                "contract done_when has {} checks (max {MAX_DONE_CHECKS}) — a contract is a checklist, not a spec",
                arr.len()
            ));
        }
        for (i, item) in arr.iter().enumerate() {
            done_when.push(parse_done_check(item).map_err(|e| format!("done_when[{i}]: {e}"))?);
        }
    }
    if done_when.is_empty() && result_fields.is_empty() {
        return Err(
            "contract declares nothing machine-checkable: give done_when checks and/or result_fields, \
             or send a plain DM without a contract"
                .to_string(),
        );
    }
    Ok(ContractDraft {
        goal,
        inputs,
        done_when,
        result_fields,
    })
}

fn parse_string_list(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    max: usize,
) -> Result<Vec<String>, String> {
    let Some(raw) = obj.get(key) else {
        return Ok(Vec::new());
    };
    let arr = raw
        .as_array()
        .ok_or_else(|| format!("contract {key} must be an array of strings"))?;
    if arr.len() > max {
        return Err(format!(
            "contract {key} has {} entries (max {max})",
            arr.len()
        ));
    }
    let mut out = Vec::new();
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("contract {key} entries must be strings"))?
            .trim()
            .to_string();
        if s.is_empty() {
            return Err(format!("contract {key} entries must not be empty"));
        }
        out.push(s);
    }
    Ok(out)
}

fn parse_done_check(item: &Value) -> Result<DoneCheck, String> {
    let obj = item
        .as_object()
        .ok_or("check must be an object like {\"type\":\"artifact_exists\",\"path\":\"...\"}")?;
    let ty = obj
        .get("type")
        .and_then(Value::as_str)
        .ok_or("check is missing its \"type\"")?;
    let need_str = |key: &str| -> Result<String, String> {
        obj.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("{ty} check needs a non-empty \"{key}\""))
    };
    match ty {
        "artifact_exists" => Ok(DoneCheck::ArtifactExists {
            path: need_str("path")?,
        }),
        "command_exit_zero" => Ok(DoneCheck::CommandExitZero {
            command: need_str("command")?,
        }),
        "result_field" => Ok(DoneCheck::ResultField {
            field: need_str("field")?,
        }),
        other => Err(format!(
            "unknown check type \"{other}\" — the machine-checkable kinds are \
             artifact_exists, command_exit_zero, result_field"
        )),
    }
}

// ---------------------------------------------------------------------------
// Durable record
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContractStatus {
    /// Assigned; verification has not (yet) passed.
    Open,
    /// A submission passed every declared check.
    Verified,
    /// Verification failed past the repair budget, or the
    /// recipient declared it cannot complete: the work is NOT
    /// done and the owner has the true status + gap list.
    Escalated,
}

impl ContractStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            ContractStatus::Open => "open",
            ContractStatus::Verified => "verified",
            ContractStatus::Escalated => "escalated",
        }
    }
}

/// The measured outcome of one declared condition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckOutcome {
    /// Canonical condition label ([`DoneCheck::label`]).
    pub check: String,
    pub kind: String,
    pub passed: bool,
    /// What the machine measured — never the model's claim.
    pub detail: String,
}

/// One verification pass over one submission (or over a turn that
/// produced no submission at all).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyAttempt {
    /// 0 = the initial turn; 1..=MAX_REPAIR_ROUNDS = repair turns.
    pub round: u8,
    pub at: i64,
    /// The submission's declared status (`done` /
    /// `cannot_complete`), or `None` when the turn ended with no
    /// `work_submit` call.
    #[serde(default)]
    pub submission_status: Option<String>,
    pub outcomes: Vec<CheckOutcome>,
    /// The exact gaps handed back for a repair turn (empty when
    /// every check passed).
    pub gaps: Vec<String>,
}

impl VerifyAttempt {
    pub fn all_passed(&self) -> bool {
        !self.outcomes.is_empty() && self.outcomes.iter().all(|o| o.passed)
    }
}

/// One contracted assignment, durable across restarts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkContract {
    pub id: String,
    /// The DM row this contract is bound to (`bot_dms` ledger).
    pub dm_id: String,
    pub from_bot_id: String,
    pub from_bot_name: String,
    pub to_bot_id: String,
    pub to_bot_name: String,
    pub goal: String,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub done_when: Vec<DoneCheck>,
    #[serde(default)]
    pub result_fields: Vec<String>,
    pub status: ContractStatus,
    /// Repair turns consumed so far.
    #[serde(default)]
    pub repair_rounds_used: u8,
    #[serde(default)]
    pub attempts: Vec<VerifyAttempt>,
    /// The verified submission's result fields (only set when
    /// status is Verified) — what the sender synthesizes from.
    #[serde(default)]
    pub result: BTreeMap<String, Value>,
    /// The verified submission's evidence pointers, as submitted
    /// (pointers, not proof — proof is the outcomes above).
    #[serde(default)]
    pub evidence: Vec<String>,
    /// Closing note for escalations (the honest reason).
    #[serde(default)]
    pub closing_note: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl WorkContract {
    /// Every condition the gate enforces: the declared `done_when`
    /// checks plus one result-field check per `result_schema`
    /// field (deduplicated against explicit result_field checks).
    pub fn effective_checks(&self) -> Vec<DoneCheck> {
        let mut checks = self.done_when.clone();
        for field in &self.result_fields {
            let dup = checks
                .iter()
                .any(|c| matches!(c, DoneCheck::ResultField { field: f } if f == field));
            if !dup {
                checks.push(DoneCheck::ResultField {
                    field: field.clone(),
                });
            }
        }
        checks
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ContractStore {
    #[serde(default)]
    contracts: Vec<WorkContract>,
    #[serde(default)]
    seq: u64,
}

/// Records kept after they close — the store is an audit trail,
/// pruned oldest-first past this bound.
const MAX_CONTRACTS_KEPT: usize = 500;

fn store_path_at(home: &Path) -> PathBuf {
    home.join("work_contracts.json")
}

fn load_store_at(home: &Path) -> ContractStore {
    std::fs::read_to_string(store_path_at(home))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_store_at(home: &Path, store: &ContractStore) -> Result<(), String> {
    let body = serde_json::to_string_pretty(store)
        .map_err(|e| format!("work contract store encode: {e}"))?;
    // Temp file + rename, so a crash mid-write never leaves a torn
    // store behind.
    let tmp = home.join("work_contracts.json.tmp");
    std::fs::write(&tmp, body).map_err(|e| format!("work contract store write: {e}"))?;
    std::fs::rename(&tmp, store_path_at(home))
        .map_err(|e| format!("work contract store rename: {e}"))
}

/// Serializes every load→mutate→save cycle on the contract store
/// (same discipline as the goal-runner store: concurrent writers
/// must never load the same snapshot and drop each other's rows).
static STORE_WRITE_LOCK: Mutex<()> = Mutex::new(());

fn store_write_lock() -> std::sync::MutexGuard<'static, ()> {
    STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn mutate_store_at<T>(home: &Path, f: impl FnOnce(&mut ContractStore) -> (bool, T)) -> T {
    let _guard = store_write_lock();
    let mut store = load_store_at(home);
    let (dirty, out) = f(&mut store);
    if dirty {
        if let Err(e) = save_store_at(home, &store) {
            eprintln!("[dias-core] work contract store save failed: {e}");
        }
    }
    out
}

static CONTRACT_SEQ: AtomicU64 = AtomicU64::new(1);

/// Create + persist a contract bound to a freshly persisted DM
/// row. Called by the DM executor only after every DM guard has
/// passed (shield, caps, validation) — a contract never weakens or
/// replaces those guards, it wraps the assignment they admitted.
pub fn create_contract(
    dm_id: &str,
    from_bot_id: &str,
    from_bot_name: &str,
    to_bot_id: &str,
    to_bot_name: &str,
    draft: &ContractDraft,
) -> Result<WorkContract, String> {
    let home = dias_home_dir();
    let now = now_epoch();
    let seq = CONTRACT_SEQ.fetch_add(1, Ordering::Relaxed);
    let contract = WorkContract {
        id: format!("wc_{now}_{seq}"),
        dm_id: dm_id.to_string(),
        from_bot_id: from_bot_id.to_string(),
        from_bot_name: from_bot_name.to_string(),
        to_bot_id: to_bot_id.to_string(),
        to_bot_name: to_bot_name.to_string(),
        goal: draft.goal.clone(),
        inputs: draft.inputs.clone(),
        done_when: draft.done_when.clone(),
        result_fields: draft.result_fields.clone(),
        status: ContractStatus::Open,
        repair_rounds_used: 0,
        attempts: Vec::new(),
        result: BTreeMap::new(),
        evidence: Vec::new(),
        closing_note: None,
        created_at: now,
        updated_at: now,
    };
    let saved = contract.clone();
    mutate_store_at(&home, |store| {
        store.contracts.push(saved);
        if store.contracts.len() > MAX_CONTRACTS_KEPT {
            let excess = store.contracts.len() - MAX_CONTRACTS_KEPT;
            store.contracts.drain(..excess);
        }
        store.seq += 1;
        (true, ())
    });
    Ok(contract)
}

/// Read one contract by id (fresh from disk — the store is the
/// shared truth between the executor and any later reader).
pub fn get_contract(id: &str) -> Option<WorkContract> {
    load_store_at(&dias_home_dir())
        .contracts
        .into_iter()
        .find(|c| c.id == id)
}

/// Append one verification attempt and advance the repair counter.
pub fn record_attempt(id: &str, attempt: VerifyAttempt) {
    let home = dias_home_dir();
    mutate_store_at(&home, |store| {
        if let Some(c) = store.contracts.iter_mut().find(|c| c.id == id) {
            c.repair_rounds_used = attempt.round;
            c.attempts.push(attempt);
            c.updated_at = now_epoch();
            (true, ())
        } else {
            (false, ())
        }
    });
}

/// Close a contract as verified, carrying the accepted result.
pub fn close_verified(id: &str, result: BTreeMap<String, Value>, evidence: Vec<String>) {
    let home = dias_home_dir();
    mutate_store_at(&home, |store| {
        if let Some(c) = store.contracts.iter_mut().find(|c| c.id == id) {
            c.status = ContractStatus::Verified;
            c.result = result;
            c.evidence = evidence;
            c.updated_at = now_epoch();
            (true, ())
        } else {
            (false, ())
        }
    });
}

/// Close a contract as escalated: still open work, honestly
/// labelled, with the reason the owner reads.
pub fn close_escalated(id: &str, note: &str) {
    let home = dias_home_dir();
    let note = note.to_string();
    mutate_store_at(&home, |store| {
        if let Some(c) = store.contracts.iter_mut().find(|c| c.id == id) {
            if c.status == ContractStatus::Open {
                c.status = ContractStatus::Escalated;
                c.closing_note = Some(note.clone());
                c.updated_at = now_epoch();
                (true, ())
            } else {
                (false, ())
            }
        } else {
            (false, ())
        }
    });
}

// ---------------------------------------------------------------------------
// Submission channel (the recipient's side)
// ---------------------------------------------------------------------------

/// What a recipient submits through the `work_submit` tool.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkSubmission {
    /// `done` | `cannot_complete`
    pub status: String,
    /// The result_schema fields, as a JSON object.
    #[serde(default)]
    pub result: BTreeMap<String, Value>,
    /// Evidence pointers per condition (file paths, outputs) —
    /// carried into the final result for the sender and owner;
    /// the gate itself never trusts them, it measures.
    #[serde(default)]
    pub evidence: Vec<String>,
    /// Free note — for `cannot_complete`, the honest reason.
    #[serde(default)]
    pub note: Option<String>,
}

/// The contracted assignment active in this turn, scoped by the DM
/// executor around a contracted recipient turn. The `work_submit`
/// tool writes into the shared slot; the executor reads it when
/// the turn ends. Absent outside contracted turns — the tool then
/// refuses, exactly like `dm_bot` outside a bot turn.
#[derive(Clone)]
pub struct ActiveWork {
    pub contract_id: String,
    pub slot: Arc<Mutex<Option<WorkSubmission>>>,
}

tokio::task_local! {
    pub static ACTIVE_WORK: ActiveWork;
}

// The contract draft a `dm_bot` call carries, scoped by the tool
// around its executor call (the tool is stateless; the executor
// reads the draft at prepare time). Absent on every non-tool DM
// path (handoff relays, tests) — those stay uncontracted.
tokio::task_local! {
    pub static CONTRACT_ARG: ContractDraft;
}

/// The draft scoped for this call, if the sender attached one.
pub fn scoped_contract_arg() -> Option<ContractDraft> {
    CONTRACT_ARG.try_with(|d| d.clone()).ok()
}

// ---------------------------------------------------------------------------
// Procedure frame (identical for every model)
// ---------------------------------------------------------------------------

/// The canonical contract block appended to the recipient's DM
/// prompt: the contract itself, then the FIXED procedure. Same
/// words for every model — the frame is core's, so phrasing
/// variance between models cannot leak in here.
pub fn contract_prompt_block(contract: &WorkContract) -> String {
    let mut checks = String::new();
    for (i, check) in contract.effective_checks().iter().enumerate() {
        checks.push_str(&format!("\n  {}. {}", i + 1, check.label()));
    }
    let inputs = if contract.inputs.is_empty() {
        "(none declared)".to_string()
    } else {
        contract
            .inputs
            .iter()
            .map(|i| format!("\n  - {i}"))
            .collect::<String>()
    };
    format!(
        "---\n\
         WORK CONTRACT {id} — this assignment is verified BY MACHINE before it counts as done.\n\
         Goal: {goal}\n\
         Inputs:{inputs}\n\
         Done when (every one of these is measured by the core, not taken from your word):{checks}\n\
         ---\n\
         FIXED PROCEDURE — follow it exactly:\n\
         1. Read the contract above. The goal and the done-when list ARE the definition of done for this assignment.\n\
         2. Do the work in your own workspace, working to each done-when condition.\n\
         3. SELF-CHECK before submitting: for every done-when condition, verify it yourself (the file exists and is not empty, the command really exits 0, every result field is ready). Fix anything missing BEFORE you submit.\n\
         4. SUBMIT with the `work_submit` tool: status \"done\", the result fields named above, and one evidence pointer per condition. A free-text reply is NOT a submission and will be rejected by the gate.\n\
         5. If the gate rejects your submission you will get the exact gap list back for a repair turn (at most {max_repairs} repair rounds). Fix exactly those gaps and resubmit. After the last round the contract escalates to the owner UNFINISHED — it is never marked done unverified.\n\
         6. If you genuinely cannot complete the work, submit status \"cannot_complete\" with the reason in the note instead of claiming done.",
        id = contract.id,
        goal = contract.goal,
        max_repairs = MAX_REPAIR_ROUNDS,
    )
}

/// The prompt of a repair turn: the same contract frame, plus the
/// exact measured gaps of the failed attempt.
pub fn repair_prompt_block(contract: &WorkContract, attempt: &VerifyAttempt) -> String {
    let mut gaps = String::new();
    for gap in &attempt.gaps {
        gaps.push_str(&format!("\n  - {gap}"));
    }
    format!(
        "Your submission for work contract {id} FAILED machine verification. \
         The work is NOT done. Measured gaps:{gaps}\n\
         Fix exactly these gaps in your workspace, self-check each one, and resubmit with the \
         `work_submit` tool. This is repair round {round} of {max_repairs}.\n\n{block}",
        id = contract.id,
        round = attempt.round + 1,
        max_repairs = MAX_REPAIR_ROUNDS,
        block = contract_prompt_block(contract),
    )
}

// ---------------------------------------------------------------------------
// Deterministic verification
// ---------------------------------------------------------------------------

/// What the verifier needs to attribute its check commands: the
/// recipient bot and its DM session (broker audit rows carry
/// these, exactly like the bot's own tool calls).
pub struct VerifyIdentity {
    pub bot_id: String,
    pub session_id: String,
}

/// Measure every effective check of `contract` against reality:
/// the recipient's workspace on disk, the recorded submission,
/// and — for command checks — a real jailed run through the
/// broker gate. The submission's own claims are never an input
/// to a measurement (evidence pointers are carried, not trusted).
pub async fn verify_attempt(
    contract: &WorkContract,
    submission: Option<&WorkSubmission>,
    round: u8,
    ident: &VerifyIdentity,
) -> VerifyAttempt {
    let workspace = crate::tools::fs::machine_workspace(&contract.to_bot_id);
    let _ = std::fs::create_dir_all(&workspace);
    let mut outcomes = Vec::new();
    let mut gaps = Vec::new();
    // The submission itself is a gated condition: a turn that ends
    // without a work_submit call has not submitted, whatever its
    // free-text reply claims — recorded as a failed outcome so it
    // can never read as a pass.
    if submission.is_none() {
        outcomes.push(CheckOutcome {
            check: "work_submit submission".to_string(),
            kind: "submission".to_string(),
            passed: false,
            detail: "no work_submit submission was recorded — a free-text reply is not a submission".to_string(),
        });
        gaps.push(
            "no work_submit submission was recorded — a free-text reply is not a submission; \
             finish the work and submit with the work_submit tool"
                .to_string(),
        );
    }
    for check in contract.effective_checks() {
        let outcome = match &check {
            DoneCheck::ArtifactExists { path } => check_artifact(&workspace, path),
            DoneCheck::ResultField { field } => check_result_field(submission, field),
            DoneCheck::CommandExitZero { command } => {
                run_check_command(contract, command, &workspace, ident, round).await
            }
        };
        if !outcome.passed {
            gaps.push(format!("{} — {}", outcome.check, outcome.detail));
        }
        outcomes.push(outcome);
    }
    VerifyAttempt {
        round,
        at: now_epoch(),
        submission_status: submission.map(|s| s.status.clone()),
        outcomes,
        gaps,
    }
}

/// Resolve `path` inside `workspace`, refusing anything that
/// escapes it (symlinks included): the canonical target must stay
/// under the canonical workspace root. `None` = missing or
/// escaping — both fail an artifact check, with the distinction
/// kept in the detail string by the caller.
fn resolve_in_workspace(workspace: &Path, path: &str) -> Option<PathBuf> {
    let root = workspace.canonicalize().ok()?;
    let joined = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        root.join(path)
    };
    let canonical = joined.canonicalize().ok()?;
    if canonical.starts_with(&root) {
        Some(canonical)
    } else {
        None
    }
}

fn check_artifact(workspace: &Path, path: &str) -> CheckOutcome {
    let label = DoneCheck::ArtifactExists {
        path: path.to_string(),
    }
    .label();
    let kind = "artifact_exists".to_string();
    // Distinguish escape from absence for an actionable gap: a
    // path that resolves outside the jail is refused outright.
    let raw = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        workspace.join(path)
    };
    if raw.exists() {
        if let Some(resolved) = resolve_in_workspace(workspace, path) {
            return match std::fs::metadata(&resolved) {
                Ok(md) if md.is_file() && md.len() > 0 => CheckOutcome {
                    check: label,
                    kind,
                    passed: true,
                    detail: format!("file exists, {} bytes", md.len()),
                },
                Ok(md) if md.is_file() => CheckOutcome {
                    check: label,
                    kind,
                    passed: false,
                    detail: "file exists but is empty (0 bytes)".to_string(),
                },
                Ok(_) => CheckOutcome {
                    check: label,
                    kind,
                    passed: false,
                    detail: "path exists but is not a file".to_string(),
                },
                Err(e) => CheckOutcome {
                    check: label,
                    kind,
                    passed: false,
                    detail: format!("cannot stat the file: {e}"),
                },
            };
        }
        return CheckOutcome {
            check: label,
            kind,
            passed: false,
            detail: "path resolves outside your workspace — not accepted".to_string(),
        };
    }
    CheckOutcome {
        check: label,
        kind,
        passed: false,
        detail: "file does not exist in your workspace".to_string(),
    }
}

fn check_result_field(submission: Option<&WorkSubmission>, field: &str) -> CheckOutcome {
    let label = DoneCheck::ResultField {
        field: field.to_string(),
    }
    .label();
    let kind = "result_field".to_string();
    let Some(sub) = submission else {
        return CheckOutcome {
            check: label,
            kind,
            passed: false,
            detail: "no submission recorded".to_string(),
        };
    };
    match sub.result.get(field) {
        None => CheckOutcome {
            check: label,
            kind,
            passed: false,
            detail: format!("field \"{field}\" is missing from your work_submit result"),
        },
        Some(Value::String(s)) if s.trim().is_empty() => CheckOutcome {
            check: label,
            kind,
            passed: false,
            detail: format!("field \"{field}\" is present but empty"),
        },
        Some(Value::Null) => CheckOutcome {
            check: label,
            kind,
            passed: false,
            detail: format!("field \"{field}\" is null"),
        },
        Some(_) => CheckOutcome {
            check: label,
            kind,
            passed: true,
            detail: format!("field \"{field}\" present and non-empty"),
        },
    }
}

/// Run one `command_exit_zero` check: the command is classified
/// and audited through the broker exactly like a `shell_run` call
/// by the recipient bot (so a payment-class command parks for the
/// owner's decision and is never run by this path on its own —
/// a park that is denied or times out fails the check with the
/// broker's reason), then executed by the real shell tool inside
/// the recipient's workspace jail. Pass = exit code 0, measured.
async fn run_check_command(
    contract: &WorkContract,
    command: &str,
    workspace: &Path,
    ident: &VerifyIdentity,
    round: u8,
) -> CheckOutcome {
    use crate::tools::Tool as _;
    let label = DoneCheck::CommandExitZero {
        command: command.to_string(),
    }
    .label();
    let kind = "command_exit_zero".to_string();
    let fail = |detail: String| CheckOutcome {
        check: label.clone(),
        kind: kind.clone(),
        passed: false,
        detail,
    };
    let args = serde_json::json!({ "cmd": command });
    let broker = super::approvals::global_broker();
    if let Some(classified) = broker.classify_call("shell_run", &args) {
        let identity = super::approvals::TurnIdentity {
            bot_id: ident.bot_id.clone(),
            session_id: ident.session_id.clone(),
            turn_key: format!("work_contract_{}_{}", contract.id, round),
            autonomous: false,
        };
        if let Err(reason) = broker
            .evaluate(&identity, "shell_run", &args, &classified, None)
            .await
        {
            return fail(format!("check command not run — {reason}"));
        }
    }
    let run = crate::tools::fs::with_fs_jail(workspace.to_path_buf(), async {
        crate::tools::shell::ShellRun.execute(args).await
    })
    .await;
    match run {
        Ok(out) => {
            let code = out.get("exit_code").and_then(Value::as_i64);
            match code {
                Some(0) => CheckOutcome {
                    check: label,
                    kind,
                    passed: true,
                    detail: "exit code 0".to_string(),
                },
                Some(n) => fail(format!("exit code {n}")),
                None => fail("command produced no exit code".to_string()),
            }
        }
        Err(e) => fail(format!("check command failed to run: {e}")),
    }
}

// ---------------------------------------------------------------------------
// Verdict + rendering
// ---------------------------------------------------------------------------

/// The gate's decision after one verification attempt.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Every declared condition measured true.
    Verified,
    /// Failed, with repair rounds left: the gaps go back to the
    /// recipient for a repair turn.
    Repair(Vec<String>),
    /// Failed for good (repair budget spent, or the recipient
    /// declared it cannot complete): escalate to the owner with
    /// the true status — never mark done.
    Escalate(String),
}

/// Decide the fate of one attempt. Pure: the whole repair /
/// escalation policy is testable without a server.
pub fn decide(attempt: &VerifyAttempt, submission: Option<&WorkSubmission>) -> Verdict {
    if let Some(sub) = submission {
        if sub.status == "cannot_complete" {
            let reason = sub
                .note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("no reason given");
            return Verdict::Escalate(format!(
                "the recipient declared it cannot complete this contract: {reason}"
            ));
        }
    }
    if attempt.all_passed() {
        return Verdict::Verified;
    }
    if attempt.round < MAX_REPAIR_ROUNDS {
        return Verdict::Repair(attempt.gaps.clone());
    }
    Verdict::Escalate(format!(
        "verification still failing after {MAX_REPAIR_ROUNDS} repair rounds: {}",
        attempt.gaps.join("; ")
    ))
}

/// The structured result the SENDER receives for a verified
/// contract: per-condition measured status, the accepted result
/// fields, and the evidence pointers. Rendered by core from the
/// record — the same shape whoever the recipient's model was.
pub fn render_verified_result(contract: &WorkContract, attempt: &VerifyAttempt) -> String {
    let mut lines = vec![format!(
        "WORK CONTRACT {} — VERIFIED by machine check ({} repair round(s) used).",
        contract.id, contract.repair_rounds_used
    )];
    lines.push(format!("Goal: {}", contract.goal));
    lines.push("Conditions:".to_string());
    for outcome in &attempt.outcomes {
        lines.push(format!(
            "  - [{}] {} — {}",
            if outcome.passed { "PASS" } else { "FAIL" },
            outcome.check,
            outcome.detail
        ));
    }
    if !contract.result.is_empty() {
        lines.push("Result:".to_string());
        for (field, value) in &contract.result {
            let rendered = match value {
                Value::String(s) => {
                    let capped: String = s.chars().take(500).collect();
                    capped
                }
                other => other.to_string(),
            };
            lines.push(format!("  - {field}: {rendered}"));
        }
    }
    if !contract.evidence.is_empty() {
        lines.push(format!("Evidence: {}", contract.evidence.join("; ")));
    }
    lines.join("\n")
}

/// The escalation text recorded on the DM (owner-visible in the
/// DM inbox) and returned to the sender: true status, every gap,
/// no softening.
pub fn render_escalation(contract: &WorkContract, attempt: &VerifyAttempt, reason: &str) -> String {
    let mut lines = vec![format!(
        "WORK CONTRACT {} — NOT COMPLETED (escalated to the owner). The work does NOT count as done.",
        contract.id
    )];
    lines.push(format!("Goal: {}", contract.goal));
    lines.push(format!("Reason: {reason}"));
    if !attempt.outcomes.is_empty() {
        lines.push("Final measured conditions:".to_string());
        for outcome in &attempt.outcomes {
            lines.push(format!(
                "  - [{}] {} — {}",
                if outcome.passed { "PASS" } else { "FAIL" },
                outcome.check,
                outcome.detail
            ));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
#[path = "work_contract_tests.rs"]
mod tests;
