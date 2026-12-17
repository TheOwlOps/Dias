//! P3 — the opt-in plan-approval gate.
//!
//! OFF by default, per bot. When a bot's owner turns it ON, a
//! turn of that bot that publishes a multi-step plan (via
//! `update_plan`) parks AFTER publishing — the plan is saved and
//! streamed to the PlanCard as usual — and waits for the owner's
//! Approve / Edit / Decline before any further step executes.
//! When OFF, nothing in this module is consulted on the turn path
//! and behavior is byte-for-byte today's.
//!
//! This is NOT a broker class and does not touch the payments-only
//! approval policy: payment approvals park in the broker exactly
//! as before, independently. The plan gate borrows only the
//! broker's MECHANICS — a pending with an owner-decision channel,
//! a 900s timeout that resolves to the safe side (Decline), and a
//! merge into the approvals snapshot so the pending shows on the
//! surfaces the owner already watches (chat approval cards, the
//! bot Activity panel). The park also raises a durable record in
//! the shared park registry (`park_questions`, kind `plan`),
//! cleared on every resolution path, so the registry answers
//! "what is this bot waiting on?" for this park too.
//!
//! Decisions:
//! - Approve — the turn proceeds with the published plan.
//! - Edit — the owner rewrote the step list; the saved plan is
//!   replaced with the edited steps and the turn proceeds with
//!   those.
//! - Decline (or timeout, or the owner's Stop) — the turn ends
//!   without executing the plan: the model gets one tool-less
//!   call to confirm in character that nothing ran.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::oneshot;

use super::state::{dias_home_dir, now_epoch};

/// How long a plan may wait for the owner before the gate
/// resolves it as declined — the broker's park timeout, mirrored.
pub const PLAN_GATE_TIMEOUT_SECS: i64 = 900;

/// The owner's verdict on a published plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanDecision {
    Approve,
    /// Execute with this replacement step list.
    Edit(Vec<String>),
    Decline,
    /// Nobody decided within the timeout — the safe side.
    Expired,
    /// The owner pressed Stop while the turn was parked.
    Cancelled,
}

// ---------------------------------------------------------------------------
// Per-bot toggle (its own tiny store — the runner's budgets live
// in goal_runner.json; this switch is a different concern)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PlanGateFile {
    #[serde(default)]
    bots: HashMap<String, bool>,
}

fn gate_path_at(home: &Path) -> PathBuf {
    home.join("plan_gate.json")
}

fn load_file_at(home: &Path) -> PlanGateFile {
    std::fs::read_to_string(gate_path_at(home))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Serializes toggle reads/writes inside the one server process:
/// without it, two concurrent `set_enabled` calls can lose each
/// other's update in the load-modify-save window (and a read can
/// catch a half-written file and report OFF).
fn toggle_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

/// Whether the plan-approval gate is ON for this bot. Default
/// OFF — an absent file, an absent bot, or an unreadable store
/// all mean off.
pub fn enabled_for_at(home: &Path, bot_id: &str) -> bool {
    let _guard = toggle_lock().lock().unwrap_or_else(|p| p.into_inner());
    load_file_at(home).bots.get(bot_id).copied().unwrap_or(false)
}

pub fn enabled_for(bot_id: &str) -> bool {
    enabled_for_at(&dias_home_dir(), bot_id)
}

pub fn set_enabled_at(home: &Path, bot_id: &str, on: bool) -> Result<(), String> {
    let _guard = toggle_lock().lock().unwrap_or_else(|p| p.into_inner());
    let mut file = load_file_at(home);
    file.bots.insert(bot_id.to_string(), on);
    let body = serde_json::to_string_pretty(&file)
        .map_err(|e| format!("plan gate store encode: {e}"))?;
    std::fs::write(gate_path_at(home), body)
        .map_err(|e| format!("plan gate store write: {e}"))
}

pub fn set_enabled(bot_id: &str, on: bool) -> Result<(), String> {
    set_enabled_at(&dias_home_dir(), bot_id, on)
}

// ---------------------------------------------------------------------------
// Pendings (in-memory park, mirroring the broker's)
// ---------------------------------------------------------------------------

/// One parked plan, in the shape observers (the approvals
/// snapshot, the desktop cards) render.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlanPendingView {
    pub id: String,
    pub bot_id: String,
    pub session_id: String,
    pub steps: Vec<String>,
    pub created_at: i64,
    pub expires_at: i64,
}

struct PlanPending {
    view: PlanPendingView,
    tx: Option<oneshot::Sender<PlanDecision>>,
}

fn pendings() -> &'static Mutex<HashMap<String, PlanPending>> {
    static PENDINGS: OnceLock<Mutex<HashMap<String, PlanPending>>> = OnceLock::new();
    PENDINGS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock() -> std::sync::MutexGuard<'static, HashMap<String, PlanPending>> {
    pendings().lock().unwrap_or_else(|p| p.into_inner())
}

static PENDING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Park a published plan and return its id + decision receiver.
/// Called by the ReAct loop at the moment of the park; the caller
/// then awaits [`wait_decision`].
pub fn create_pending(
    bot_id: &str,
    session_id: &str,
    steps: Vec<String>,
) -> (String, oneshot::Receiver<PlanDecision>) {
    let now = now_epoch();
    let n = PENDING_COUNTER.fetch_add(1, Ordering::Relaxed);
    let id = format!("plan_{now}_{}_{n}", std::process::id());
    let (tx, rx) = oneshot::channel();
    // The durable owner-question record's text: the same summary
    // the approvals snapshot renders for this park.
    let text = match steps.first() {
        Some(first) => format!(
            "Plan approval — {} steps. First: {}",
            steps.len(),
            first.chars().take(120).collect::<String>()
        ),
        None => format!("Plan approval — {} steps.", steps.len()),
    };
    let view = PlanPendingView {
        id: id.clone(),
        bot_id: bot_id.to_string(),
        session_id: session_id.to_string(),
        steps,
        created_at: now,
        expires_at: now + PLAN_GATE_TIMEOUT_SECS,
    };
    lock().insert(
        id.clone(),
        PlanPending {
            view,
            tx: Some(tx),
        },
    );
    // Join the durable park registry (park_questions), like the
    // payment / challenge / question parks: "what is this bot
    // waiting on?" keeps one durable answer across restarts. The
    // waiter itself stays in-memory exactly as before — only the
    // question record is durable.
    super::park_questions::raise(
        super::park_questions::KIND_PLAN,
        bot_id,
        session_id,
        "update_plan",
        &text,
        PLAN_GATE_TIMEOUT_SECS,
    );
    (id, rx)
}

/// Clear the durable park-registry record for one removed
/// pending (its slot is the pending's own bot / session).
fn clear_park_record(view: &PlanPendingView) {
    super::park_questions::clear(
        super::park_questions::KIND_PLAN,
        &view.bot_id,
        &view.session_id,
        "update_plan",
    );
}

/// Live pendings (an expired-but-unswept one is not live — same
/// liveness rule as the broker's snapshot).
pub fn pending_views() -> Vec<PlanPendingView> {
    let now = now_epoch();
    lock()
        .values()
        .filter(|p| p.view.expires_at > now)
        .map(|p| p.view.clone())
        .collect()
}

/// Whether a live plan pending exists for this session — the
/// wiring layer's park oracle extension (the watchdog freezes
/// while a plan waits, exactly like a broker park).
pub fn has_pending_for_session(session_id: &str) -> bool {
    let now = now_epoch();
    lock()
        .values()
        .any(|p| p.view.expires_at > now && p.view.session_id == session_id)
}

/// Resolve a pending with the owner's decision. Returns false
/// when the id is unknown or already resolved/expired.
pub fn decide(id: &str, decision: PlanDecision) -> bool {
    let pending = lock().remove(id);
    match pending {
        Some(mut pending) => {
            clear_park_record(&pending.view);
            if pending.view.expires_at <= now_epoch() {
                return false;
            }
            if let Some(tx) = pending.tx.take() {
                let _ = tx.send(decision);
            }
            true
        }
        None => false,
    }
}

/// The approvals-route adapter: map the decide vocabulary onto
/// plan decisions. `allow_once`/`approve` → Approve, `deny`/
/// `decline` → Decline, `edit` (with a step list) → Edit.
/// `allow_remember` is meaningless for a plan and is refused.
pub fn decide_from_route(id: &str, decision: &str, edited_steps: Option<Vec<String>>) -> bool {
    let decision = match decision {
        "allow_once" | "always" | "approve" => PlanDecision::Approve,
        "deny" | "decline" => PlanDecision::Decline,
        "edit" => match edited_steps {
            Some(steps) if !steps.is_empty() => PlanDecision::Edit(steps),
            _ => return false,
        },
        _ => return false,
    };
    decide(id, decision)
}

/// Resolve every live pending of one (bot, session) turn to
/// Decline — the turn-teardown sweep, mirroring the broker's
/// `deny_turn_pendings`: a parked plan never outlives its turn.
pub fn expire_turn_pendings(bot_id: &str, session_id: &str) -> usize {
    let ids: Vec<String> = lock()
        .values()
        .filter(|p| p.view.bot_id == bot_id && p.view.session_id == session_id)
        .map(|p| p.view.id.clone())
        .collect();
    let mut resolved = 0;
    for id in ids {
        if decide(&id, PlanDecision::Decline) {
            resolved += 1;
        }
    }
    resolved
}

/// Await the owner's decision for one parked plan. The wait ends
/// on: a decision (returns it), the park timeout (Expired — the
/// safe side), or the turn's cancellation signal firing
/// (Cancelled). The pending is removed in every outcome, so the
/// snapshot never shows a plan nobody is waiting on.
/// [`wait_decision`] with an owned id, for callers that hand the
/// wait to a supervised future.
pub async fn wait_decision_owned(id: String, rx: oneshot::Receiver<PlanDecision>) -> PlanDecision {
    wait_decision(&id, rx).await
}

pub async fn wait_decision(id: &str, rx: oneshot::Receiver<PlanDecision>) -> PlanDecision {
    let deadline = tokio::time::Instant::now()
        + std::time::Duration::from_secs(PLAN_GATE_TIMEOUT_SECS as u64);
    tokio::pin!(rx);
    loop {
        tokio::select! {
            res = &mut rx => {
                return match res {
                    Ok(decision) => decision,
                    // Sender dropped without a decision (the
                    // pending was swept) — the safe side.
                    Err(_) => PlanDecision::Decline,
                };
            }
            _ = tokio::time::sleep_until(deadline) => {
                if let Some(pending) = lock().remove(id) {
                    clear_park_record(&pending.view);
                }
                return PlanDecision::Expired;
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(500)) => {
                if crate::harness::cancel::is_cancelled() {
                    if let Some(pending) = lock().remove(id) {
                        clear_park_record(&pending.view);
                    }
                    return PlanDecision::Cancelled;
                }
            }
        }
    }
}

/// The snapshot entry for one plan pending, in the broker
/// pending's field shape (plus the additive `plan_steps` the
/// desktop's plan card editor needs). Merged into
/// `GET /api/approvals` by `server::approvals::snapshot`.
pub fn snapshot_entry(view: &PlanPendingView) -> Value {
    let summary = match view.steps.first() {
        Some(first) => format!(
            "Plan approval — {} steps. First: {}",
            view.steps.len(),
            first.chars().take(120).collect::<String>()
        ),
        None => format!("Plan approval — {} steps.", view.steps.len()),
    };
    json!({
        "id": view.id,
        "tool": "update_plan",
        "created_at": view.created_at,
        "expires_at": view.expires_at,
        "bot_id": view.bot_id,
        "session_id": view.session_id,
        "class": "plan_gate",
        "kind": "broker",
        "summary": summary,
        "payment": Value::Null,
        "review": Value::Null,
        "plan_steps": view.steps,
    })
}

/// All live plan pendings as snapshot entries.
pub fn snapshot_entries() -> Vec<Value> {
    pending_views().iter().map(snapshot_entry).collect()
}

#[cfg(test)]
#[path = "plan_gate_tests.rs"]
mod tests;
