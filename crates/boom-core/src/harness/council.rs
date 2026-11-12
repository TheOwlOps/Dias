//! Council: a Lead decomposes a hard goal into a small DAG of tasks,
//! worker subagents execute them in parallel, and every result comes
//! back as a structured packet on a persistent board — never as raw
//! transcripts. Design: `analysis/boom/council-design.md`.
//!
//! Division of labour, by design:
//! - the **Lead** (the model calling `run_council`) decomposes the
//!   goal, writes checkable acceptance criteria per task, and
//!   synthesizes the final answer from the council report;
//! - this **engine** (plain code, no LLM) schedules the DAG, runs the
//!   mechanical gates (report contract present, declared artifacts on
//!   disk), tracks the budget, and persists the board;
//! - **workers** are ordinary isolated subagent turns
//!   ([`super::subagent`]) that see only their brief plus the packets
//!   of the tasks they depend on.
//!
//! Costs are priced at **standard list prices** (official published
//! prices, post-promo — never cheap/claim/reseller rates) from
//! `$BOOM_HOME/standard-pricing.json`, seeded from [`SEED_PRICES`].
//! The OpenRouter cache in `server::usage` is only a fallback, and a
//! model with no known price yields `cost_usd: null` — never a guess.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::subagent::SubTurnOutcome;
use crate::tools::{Tool, ToolError};

pub const TOOL_NAME: &str = "run_council";

/// Hard cap on tasks per council run (design §8 of the pentest-style
/// review: councils multiply cost, so the DAG stays small and legible).
pub const MAX_COUNCIL_TASKS: usize = 8;
/// Default per-run budget cap in USD when the Lead does not set one.
pub const DEFAULT_BUDGET_USD: f64 = 20.0;
/// Council gate: below BOTH thresholds a council is refused (a single
/// agent is cheaper) unless the Lead passes `force: true`.
pub const GATE_MIN_TASKS: usize = 3;
pub const GATE_MIN_EST_USD: f64 = 2.0;
/// Planning constants for the pre-run estimate ONLY (never used for
/// accounting — real spend comes from turn outcomes). A worker turn
/// may iterate up to the subagent turn cap, so the estimate assumes a
/// substantial context; a reviewer reads one packet, so it is smaller.
const EST_WORKER_INPUT_TOKENS: u64 = 40_000;
const EST_WORKER_OUTPUT_TOKENS: u64 = 6_000;
const EST_REVIEW_INPUT_TOKENS: u64 = 8_000;
const EST_REVIEW_OUTPUT_TOKENS: u64 = 1_000;
/// Per-dependency cap on how much of an upstream packet is copied
/// into a downstream worker's context.
const UPSTREAM_PACKET_CAP_CHARS: usize = 1_500;

// ---------------------------------------------------------------------------
// Standard list pricing
// ---------------------------------------------------------------------------

/// Date the seed table below was checked against official pricing
/// pages (see the design doc §3.1 for sources). Post-promo prices are
/// used wherever a promo has a public deadline.
pub const STANDARD_PRICING_AS_OF: &str = "2026-10-23";

/// Seed standard list prices: normalized model id → (input, output)
/// USD per 1M tokens. Materialized to `$BOOM_HOME/standard-pricing.json`
/// on first use so the user can inspect and update it; the file wins
/// over this seed when present.
pub const SEED_PRICES: &[(&str, f64, f64)] = &[
    // OpenAI
    ("gpt-6-astra", 10.0, 50.0),
    ("gpt-6.1-sol", 2.0, 10.0),
    ("gpt-6-luna", 0.10, 0.50),
    ("gpt-5.6-sol", 5.0, 30.0), // post-promo (promo ends 2026-11-21)
    ("gpt-5.6-terra", 2.0, 12.0),
    ("gpt-5.6-luna", 0.20, 1.20),
    ("gpt-5", 1.25, 10.0),
    ("gpt-5-mini", 0.25, 2.0),
    ("gpt-5-nano", 0.05, 0.40),
    // Anthropic
    ("fable-5.1", 10.0, 50.0),
    ("opus-5.5", 4.0, 20.0),
    ("sonnet-5.5", 2.0, 10.0),
    ("haiku-5.5", 0.10, 0.50),
    // Google
    ("gemini-4-argon", 4.0, 20.0), // post-promo (intro ends 2026-11-30)
    ("gemini-3.1-pro", 2.0, 12.0),
    ("gemini-3.8-flash", 1.50, 7.50), // price from 2027-01-01
    // xAI
    ("grok-4.7", 2.0, 6.0),
    ("grok-4.20", 1.25, 2.50),
    ("grok-4.3", 1.25, 2.50),
];

/// Normalize a provider model id for price lookup: lowercase, drop any
/// `provider/` prefix, trim whitespace.
pub fn normalize_model_id(raw: &str) -> String {
    let lower = raw.trim().to_lowercase();
    match lower.rsplit_once('/') {
        Some((_, tail)) if !tail.is_empty() => tail.to_string(),
        _ => lower,
    }
}

/// Look a normalized model id up in a price table. Exact match first;
/// otherwise the longest table key contained in the id wins (so
/// `claude-sonnet-5.5` finds `sonnet-5.5`, and `gpt-5-mini` never
/// falls through to `gpt-5` because its own exact entry exists).
pub fn table_price_for(table: &[(&str, f64, f64)], model_norm: &str) -> Option<(f64, f64)> {
    for (key, input, output) in table {
        if *key == model_norm {
            return Some((*input, *output));
        }
    }
    let mut best: Option<(&str, f64, f64)> = None;
    for (key, input, output) in table {
        if model_norm.contains(key) {
            let replace = match best {
                None => true,
                Some((best_key, _, _)) => key.len() > best_key.len(),
            };
            if replace {
                best = Some((key, *input, *output));
            }
        }
    }
    best.map(|(_, input, output)| (input, output))
}

fn standard_pricing_path() -> PathBuf {
    crate::server::state::boom_home_dir().join("standard-pricing.json")
}

/// The active standard price table: the user's
/// `$BOOM_HOME/standard-pricing.json` when present and parseable,
/// otherwise the built-in seed. Returned as owned rows so callers can
/// hold it across awaits.
pub fn load_standard_table() -> Vec<(String, f64, f64)> {
    if let Ok(text) = std::fs::read_to_string(standard_pricing_path()) {
        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
            if let Some(prices) = parsed.get("prices").and_then(Value::as_object) {
                let rows: Vec<(String, f64, f64)> = prices
                    .iter()
                    .filter_map(|(id, pair)| {
                        let pair = pair.as_array()?;
                        let input = pair.first()?.as_f64()?;
                        let output = pair.get(1)?.as_f64()?;
                        Some((id.clone(), input, output))
                    })
                    .collect();
                if !rows.is_empty() {
                    return rows;
                }
            }
        }
    }
    SEED_PRICES
        .iter()
        .map(|(id, input, output)| (id.to_string(), *input, *output))
        .collect()
}

/// Materialize the seed table to `$BOOM_HOME/standard-pricing.json`
/// when the file does not exist yet, so the prices in force are
/// visible and editable. Best-effort: a failed write only means the
/// in-memory seed is used.
pub fn ensure_standard_pricing_file() {
    let path = standard_pricing_path();
    if path.exists() {
        return;
    }
    let prices: serde_json::Map<String, Value> = SEED_PRICES
        .iter()
        .map(|(id, input, output)| (id.to_string(), json!([input, output])))
        .collect();
    let doc = json!({
        "as_of": STANDARD_PRICING_AS_OF,
        "source": "official list prices, post-promo (see analysis/boom/council-design.md §3.1)",
        "unit": "USD per 1M tokens [input, output]",
        "prices": prices,
    });
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, format!("{}\n", serde_json::to_string_pretty(&doc).unwrap_or_default()));
}

/// Resolve the price for the model a council will run on: standard
/// list table first, the OpenRouter cache second (a fallback, flagged
/// in the source string), unknown → `None`. Returns
/// `(input_usd_per_1m, output_usd_per_1m, source)`.
pub async fn price_for_model(model_raw: &str) -> Option<(f64, f64, String)> {
    let norm = normalize_model_id(model_raw);
    let table = load_standard_table();
    let borrowed: Vec<(&str, f64, f64)> = table
        .iter()
        .map(|(id, input, output)| (id.as_str(), *input, *output))
        .collect();
    if let Some((input, output)) = table_price_for(&borrowed, &norm) {
        return Some((
            input,
            output,
            format!("standard-list {STANDARD_PRICING_AS_OF}"),
        ));
    }
    if let Some((input, output)) = crate::server::usage::price_for(model_raw).await {
        return Some((input, output, "openrouter-cache (fallback)".to_string()));
    }
    None
}

/// USD cost of one turn at a resolved price.
pub fn turn_cost(input_tokens: u64, output_tokens: u64, price: (f64, f64)) -> f64 {
    (input_tokens as f64 * price.0 + output_tokens as f64 * price.1) / 1_000_000.0
}

// ---------------------------------------------------------------------------
// Plan: tasks as the Lead declares them
// ---------------------------------------------------------------------------

/// One task in the council DAG, as declared by the Lead.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CouncilTaskInput {
    pub id: String,
    pub title: String,
    pub brief: String,
    /// Checkable "done" criteria — REQUIRED, they anchor every layer
    /// of verification (mechanical gate, peer review, Lead sign-off).
    pub acceptance: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Files the task is expected to produce; the mechanical gate
    /// checks they exist on disk when the worker reports.
    #[serde(default)]
    pub artifacts: Vec<String>,
    /// Whether a peer reviewer checks this task (default true).
    #[serde(default = "default_true")]
    pub review: bool,
    /// Group mode only: the NAME of the group member bot that must
    /// execute this task (a real bot turn via DM, with that bot's own
    /// provider/model/memory). Either every task names a bot (group
    /// council) or none does (subagent council).
    #[serde(default)]
    pub bot: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Parse the `tasks` argument of a `run_council` call. Errors are
/// written for the Lead model to read and fix, so they name the exact
/// field and task.
pub fn parse_tasks(args: &Value) -> Result<Vec<CouncilTaskInput>, String> {
    let raw = args
        .get("tasks")
        .and_then(Value::as_array)
        .ok_or("run_council requires a 'tasks' array (2–8 tasks).")?;
    let mut tasks = Vec::with_capacity(raw.len());
    for (idx, item) in raw.iter().enumerate() {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("tasks[{idx}] is missing a non-empty 'id'."))?;
        let brief = item
            .get("brief")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("task '{id}' is missing a non-empty 'brief'."))?;
        let title = item
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_string();
        let acceptance = string_list(item.get("acceptance"));
        if acceptance.is_empty() {
            return Err(format!(
                "task '{id}' has no 'acceptance' criteria — every council task needs at least one checkable done-criterion."
            ));
        }
        tasks.push(CouncilTaskInput {
            id: id.to_string(),
            title,
            brief: brief.to_string(),
            acceptance,
            depends_on: string_list(item.get("depends_on")),
            artifacts: string_list(item.get("artifacts")),
            review: item
                .get("review")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            bot: item
                .get("bot")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        });
    }
    Ok(tasks)
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Validate a parsed plan BEFORE any token is spent: 2..=8 tasks,
/// unique ids, dependencies exist and are acyclic.
pub fn validate_plan(tasks: &[CouncilTaskInput]) -> Result<(), String> {
    if tasks.len() < 2 {
        return Err(
            "a council needs at least 2 tasks — for a single task, just do it yourself or use spawn_subagent."
                .to_string(),
        );
    }
    if tasks.len() > MAX_COUNCIL_TASKS {
        return Err(format!(
            "a council run is capped at {MAX_COUNCIL_TASKS} tasks (got {}) — split the goal into phases instead.",
            tasks.len()
        ));
    }
    let mut by_id: HashMap<&str, &CouncilTaskInput> = HashMap::new();
    for task in tasks {
        if by_id.insert(task.id.as_str(), task).is_some() {
            return Err(format!("duplicate task id '{}'.", task.id));
        }
    }
    for task in tasks {
        for dep in &task.depends_on {
            if !by_id.contains_key(dep.as_str()) {
                return Err(format!(
                    "task '{}' depends on unknown task '{dep}'.",
                    task.id
                ));
            }
            if dep == &task.id {
                return Err(format!("task '{}' depends on itself.", task.id));
            }
        }
    }
    // Kahn's algorithm: anything left over is part of a cycle.
    let mut indegree: HashMap<&str, usize> = tasks.iter().map(|t| (t.id.as_str(), 0)).collect();
    for task in tasks {
        for _ in &task.depends_on {
            *indegree.entry(task.id.as_str()).or_default() += 1;
        }
    }
    let mut queue: Vec<&str> = indegree
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(id, _)| *id)
        .collect();
    let mut ordered = 0usize;
    while let Some(id) = queue.pop() {
        ordered += 1;
        for task in tasks {
            if task.depends_on.iter().any(|d| d == id) {
                let entry = indegree.get_mut(task.id.as_str()).expect("task known");
                *entry -= 1;
                if *entry == 0 {
                    queue.push(task.id.as_str());
                }
            }
        }
    }
    if ordered != tasks.len() {
        return Err("the task graph has a dependency cycle — councils run DAGs only.".to_string());
    }
    Ok(())
}

/// Rough pre-run cost estimate in USD from the planning constants
/// (workers + one reviewer per reviewed task). Used ONLY by the
/// council gate and the pre-run note — accounting uses real usage.
pub fn estimate_cost_usd(tasks: &[CouncilTaskInput], price: (f64, f64)) -> f64 {
    let mut total = 0.0;
    for task in tasks {
        total += turn_cost(EST_WORKER_INPUT_TOKENS, EST_WORKER_OUTPUT_TOKENS, price);
        if task.review {
            total += turn_cost(EST_REVIEW_INPUT_TOKENS, EST_REVIEW_OUTPUT_TOKENS, price);
        }
    }
    total
}

/// The council gate (design §3.2): a council must clear a minimum
/// size — at least [`GATE_MIN_TASKS`] tasks or an estimated
/// [`GATE_MIN_EST_USD`] spend — unless the Lead explicitly forces it.
/// With no known price the estimate is `None` and only the task-count
/// leg can open the gate.
pub fn gate_check(tasks: &[CouncilTaskInput], est_usd: Option<f64>, force: bool) -> Result<(), String> {
    if force {
        return Ok(());
    }
    if tasks.len() >= GATE_MIN_TASKS {
        return Ok(());
    }
    if let Some(est) = est_usd {
        if est >= GATE_MIN_EST_USD {
            return Ok(());
        }
    }
    Err(format!(
        "council refused: {} task(s) and an estimated spend under ${GATE_MIN_EST_USD:.2} — a council multiplies cost, so small work goes to a single agent (do it yourself or use spawn_subagent). If this work is small but genuinely needs independent cross-checking, call run_council again with \"force\": true.",
        tasks.len()
    ))
}

// ---------------------------------------------------------------------------
// Board: the shared, persistent state of one council run
// ---------------------------------------------------------------------------

pub const ROW_PENDING: &str = "pending";
pub const ROW_RUNNING: &str = "running";
pub const ROW_COMPLETED: &str = "completed";
pub const ROW_PARTIAL: &str = "partial";
pub const ROW_ATTESTED: &str = "attested";
pub const ROW_DISPUTED: &str = "disputed";
pub const ROW_FAILED: &str = "failed";
pub const ROW_SKIPPED_BUDGET: &str = "skipped_budget";
pub const ROW_SKIPPED_UPSTREAM: &str = "skipped_upstream";

/// A row status downstream tasks may build on. `attested` (peer
/// review passed) is the strongest; `completed`/`partial` mean the
/// worker's contract passed the mechanical gate (review either off
/// or, for `partial`, carrying declared errors the Lead must see).
fn status_is_accepted(status: &str) -> bool {
    matches!(status, ROW_COMPLETED | ROW_PARTIAL | ROW_ATTESTED)
}

/// A row status that will never produce a usable packet.
fn status_is_terminal_bad(status: &str) -> bool {
    matches!(status, ROW_FAILED | ROW_SKIPPED_BUDGET | ROW_SKIPPED_UPSTREAM)
}

fn status_is_terminal(status: &str) -> bool {
    status_is_accepted(status) || status_is_terminal_bad(status) || status == ROW_DISPUTED
}

/// The peer-review record attached to a packet (design §6).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ReviewRecord {
    /// `pass` | `fail` | `unavailable`
    pub verdict: String,
    /// Specific problems the reviewer cited (empty on pass).
    pub issues: Vec<String>,
    /// Who reviewed: the assignee bot's name in group mode; `None`
    /// in subagent mode (the reviewer there is an anonymous fresh
    /// subagent turn, not a distinct identity).
    #[serde(default)]
    pub reviewer: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: Option<f64>,
}

/// What a worker delivered, after the mechanical gate: the parsed
/// closing-report contract, artifact existence results, and the
/// turn's real usage priced at the run's resolved price.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TaskPacket {
    /// `completed` | `partial` | `failed` (post-gate).
    pub status: String,
    pub summary: String,
    pub evidence: Vec<Value>,
    pub errors: Vec<String>,
    pub artifacts_ok: bool,
    pub missing_artifacts: Vec<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: Option<f64>,
    pub review: Option<ReviewRecord>,
}

/// One board row: the declared task plus its live state.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CouncilRow {
    pub task: CouncilTaskInput,
    pub status: String,
    /// Worker turns run for this task (initial + mechanical retry +
    /// post-review revision).
    pub attempts: u32,
    /// Reviewer turns run for this task (cap 2: initial review + one
    /// re-review after a revision).
    #[serde(default)]
    pub review_rounds: u32,
    /// Worker re-runs caused by a failed review (cap 1).
    #[serde(default)]
    pub revisions: u32,
    pub packet: Option<TaskPacket>,
}

/// The council board, persisted at `$BOOM_HOME/council/<run_id>.json`
/// after every state change (atomic tmp + rename, like the JobStore),
/// so a crashed run leaves an honest, inspectable trail.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CouncilBoard {
    pub run_id: String,
    pub session_id: String,
    pub goal: String,
    pub model: Option<String>,
    pub price_source: Option<String>,
    pub budget_usd: f64,
    /// `None` while the run's model has no known price — the budget
    /// then cannot be enforced in USD and the report says so plainly.
    pub spent_usd: Option<f64>,
    pub budget_warned: bool,
    /// `running` | `completed` | `interrupted`
    pub status: String,
    pub notes: Vec<String>,
    pub rows: Vec<CouncilRow>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetState {
    Ok,
    /// Spend crossed 80% of the cap.
    Warned,
    /// Spend reached the cap: no new turns may be spawned.
    Exhausted,
    /// No price known: spend cannot be measured in USD.
    Unknown,
}

impl CouncilBoard {
    pub fn new(
        run_id: String,
        session_id: String,
        goal: String,
        tasks: Vec<CouncilTaskInput>,
        budget_usd: f64,
        model: Option<String>,
        price_source: Option<String>,
    ) -> Self {
        let now = now_secs();
        let spent_usd = if price_source.is_some() { Some(0.0) } else { None };
        Self {
            run_id,
            session_id,
            goal,
            model,
            price_source,
            budget_usd,
            spent_usd,
            budget_warned: false,
            status: "running".to_string(),
            notes: Vec::new(),
            rows: tasks
                .into_iter()
                .map(|task| CouncilRow {
                    task,
                    status: ROW_PENDING.to_string(),
                    attempts: 0,
                    review_rounds: 0,
                    revisions: 0,
                    packet: None,
                })
                .collect(),
            created_at: now,
            updated_at: now,
        }
    }

    pub fn row(&self, id: &str) -> Option<&CouncilRow> {
        self.rows.iter().find(|r| r.task.id == id)
    }

    pub fn row_mut(&mut self, id: &str) -> Option<&mut CouncilRow> {
        self.rows.iter_mut().find(|r| r.task.id == id)
    }

    /// Pending tasks whose dependencies are all accepted — safe to
    /// spawn now, in declaration order.
    pub fn ready_ids(&self) -> Vec<String> {
        self.rows
            .iter()
            .filter(|row| row.status == ROW_PENDING)
            .filter(|row| {
                row.task.depends_on.iter().all(|dep| {
                    self.row(dep)
                        .map(|r| status_is_accepted(&r.status))
                        .unwrap_or(false)
                })
            })
            .map(|row| row.task.id.clone())
            .collect()
    }

    /// Pending tasks that can never run because a dependency ended
    /// badly (or disputed) and every dependency is terminal.
    pub fn blocked_ids(&self) -> Vec<String> {
        self.rows
            .iter()
            .filter(|row| row.status == ROW_PENDING)
            .filter(|row| {
                let mut any_bad = false;
                let mut all_terminal = true;
                for dep in &row.task.depends_on {
                    match self.row(dep) {
                        Some(r) if status_is_terminal_bad(&r.status) || r.status == ROW_DISPUTED => {
                            any_bad = true;
                        }
                        Some(r) if status_is_terminal(&r.status) => {}
                        _ => all_terminal = false,
                    }
                }
                any_bad && all_terminal
            })
            .map(|row| row.task.id.clone())
            .collect()
    }

    pub fn add_spend(&mut self, cost_usd: Option<f64>) {
        if let (Some(total), Some(cost)) = (self.spent_usd.as_mut(), cost_usd) {
            *total += cost;
        }
    }

    pub fn budget_state(&self) -> BudgetState {
        match self.spent_usd {
            None => BudgetState::Unknown,
            Some(spent) if spent >= self.budget_usd => BudgetState::Exhausted,
            Some(spent) if spent >= self.budget_usd * 0.8 => BudgetState::Warned,
            Some(_) => BudgetState::Ok,
        }
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&council_dir())
    }

    pub fn save_to(&self, dir: &std::path::Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("council board dir: {e}"))?;
        let path = dir.join(format!("{}.json", self.run_id));
        let tmp = dir.join(format!(".{}.tmp", self.run_id));
        let body = serde_json::to_string_pretty(self).map_err(|e| format!("board encode: {e}"))?;
        std::fs::write(&tmp, body).map_err(|e| format!("board write: {e}"))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("board rename: {e}"))?;
        Ok(())
    }

    pub fn load_from(dir: &std::path::Path, run_id: &str) -> Option<CouncilBoard> {
        let text = std::fs::read_to_string(dir.join(format!("{run_id}.json"))).ok()?;
        serde_json::from_str(&text).ok()
    }
}

pub fn council_dir() -> PathBuf {
    crate::server::state::boom_home_dir().join("council")
}

pub fn new_run_id() -> String {
    let uuid = uuid::Uuid::new_v4().simple().to_string();
    format!("council_{}", &uuid[..8])
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Packets: worker outcomes through the mechanical gate
// ---------------------------------------------------------------------------

/// Build a task packet from a worker's turn outcome (design §4–§5):
/// parse the closing-report contract, then apply the mechanical
/// gates — a report the harness knows failed cannot stand, an
/// unstructured reply is not a council deliverable, and a task that
/// claims completion while a declared artifact is missing on disk
/// is downgraded to `failed` with the reason in its errors.
pub fn packet_from_outcome(
    task: &CouncilTaskInput,
    outcome: &SubTurnOutcome,
    price: Option<(f64, f64)>,
) -> TaskPacket {
    let report: Value = serde_json::from_str(&outcome.report_json).unwrap_or_else(|_| json!({}));
    let raw_status = report
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("unstructured")
        .to_string();
    let summary = report
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let evidence = report
        .get("evidence")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut errors: Vec<String> = report
        .get("errors")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let mut status = match raw_status.as_str() {
        "completed" => ROW_COMPLETED.to_string(),
        "partial" => ROW_PARTIAL.to_string(),
        _ => ROW_FAILED.to_string(),
    };
    if outcome.is_error {
        status = ROW_FAILED.to_string();
    }
    if raw_status == "unstructured" {
        status = ROW_FAILED.to_string();
        errors.push(
            "worker returned no structured closing report — a council task is only done when it ends with the report contract."
                .to_string(),
        );
    }

    let missing_artifacts: Vec<String> = task
        .artifacts
        .iter()
        .filter(|path| !std::path::Path::new(path.as_str()).exists())
        .cloned()
        .collect();
    if !missing_artifacts.is_empty() && status == ROW_COMPLETED {
        status = ROW_FAILED.to_string();
        errors.push(format!(
            "declared artifact(s) missing on disk: {}",
            missing_artifacts.join(", ")
        ));
    }

    TaskPacket {
        status,
        summary,
        evidence,
        errors,
        artifacts_ok: missing_artifacts.is_empty(),
        missing_artifacts,
        input_tokens: outcome.input_tokens,
        output_tokens: outcome.output_tokens,
        cost_usd: price.map(|p| turn_cost(outcome.input_tokens, outcome.output_tokens, p)),
        review: None,
    }
}

// ---------------------------------------------------------------------------
// Prompts the engine assembles (worker briefs, reviewer briefs)
// ---------------------------------------------------------------------------

/// The worker's task text: the Lead's brief plus the acceptance
/// criteria it will be judged against.
pub fn worker_task_text(task: &CouncilTaskInput) -> String {
    let criteria: Vec<String> = task
        .acceptance
        .iter()
        .map(|c| format!("- {c}"))
        .collect();
    format!(
        "{}\n\nAcceptance criteria — your closing report's summary must address EACH one:\n{}",
        task.brief,
        criteria.join("\n")
    )
}

/// The worker's context: packets of the tasks it depends on. These
/// are the council's verified premises — downstream workers build on
/// them instead of re-deriving (and re-paying for) the same work.
pub fn worker_context(board: &CouncilBoard, task: &CouncilTaskInput) -> String {
    let mut blocks = Vec::new();
    for dep_id in &task.depends_on {
        let Some(row) = board.row(dep_id) else { continue };
        let Some(packet) = &row.packet else { continue };
        let mut block = format!(
            "--- Input from task `{}` ({}) — status: {} ---\n{}",
            row.task.id,
            row.task.title,
            row.status,
            cap_chars(&packet.summary, UPSTREAM_PACKET_CAP_CHARS)
        );
        if !packet.evidence.is_empty() {
            let lines: Vec<String> = packet
                .evidence
                .iter()
                .map(|e| {
                    let claim = e.get("claim").and_then(Value::as_str).unwrap_or("?");
                    let verified = e
                        .get("verified")
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "null".to_string());
                    format!("- {claim} (verified: {verified})")
                })
                .collect();
            block.push_str(&format!("\nEvidence:\n{}", lines.join("\n")));
        }
        if !packet.errors.is_empty() {
            block.push_str(&format!("\nDeclared errors: {}", packet.errors.join("; ")));
        }
        blocks.push(block);
    }
    blocks.join("\n\n")
}

/// The `deliverable` string for a worker turn: title + criteria, so
/// the subagent prompt itself demands a report that addresses them.
pub fn deliverable_text(task: &CouncilTaskInput) -> String {
    format!("{} — acceptance: {}", task.title, task.acceptance.join("; "))
}

/// Appended to a group-mode worker's DM text: a real bot's turn has
/// no subagent system prompt, so the closing-report contract the
/// council parses must be demanded inline.
pub const GROUP_REPORT_DEMAND: &str = "\n\nIMPORTANT — end your reply with a closing report in exactly this form: at most a short prose line, then a fenced ```json block:\n{\"status\": \"completed\" | \"partial\" | \"failed\", \"summary\": \"<what you did, the key results, and how each acceptance criterion above is met>\", \"evidence\": [\"<one checkable claim per entry: a bare file path for each file you created or changed, a URL for each source you used, a concrete value for each result>\"], \"errors\": [\"<anything that went wrong>\"]}\nThe council reads ONLY this block — make the summary self-contained.";

/// Group mode: who reviews each task. The reviewer circle runs over
/// the DISTINCT assignee bots in declaration order — a task is
/// reviewed by the next distinct assignee after its own author
/// (wrapping around), never by the author. A task whose author is
/// the only distinct assignee gets `None` (no peer exists; the
/// engine records the review as unavailable rather than fake one).
pub fn reviewer_assignment(
    tasks: &[CouncilTaskInput],
) -> std::collections::HashMap<String, Option<String>> {
    let mut circle: Vec<&str> = Vec::new();
    for task in tasks {
        if let Some(bot) = &task.bot {
            if !circle.contains(&bot.as_str()) {
                circle.push(bot.as_str());
            }
        }
    }
    let mut out = std::collections::HashMap::new();
    for task in tasks {
        let reviewer = match &task.bot {
            Some(author) if circle.len() > 1 => {
                let idx = circle
                    .iter()
                    .position(|b| b == &author.as_str())
                    .unwrap_or(0);
                Some(circle[(idx + 1) % circle.len()].to_string())
            }
            _ => None,
        };
        out.insert(task.id.clone(), reviewer);
    }
    out
}

fn cap_chars(text: &str, cap: usize) -> String {
    if text.chars().count() <= cap {
        return text.to_string();
    }
    let head: String = text.chars().take(cap).collect();
    format!("{head}…")
}

// ---------------------------------------------------------------------------
// Peer review (design §6)
// ---------------------------------------------------------------------------

/// What a reviewer concluded, parsed from its closing report.
#[derive(Clone, Debug, PartialEq)]
pub enum ReviewVerdict {
    Pass,
    Fail(Vec<String>),
    /// The reviewer itself failed, timed out, or produced no verdict
    /// marker — never silently treated as a pass.
    Unavailable,
}

/// The reviewer's task text: judge the packet against the criteria,
/// citing evidence — never redo the work.
pub fn reviewer_task_text(task: &CouncilTaskInput, packet: &TaskPacket) -> String {
    let criteria: Vec<String> = task
        .acceptance
        .iter()
        .map(|c| format!("- {c}"))
        .collect();
    let evidence: Vec<String> = packet
        .evidence
        .iter()
        .map(|e| {
            let claim = e.get("claim").and_then(Value::as_str).unwrap_or("?");
            let verified = e
                .get("verified")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "null".to_string());
            format!("- {claim} (verified: {verified})")
        })
        .collect();
    format!(
        "You are the PEER REVIEWER for a council task. You did NOT do this work — judge it ONLY against the acceptance criteria and the evidence in the worker's report below. Do not redo the task. If the report cites file paths, you may open the files to check a specific claim.\n\nTask: {}\nBrief: {}\n\nAcceptance criteria:\n{}\n\nWorker's report:\nSummary: {}\nEvidence:\n{}\nDeclared errors: {}\n\nYour closing report's summary MUST start with a first line that is exactly `VERDICT: pass` or `VERDICT: fail`. `pass` requires every criterion backed by the evidence shown. If `fail`, each following line of the summary must cite ONE specific problem (criterion unmet, evidence missing or contradicted) — a fail without a cited problem does not count.",
        task.title,
        task.brief,
        criteria.join("\n"),
        packet.summary,
        if evidence.is_empty() { "(none)".to_string() } else { evidence.join("\n") },
        if packet.errors.is_empty() { "(none)".to_string() } else { packet.errors.join("; ") },
    )
}

/// Parse a reviewer's closing report into a verdict. The verdict
/// marker is the first summary line; fail issues are the lines after
/// it. No marker → [`ReviewVerdict::Unavailable`].
pub fn parse_review_verdict(report_json: &str) -> ReviewVerdict {
    let report: Value = match serde_json::from_str(report_json) {
        Ok(v) => v,
        Err(_) => return ReviewVerdict::Unavailable,
    };
    match report.get("status").and_then(Value::as_str) {
        Some("completed") | Some("partial") => {}
        _ => return ReviewVerdict::Unavailable,
    }
    let summary = report.get("summary").and_then(Value::as_str).unwrap_or("");
    let mut lines = summary.lines();
    let first = match lines.next() {
        Some(line) => line.trim().to_lowercase(),
        None => return ReviewVerdict::Unavailable,
    };
    if first.starts_with("verdict: pass") {
        return ReviewVerdict::Pass;
    }
    if first.starts_with("verdict: fail") {
        let mut issues: Vec<String> = lines
            .map(|l| l.trim().trim_start_matches('-').trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        if issues.is_empty() {
            issues.push(
                "reviewer marked fail without citing a specific issue (weak review — the Lead decides)"
                    .to_string(),
            );
        }
        return ReviewVerdict::Fail(issues);
    }
    ReviewVerdict::Unavailable
}

// ---------------------------------------------------------------------------
// The council report the Lead receives
// ---------------------------------------------------------------------------

/// Render the board into the JSON report handed back to the Lead:
/// per-task packets (summaries + evidence, never transcripts), the
/// budget ledger, and the engine's notes. The Lead synthesizes from
/// this and arbitrates anything marked `disputed`.
pub fn render_report(board: &CouncilBoard) -> Value {
    json!({
        "council_id": board.run_id,
        "goal": board.goal,
        "status": board.status,
        "model": board.model,
        "price_source": board.price_source,
        "budget": {
            "cap_usd": board.budget_usd,
            "spent_usd": board.spent_usd,
            "warned_80pct": board.budget_warned,
        },
        "tasks": board.rows.iter().map(|row| {
            let packet = row.packet.as_ref();
            json!({
                "id": row.task.id,
                "title": row.task.title,
                "bot": row.task.bot,
                "status": row.status,
                "attempts": row.attempts,
                "review_rounds": row.review_rounds,
                "revisions": row.revisions,
                "summary": packet.map(|p| p.summary.clone()),
                "evidence": packet.map(|p| p.evidence.clone()).unwrap_or_default(),
                "errors": packet.map(|p| p.errors.clone()).unwrap_or_default(),
                "artifacts_ok": packet.map(|p| p.artifacts_ok),
                "missing_artifacts": packet.map(|p| p.missing_artifacts.clone()).unwrap_or_default(),
                "review": packet.and_then(|p| p.review.as_ref()).map(|r| json!({
                    "verdict": r.verdict,
                    "issues": r.issues,
                    "reviewer": r.reviewer,
                    "cost_usd": r.cost_usd,
                })),
                "input_tokens": packet.map(|p| p.input_tokens).unwrap_or(0),
                "output_tokens": packet.map(|p| p.output_tokens).unwrap_or(0),
                "cost_usd": packet.and_then(|p| p.cost_usd),
            })
        }).collect::<Vec<_>>(),
        "notes": board.notes,
    })
}

// ---------------------------------------------------------------------------
// The registry tool (schema + honest refusal; execution is intercepted
// by the ReAct loop, exactly like `spawn_subagent`)
// ---------------------------------------------------------------------------

/// `run_council`: Lead-level orchestration over subagent turns.
pub struct RunCouncil;

#[async_trait]
impl Tool for RunCouncil {
    fn name(&self) -> &str {
        TOOL_NAME
    }

    fn description(&self) -> &str {
        "Run a COUNCIL for a hard, decomposable goal: you (the Lead) split the goal into 2–8 tasks with checkable acceptance criteria; isolated worker subagents execute them (in parallel where the dependency graph allows); each result returns as a structured packet, never a transcript. Workers' outputs feed the tasks that depend on them as verified premises, so work is not re-derived. Tasks with `review` on (default) are cross-checked by a fresh peer reviewer against the criteria; a failed review gets ONE revision round, then the task is marked `disputed` for YOU to arbitrate from the evidence in the report. Costs are priced at standard list prices and capped by `max_cost_usd` (default $20): spawning stops at the cap and remaining tasks come back `skipped_budget`. A council multiplies cost — small or strictly sequential work belongs to a single worker. GROUP MODE: when you call this inside a group turn and set `bot` (a member bot's name) on EVERY task, each task runs as a REAL turn of that bot (its own provider, model, memory and tools) via bot-to-bot DM, and the peer reviewer is the next distinct assignee bot — never the author, never you. In group mode per-task USD is not attributed on the board (usage is ledgered per bot in the cost ledger); runaway protection is structural (task/revision/review caps). The board persists at $BOOM_HOME/council/. Returns the council report JSON: per-task status (attested/completed/partial/disputed/failed/skipped_*), summaries, evidence, review verdicts, and the spend ledger. You synthesize the final answer from it."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "goal": {
                    "type": "string",
                    "description": "The overall goal this council must achieve."
                },
                "tasks": {
                    "type": "array",
                    "description": "2–8 tasks forming a DAG. Independent tasks run in parallel; a task starts when every task in its depends_on has delivered an accepted packet, which is passed to it as context.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string", "description": "Short unique task id, e.g. \"research\", \"draft\", \"a1\"." },
                            "title": { "type": "string", "description": "Human-readable task title." },
                            "brief": { "type": "string", "description": "Concrete, self-contained instruction: what to do, with what input, what output. The worker sees ONLY this plus upstream packets — no conversation history." },
                            "acceptance": { "type": "array", "items": { "type": "string" }, "description": "REQUIRED: checkable done-criteria. The mechanical gate, the peer reviewer, and your own sign-off all judge against these." },
                            "depends_on": { "type": "array", "items": { "type": "string" }, "description": "Task ids whose packets this task needs as input. Only declare REAL dependencies — everything else runs in parallel." },
                            "artifacts": { "type": "array", "items": { "type": "string" }, "description": "File paths this task must produce; a 'completed' report with a missing artifact is mechanically downgraded to failed." },
                            "review": { "type": "boolean", "description": "Peer cross-check by a fresh reviewer (default true). Turn off only for low-risk support tasks." },
                            "bot": { "type": "string", "description": "GROUP MODE only (call run_council from inside a group turn): the NAME of the group member bot that must execute this task as a real bot turn (its own provider, model and memory). Either EVERY task names a bot (group council) or NONE does (subagent council) — mixing is refused. Do not assign a task to yourself: the Lead never executes. The peer reviewer is the next distinct assignee bot in declaration order, never the author; a council where every task goes to one bot has no peer and its reviews come back unavailable." }
                        },
                        "required": ["id", "brief", "acceptance"]
                    }
                },
                "max_cost_usd": { "type": "number", "description": "Hard spend cap for the whole run in USD at standard list prices (warning at 80%). Default 20." },
                "force": { "type": "boolean", "description": "Bypass the minimum-size gate (<3 tasks and <$2 estimated). Use only when small work genuinely needs independent cross-checking." }
            },
            "required": ["goal", "tasks"]
        })
    }

    async fn execute(&self, _args: Value) -> Result<Value, ToolError> {
        Err(ToolError::Other(
            "run_council can only run inside an agent turn — \
             call it from the ReAct loop, not via direct tool dispatch."
                .to_string(),
        ))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: &str, deps: &[&str]) -> CouncilTaskInput {
        CouncilTaskInput {
            id: id.to_string(),
            title: format!("Task {id}"),
            brief: format!("Do the work for {id}"),
            acceptance: vec!["result is checkable".to_string()],
            depends_on: deps.iter().map(|d| d.to_string()).collect(),
            artifacts: Vec::new(),
            review: true,
            bot: None,
        }
    }

    fn gtask(id: &str, bot: &str) -> CouncilTaskInput {
        let mut t = task(id, &[]);
        t.bot = Some(bot.to_string());
        t
    }

    #[test]
    fn reviewer_assignment_walks_the_circle() {
        let tasks = vec![gtask("a", "BotA"), gtask("b", "BotB"), gtask("c", "BotA")];
        let map = reviewer_assignment(&tasks);
        assert_eq!(map["a"], Some("BotB".to_string()));
        assert_eq!(map["b"], Some("BotA".to_string()));
        // BotA's second task is still reviewed by BotB, never by BotA.
        assert_eq!(map["c"], Some("BotB".to_string()));
        // A single distinct assignee has no peer.
        let solo = vec![gtask("a", "BotA"), gtask("b", "BotA")];
        let map = reviewer_assignment(&solo);
        assert_eq!(map["a"], None);
        assert_eq!(map["b"], None);
        // Subagent-mode tasks (no bot) never get a named reviewer.
        let plain = vec![task("a", &[]), task("b", &[])];
        assert_eq!(reviewer_assignment(&plain)["a"], None);
    }

    fn board_with(tasks: Vec<CouncilTaskInput>) -> CouncilBoard {
        CouncilBoard::new(
            "council_test".to_string(),
            "sess".to_string(),
            "goal".to_string(),
            tasks,
            20.0,
            Some("gemini-3.8-flash".to_string()),
            Some("standard-list test".to_string()),
        )
    }

    fn outcome(report: Value, is_error: bool) -> SubTurnOutcome {
        SubTurnOutcome {
            report_json: report.to_string(),
            is_error,
            input_tokens: 1_000,
            output_tokens: 200,
        }
    }

    #[test]
    fn price_lookup_exact_contains_and_longest_key() {
        let table: Vec<(&str, f64, f64)> = SEED_PRICES.to_vec();
        assert_eq!(table_price_for(&table, "gpt-5"), Some((1.25, 10.0)));
        // Exact beats the shorter contained key.
        assert_eq!(table_price_for(&table, "gpt-5-mini"), Some((0.25, 2.0)));
        // Provider-prefixed ids find their bare key by containment.
        assert_eq!(table_price_for(&table, "claude-sonnet-5.5"), Some((2.0, 10.0)));
        assert_eq!(table_price_for(&table, "totally-unknown-9"), None);
        assert_eq!(normalize_model_id("OpenAI/GPT-5 "), "gpt-5");
        assert_eq!(normalize_model_id("gemini-3.8-flash-tiered"), "gemini-3.8-flash-tiered");
    }

    #[test]
    fn parse_tasks_requires_acceptance() {
        let args = json!({"tasks": [{"id": "a", "brief": "do it"}]});
        let err = parse_tasks(&args).unwrap_err();
        assert!(err.contains("acceptance"), "err: {err}");
        let ok = json!({"tasks": [{"id": "a", "brief": "do it", "acceptance": ["done"]}]});
        let tasks = parse_tasks(&ok).unwrap();
        assert_eq!(tasks.len(), 1);
        assert!(tasks[0].review, "review defaults to on");
    }

    #[test]
    fn validate_plan_rejects_bad_graphs() {
        // One task is not a council.
        assert!(validate_plan(&[task("a", &[])]).is_err());
        // Duplicate ids.
        assert!(validate_plan(&[task("a", &[]), task("a", &[])]).is_err());
        // Missing dependency.
        assert!(validate_plan(&[task("a", &["ghost"]), task("b", &[])]).is_err());
        // Cycle.
        assert!(validate_plan(&[task("a", &["b"]), task("b", &["a"])]).is_err());
        // Over the cap.
        let many: Vec<CouncilTaskInput> = (0..=MAX_COUNCIL_TASKS)
            .map(|i| task(&format!("t{i}"), &[]))
            .collect();
        assert!(validate_plan(&many).is_err());
        // A real DAG passes.
        assert!(validate_plan(&[task("a", &[]), task("b", &["a"]), task("c", &[])]).is_ok());
    }

    #[test]
    fn gate_needs_size_or_force() {
        let two = vec![task("a", &[]), task("b", &[])];
        let three = vec![task("a", &[]), task("b", &[]), task("c", &[])];
        assert!(gate_check(&two, Some(0.50), false).is_err());
        assert!(gate_check(&two, Some(0.50), true).is_ok());
        assert!(gate_check(&two, Some(2.50), false).is_ok());
        assert!(gate_check(&three, None, false).is_ok());
        // Unknown price + 2 tasks + no force → refused.
        assert!(gate_check(&two, None, false).is_err());
    }

    #[test]
    fn ready_and_blocked_follow_the_dag() {
        let mut board = board_with(vec![task("a", &[]), task("b", &["a"]), task("c", &[])]);
        assert_eq!(board.ready_ids(), vec!["a".to_string(), "c".to_string()]);
        board.row_mut("a").unwrap().status = ROW_FAILED.to_string();
        // b's only dependency failed terminally → blocked; c still ready.
        assert_eq!(board.ready_ids(), vec!["c".to_string()]);
        assert_eq!(board.blocked_ids(), vec!["b".to_string()]);
        board.row_mut("c").unwrap().status = ROW_COMPLETED.to_string();
        assert!(board.ready_ids().is_empty());
    }

    #[test]
    fn packet_gate_downgrades_missing_artifact_and_unstructured() {
        let mut t = task("a", &[]);
        t.artifacts = vec!["/definitely/not/here/council-test.txt".to_string()];
        let report = json!({"status": "completed", "summary": "done", "evidence": [], "errors": []});
        let packet = packet_from_outcome(&t, &outcome(report, false), Some((1.0, 2.0)));
        assert_eq!(packet.status, ROW_FAILED);
        assert!(!packet.artifacts_ok);
        assert_eq!(packet.cost_usd, Some(0.0014)); // (1000*1 + 200*2) / 1e6

        let plain = json!({"status": "unstructured", "summary": "prose", "evidence": [], "errors": ["no report"]});
        let packet2 = packet_from_outcome(&task("b", &[]), &outcome(plain, false), None);
        assert_eq!(packet2.status, ROW_FAILED);
        assert_eq!(packet2.cost_usd, None);
        assert!(packet2.errors.iter().any(|e| e.contains("no structured closing report")));
    }

    #[test]
    fn budget_state_thresholds() {
        let mut board = board_with(vec![task("a", &[]), task("b", &[])]);
        assert_eq!(board.budget_state(), BudgetState::Ok);
        board.add_spend(Some(16.0)); // exactly 80% of 20
        assert_eq!(board.budget_state(), BudgetState::Warned);
        board.add_spend(Some(4.0));
        assert_eq!(board.budget_state(), BudgetState::Exhausted);
    }

    #[test]
    fn board_save_load_round_trip() {
        let dir = std::env::temp_dir().join(format!("boom-council-test-{}", uuid::Uuid::new_v4().simple()));
        let board = board_with(vec![task("a", &[]), task("b", &["a"])]);
        board.save_to(&dir).unwrap();
        let loaded = CouncilBoard::load_from(&dir, "council_test").unwrap();
        assert_eq!(loaded, board);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn review_verdict_parsing() {
        let pass = json!({"status": "completed", "summary": "VERDICT: pass\nall criteria backed", "evidence": [], "errors": []});
        assert_eq!(parse_review_verdict(&pass.to_string()), ReviewVerdict::Pass);
        let fail = json!({"status": "completed", "summary": "VERDICT: fail\n- criterion 2 unmet: no test output\n- evidence missing for the export", "evidence": [], "errors": []});
        match parse_review_verdict(&fail.to_string()) {
            ReviewVerdict::Fail(issues) => {
                assert_eq!(issues.len(), 2);
                assert!(issues[0].contains("criterion 2"));
            }
            other => panic!("expected Fail, got {other:?}"),
        }
        // Reviewer produced no usable report → unavailable, never a pass.
        let dead = json!({"status": "failed", "summary": "", "evidence": [], "errors": ["boom"]});
        assert_eq!(parse_review_verdict(&dead.to_string()), ReviewVerdict::Unavailable);
        let vague = json!({"status": "completed", "summary": "looks fine to me", "evidence": [], "errors": []});
        assert_eq!(parse_review_verdict(&vague.to_string()), ReviewVerdict::Unavailable);
    }

    #[test]
    fn worker_context_carries_upstream_packets() {
        let mut board = board_with(vec![task("a", &[]), task("b", &["a"])]);
        {
            let row = board.row_mut("a").unwrap();
            row.status = ROW_COMPLETED.to_string();
            row.packet = Some(TaskPacket {
                status: ROW_COMPLETED.to_string(),
                summary: "found 3 sources".to_string(),
                evidence: vec![json!({"claim": "https://example.com/x", "verified": null})],
                errors: Vec::new(),
                artifacts_ok: true,
                missing_artifacts: Vec::new(),
                input_tokens: 10,
                output_tokens: 5,
                cost_usd: None,
                review: None,
            });
        }
        let ctx = worker_context(&board, &task("b", &["a"]));
        assert!(ctx.contains("found 3 sources"));
        assert!(ctx.contains("https://example.com/x"));
    }
}
