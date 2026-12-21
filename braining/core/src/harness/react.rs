//! ReAct execution loop: think → act → observe.
//!
//! Ports:
//! - `agent/src/loop/react.py` — `ReActLoop` (tool-call loop, token budget,
//!   parallel tool execution, session transcript)
//! - `agent/src/loop/tool_selector.py` — keyword-based tool pruning so the
//!   model only sees a relevant subset of schemas each turn
//! - `agent/src/loop/smart_turns.py` — [`TurnController`] smart early exit
//!
//! Deliberately *not* ported (environment integrations, not loop logic):
//! streaming callbacks, `StateDB` transcript persistence, `prompt_builder`,
//! the compressor, checkpoint snapshots and the approval Telegram bridge.
//! Those belong to the app layer that wires the harness up.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::FutureExt;
use serde_json::Value;
use tokio::task::JoinSet;

use super::council;
use super::loop_guard;
use super::subagent;
use super::trajectory::{TokenLedger, Trajectory};
use super::watchdog::{CutReason, TurnWatchdog};
use super::types::{
    AgentError, LlmClient, LlmResponse, Message, ParsedToolCall, ReactStep, ToolCall,
    ToolExecutor, ToolSchema, TurnPhase, TurnResult,
};
use super::HarnessConfig;

// ---------------------------------------------------------------------------
// Turn progress phases (Thoughts timeline)
// ---------------------------------------------------------------------------

/// Tool names whose execution reads as `searching` in the UI rather than a
/// generic `tool_call` — they are all web-research tools.
const SEARCH_TOOLS: &[&str] = &["web_search", "web_fetch", "deep_research", "github_trending", "web_scrape", "web_map", "web_crawl"];

mod policy;
pub use policy::{AllowAllPolicy, ToolGroup, ToolSelector, select_or_all};
use policy::{call_signature, is_blank};

mod deck;
use deck::ToolDeck;

mod checks;
mod research;
mod dispatch;
mod workers;
mod council_run;
mod setup;
mod synthesis;
mod turn;

use checks::*;
pub(crate) use research::*;
use dispatch::*;
use workers::*;
use council_run::*;

fn is_search_tool(name: &str) -> bool {
    SEARCH_TOOLS.contains(&name)
}

/// A one-line summary of a tool call's most informative argument
/// (the search query, the URL, the file path...), for the live
/// activity feed. `None` when there is nothing worth showing.
pub(crate) fn summarize_tool_args(args: &Value) -> Option<String> {
    const KEYS: &[&str] = &[
        "query", "url", "path", "command", "pattern", "name", "title", "prompt", "text",
        "to_bot_name", "task",
    ];
    let obj = args.as_object()?;
    let pick = |v: &Value| -> Option<String> {
        let raw = v.as_str()?.trim();
        if raw.is_empty() {
            return None;
        }
        let mut out: String = raw.chars().take(64).collect();
        if raw.chars().count() > 64 {
            out.push('\u{2026}');
        }
        Some(out.replace('\n', " "))
    };
    for key in KEYS {
        if let Some(v) = obj.get(*key) {
            if let Some(summary) = pick(v) {
                return Some(summary);
            }
        }
    }
    // Fall back to the first string value of any argument.
    obj.values().find_map(pick)
}

/// Best-effort progress report for the Thoughts timeline: a closed or
/// disconnected receiver just drops the phase — the turn itself is
/// unaffected.
fn emit_phase(
    progress: &Option<tokio::sync::mpsc::UnboundedSender<TurnPhase>>,
    phase: TurnPhase,
) {
    if let Some(tx) = progress {
        let _ = tx.send(phase);
    }
}

/// The watchdog tap's flush handle: the seal the turn sends when
/// it is done emitting, plus the forwarder task that drains the
/// tap on seal (see the `ReActLoop::tap_progress`).
type TapFlush = (
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
);

/// Seal the tap and wait until the forwarder has delivered every
/// queued phase to the caller's sink. Post-seal the forwarder only
/// drains a finite queue through unbounded (never-blocking) sends,
/// so this await is bounded by the queue length, never by another
/// task's lifetime. A forwarder that already exited (sink gone /
/// tap closed) makes the await a no-op.
async fn flush_tap(tap: Option<TapFlush>) {
    if let Some((seal, handle)) = tap {
        let _ = seal.send(());
        let _ = handle.await;
    }
}

// ---------------------------------------------------------------------------
// Tool policy (guardrail + approval gate seam)
// ---------------------------------------------------------------------------

/// Pre-execution verdict for a tool call. Mirrors `ReActLoop._refusal`:
/// the Python version screens shell-bound tools through a guardrail and
/// everything outside `SAFE_TOOLS` through an approval gate. `Ok(())`
/// means "may proceed"; `Err(reason)` becomes an error observation.
#[async_trait]
pub trait ToolPolicy: Send + Sync {
    async fn check(&self, call: &ToolCall) -> Result<(), String>;

    /// Post-execution seam: runs on the observation of a call that
    /// actually executed, after the secret-shield redaction and
    /// before the observation is recorded anywhere (trace,
    /// trajectory, model message). A policy that released the call
    /// in `check` may annotate what the model is about to see —
    /// e.g. the approval gate flags an approved payment whose
    /// result carries no confirmation signal. Annotation only:
    /// implementations must not block, fail, or rewrite the tool's
    /// own result. Default: identity.
    async fn after_execution(&self, _call: &ToolCall, observation: String) -> String {
        observation
    }

    /// The bot this policy attributes its turns to, when the policy
    /// knows one (the approval gate does — it is built per bot
    /// turn). Keys per-bot budgets (the subagent fan-out cap) to
    /// the same identity the broker enforces. Default: unknown.
    fn bot_id(&self) -> Option<String> {
        None
    }
}

/// Default policy: allow everything (the app layer installs the real one).
pub struct TurnController {
    pub max_turns: usize,
    patience: u32,
    signatures: Vec<Vec<(String, String)>>,
    observations: Vec<String>,
    /// Per-step digest of that step's observations, parallel to
    /// `signatures`. Rule 1 (repeated calls) only fires when the
    /// observation digest also repeats: identical calls whose
    /// results changed (a click chain landing on a new page, say)
    /// are progress, not a loop.
    observation_hashes: Vec<u64>,
    error_tool: String,
    error_streak: u32,
}

impl TurnController {
    pub fn new(max_turns: usize) -> Self {
        Self {
            max_turns,
            patience: 2,
            signatures: Vec::new(),
            observations: Vec::new(),
            observation_hashes: Vec::new(),
            error_tool: String::new(),
            error_streak: 0,
        }
    }

    /// How many turns have been recorded so far.
    pub fn turns_used(&self) -> usize {
        self.signatures.len()
    }

    /// Forget all history; reuse the controller for a fresh prompt.
    pub fn reset(&mut self) {
        self.signatures.clear();
        self.observations.clear();
        self.observation_hashes.clear();
        self.error_tool.clear();
        self.error_streak = 0;
    }

    /// Store this turn's calls and observations for future comparisons.
    pub fn record_turn(&mut self, tool_calls: &[(String, Value)], observations: &[String]) {
        self.signatures.push(call_signature(tool_calls));
        let mut joined = String::new();
        for observation in observations {
            joined.push_str(observation);
            joined.push('\u{1}');
        }
        self.observation_hashes.push(loop_guard::digest(&joined));
        self.observations.extend(observations.iter().cloned());
    }

    /// Return `(continue?, reason)` with reason one of
    /// `"repeated_tool_calls"`, `"empty_observations"`, `"repeated_errors"`
    /// or `"ok"`.
    ///
    /// The caller records the turn first, so the current turn is already the
    /// last history entry. The turn bound itself is enforced by the loop's
    /// own `max_turns`, not here.
    pub fn should_continue(
        &mut self,
        tool_calls: &[(String, Value)],
        observations: &[String],
    ) -> (bool, &'static str) {
        let sig = call_signature(tool_calls);

        // 1) The model issued the exact same calls (names + arguments) as the
        //    previous turn AND got the exact same observations back: stuck
        //    in a loop, more turns will not help. Same calls with changed
        //    observations are progress (e.g. clicking the same "next" link
        //    ref on each new page of a chain), not a repeat.
        if !sig.is_empty()
            && self.signatures.len() >= 2
            && self.signatures[self.signatures.len() - 1]
                == self.signatures[self.signatures.len() - 2]
            && self.observation_hashes.len() >= 2
            && self.observation_hashes[self.observation_hashes.len() - 1]
                == self.observation_hashes[self.observation_hashes.len() - 2]
        {
            return (false, "repeated_tool_calls");
        }

        // 2) Two observations in a row carry no information: the tools are
        //    returning nothing, the model has nothing new to work with.
        if self.observations.len() >= 2 {
            let n = self.observations.len();
            if is_blank(&self.observations[n - 1]) && is_blank(&self.observations[n - 2]) {
                return (false, "empty_observations");
            }
        }

        // 3) The same single tool errored `patience + 1` turns in a row.
        //    Also catches several erroring observations for one tool inside
        //    the current turn.
        let single_tool = if sig.len() == 1 { Some(sig[0].0.as_str()) } else { None };
        if let Some(tool) = single_tool {
            if !observations.is_empty() && observations.iter().all(|o| o.contains("Error")) {
                if tool == self.error_tool {
                    self.error_streak += 1;
                } else {
                    self.error_tool = tool.to_string();
                    self.error_streak = 1;
                }
            } else {
                self.error_tool.clear();
                self.error_streak = 0;
            }
        } else {
            self.error_tool.clear();
            self.error_streak = 0;
        }
        if self.error_streak > self.patience {
            return (false, "repeated_errors");
        }

        (true, "ok")
    }
}

// ---------------------------------------------------------------------------
// ReActLoop
// ---------------------------------------------------------------------------

/// Parts of the loop shared across concurrently-executed tool calls
/// (cloned `Arc`s, so `tokio::spawn` gets `'static` futures).
#[derive(Clone)]
struct Shared {
    llm: Arc<dyn LlmClient>,
    tools: Arc<dyn ToolExecutor>,
    config: HarnessConfig,
    selector: Option<ToolSelector>,
    policy: Option<Arc<dyn ToolPolicy>>,
    tool_schemas: Vec<ToolSchema>,
    /// Subagent nesting depth of this turn: 0 = normal turn, 1 = subagent,
    /// 2 = sub-subagent. Caps how deep `spawn_subagent` may recurse.
    subagent_depth: u8,
    /// Park oracle for the turn watchdog (BITE 1): `true` while this
    /// turn is parked on a broker approval — parked time is frozen
    /// out of the watchdog's clocks, never counted as a stall.
    /// Installed by the wiring layer via
    /// [`ReActLoop::with_park_check`]; `None` = the turn can never
    /// park (bare harness use, tests without a broker policy).
    park_check: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// Deferred tool presentation (ToolDeck): built from this loop's
    /// scoped schemas at construction; the deck itself decides (by
    /// list size) whether deferred presentation is active. Subagent
    /// children build their own deck over their inherited (filtered)
    /// list, so search scope always matches call scope.
    deck: Arc<ToolDeck>,
    /// Anti-loop guard state for this turn (DESIGN §9.2): dispatch
    /// runs in parallel tasks that cannot reach the `ReActLoop`, so
    /// the guard lives here, behind a `Mutex`, and every dispatch
    /// does its check-and-record atomically under the lock. One
    /// guard per turn (per `Shared`); subagent children get their
    /// own instance under the subagent surface. The lock is never
    /// held across an await — every guard call is a short sync
    /// section.
    loop_guard: Arc<Mutex<loop_guard::LoopGuard>>,
}

/// Lock the turn's loop guard, recovering a poisoned lock the way
/// the other stores do (a panicked holder must not wedge every
/// later dispatch in the turn).
fn lock_guard(shared: &Shared) -> std::sync::MutexGuard<'_, loop_guard::LoopGuard> {
    shared
        .loop_guard
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

/// The bot identity shadow events are attributed to: the policy's
/// own id when the turn has one, else the main-turn key (DESIGN
/// §Lớp 3 — stats and logs are keyed per bot, never shared).
fn guard_bot_id(shared: &Shared) -> String {
    shared
        .policy
        .as_ref()
        .and_then(|p| p.bot_id())
        .unwrap_or_else(|| "__main__".to_string())
}

/// Write the guard's shadow events (best-effort; see
/// [`loop_guard::emit_shadow_events`]).
fn emit_guard_events(events: Vec<loop_guard::ShadowEvent>) {
    if !events.is_empty() {
        loop_guard::emit_shadow_events(&events);
    }
}

/// Label a call the dispatch layer itself is refusing
/// (DESIGN §9.1, source 1: malformed args, unknown tool, policy
/// refusal — all Deterministic, labelled at the source).
fn guard_mark_dispatch_error(shared: &Shared, call_id: &str) {
    if shared.config.loop_guard_mode.is_on() {
        lock_guard(shared)
            .mark_dispatch_error(call_id, loop_guard::ErrorClass::Deterministic);
    }
}

/// The ReAct loop: drives model → tool → observation turns until the model
/// answers without requesting a tool, the turn budget is hit, the smart
/// controller bails out, or `max_turns` is exhausted.
///
/// `run_turn` borrows `&mut self` because the live context (messages,
/// trajectory, token ledger) is per-turn mutable state — exactly like the
/// Python loop's `self.messages` / `self.history`.
pub struct ReActLoop {
    shared: Shared,
    messages: Vec<Message>,
    trajectory: Trajectory,
    controller: TurnController,
    ledger: TokenLedger,
    budget_exceeded: bool,
    /// Spend counted against `config.token_budget` — NOT the billed
    /// ledger above. The budget counts the turn's fixed presentation
    /// (system prompt + tool deck) once, with the first model
    /// response; every later response is charged only for what it
    /// carries beyond that fixed prefix, plus all of its output.
    /// Rationale (capability exam Part B, defect 1): the raw sum of
    /// per-step inputs charges the same ~10k-token presentation at
    /// every step, so a subagent child's 60k ceiling was exhausted
    /// by re-sent presentation alone before trivial work finished —
    /// the ceiling was sized before ToolDeck existed. Counted this
    /// way the ceiling still bounds real work (retained history is
    /// charged in full at every step it rides along, output always
    /// counts), it just stops taxing the room rent per step.
    budget_spend: u64,
    /// Estimated tokens of this turn's fixed presentation, measured
    /// at turn start from the actual system prompt + presented
    /// schemas (the codebase's chars/4 estimator).
    budget_static_tokens: u64,
    /// Model responses charged so far this turn (the first one is
    /// charged its full input; see `budget_spend`).
    budget_charges: u64,
}

impl ReActLoop {
    pub fn new(
        llm: Arc<dyn LlmClient>,
        tools: Arc<dyn ToolExecutor>,
        config: HarnessConfig,
        tool_schemas: Vec<ToolSchema>,
    ) -> Self {
        let controller = TurnController::new(config.max_turns);
        let session_id = config.session_id.clone();
        let deck = Arc::new(ToolDeck::build(&tool_schemas));
        let guard = Arc::new(Mutex::new(loop_guard::LoopGuard::new(
            config.loop_guard_mode,
            config.max_turns,
            &config.session_id,
            loop_guard::GuardSurface::Chat,
        )));
        // Loop guard learning (P4): attach the stats store home
        // when the config carries one (the wiring layer sets
        // `$DIAS_HOME`; tests leave it unset and stay hermetic).
        // Subagent loops clone the config, so the store home
        // propagates to them with their own surface (§9.6).
        if let Some(store) = &config.loop_guard_store {
            guard
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .set_store_home(Some(store.clone()));
        }
        Self {
            shared: Shared { llm, tools, config, selector: None, policy: None, tool_schemas, subagent_depth: 0, park_check: None, deck, loop_guard: guard },
            messages: Vec::new(),
            trajectory: Trajectory::new(session_id),
            controller,
            ledger: TokenLedger::default(),
            budget_exceeded: false,
            budget_spend: 0,
            budget_static_tokens: 0,
            budget_charges: 0,
        }
    }

    /// Set the subagent nesting depth (crate-internal: used when a parent
    /// turn spawns this loop as a subagent).
    pub(crate) fn with_subagent_depth(mut self, depth: u8) -> Self {
        self.shared.subagent_depth = depth;
        // Loop guard (DESIGN §9.6): subagent turns run the guard
        // under their own surface, so their evidence never mixes
        // with the chat surface's.
        if depth > 0 {
            lock_guard(&self.shared).set_surface(loop_guard::GuardSurface::Subagent);
        }
        self
    }

    pub fn with_selector(mut self, selector: ToolSelector) -> Self {
        self.shared.selector = Some(selector);
        self
    }

    pub fn with_policy(mut self, policy: Arc<dyn ToolPolicy>) -> Self {
        self.shared.policy = Some(policy);
        self
    }

    /// Install the turn watchdog's park oracle (BITE 1): a probe
    /// reporting whether this turn is currently parked on a broker
    /// approval. While it reports true, the watchdog freezes both
    /// of its clocks — a parked turn is waiting on a human by
    /// design, not stalling.
    pub fn with_park_check(mut self, check: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.shared.park_check = Some(check);
        self
    }

    /// Seed the tool deck with names discovered by earlier turns of
    /// this conversation (session retention, installed by the wiring
    /// layer). Names outside this loop's scoped list are ignored by
    /// the deck — seeding can never widen a bot's reach.
    pub fn seed_discovered_tools(&self, names: &[String]) {
        self.shared.deck.seed(names);
    }

    /// Tool names this turn's deck has loaded beyond the core set:
    /// discoveries from `search_tools` plus seeded names that belong
    /// to this loop's list. The wiring layer persists these per
    /// session at turn end.
    pub fn discovered_tool_names(&self) -> Vec<String> {
        self.shared.deck.discovered_names()
    }

    pub fn trajectory(&self) -> &Trajectory {
        &self.trajectory
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    pub fn budget_exceeded(&self) -> bool {
        self.budget_exceeded
    }

    /// Start a fresh conversation without rebuilding the loop.
    pub fn reset(&mut self) {
        self.messages.clear();
        self.trajectory = Trajectory::new(self.shared.config.session_id.clone());
        self.controller.reset();
        self.ledger = TokenLedger::default();
        self.budget_exceeded = false;
        self.budget_spend = 0;
        self.budget_static_tokens = 0;
        self.budget_charges = 0;
    }

    /// Charge one model response against the turn's token budget
    /// (see `budget_spend` on the struct): the first response counts
    /// its full input — that is where the fixed presentation is paid
    /// for, once — and every later response counts only the input it
    /// carries beyond that fixed prefix, plus all of its output.
    /// The billed ledger is deliberately untouched: usage records
    /// keep the provider-reported totals exactly as before.
    fn charge_budget(&mut self, input_tokens: u64, output_tokens: u64) {
        let counted_input = if self.budget_charges == 0 {
            input_tokens
        } else {
            input_tokens.saturating_sub(self.budget_static_tokens)
        };
        self.budget_charges += 1;
        self.budget_spend = self
            .budget_spend
            .saturating_add(counted_input)
            .saturating_add(output_tokens);
    }

    /// Token totals accumulated during the last [`ReActLoop::run_turn`].
    /// The wiring layer reads this after the turn to persist usage/cost.
    pub fn token_ledger(&self) -> &TokenLedger {
        &self.ledger
    }

    /// Execute a single tool programmatically (no model involved).
    /// Mirrors `ReActLoop.step(action=...)`.
    pub async fn run_single_tool(&mut self, thought: &str, call: ToolCall) -> ReactStep {
        let parsed = ParsedToolCall {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
            args_error: None,
            thought_signature: call.thought_signature.clone(),
        };
        let (call, observation, _is_error, duration) =
            execute_one(&self.shared, &parsed).await;
        let step = ReactStep {
            thought: thought.to_string(),
            action: Some(call.clone()),
            observation: Some(observation.clone()),
        };
        self.trajectory.record_step_with_duration(
            thought,
            Some(call.name.clone()),
            Some(call.arguments.clone()),
            Some(observation),
            duration.map(|d| d.as_millis() as u64),
        );
        step
    }
}

/// Per-turn task-locals snapshotted before crossing a `tokio::spawn`
/// boundary. Task-locals do NOT propagate into spawned tasks, so a
/// detached subagent would silently lose the plan context, the
/// deep-research LLM factory, and (in bot/group turns) the bot-factory
/// and DM contexts — its tools would refuse to run or target the wrong
/// session. The group routes solve the same problem by re-scoping
/// freshly-built contexts inside the new boundary; here the parent
/// turn's live values are cloned out via `try_with` and re-scoped
/// around the detached run.
#[derive(Clone)]
struct CapturedContexts {
    cancel: Option<Arc<crate::harness::cancel::CancelSignal>>,
    plan: Option<crate::tools::plan::PlanContext>,
    research: Option<Arc<crate::tools::research::ResearchLlmFactory>>,
    bot_factory: Option<crate::groups::bot_factory::BotFactoryContext>,
    dm: Option<crate::groups::dm::DmContext>,
    primary_note: Option<crate::groups::primary_map::PrimaryNoteContext>,
    retrieval: Option<Arc<crate::tools::retrieval::RetrievalCollector>>,
    /// The active work contract of a contracted DM recipient turn:
    /// without ferrying it, `work_submit` inside a spawned tool
    /// task would see no contract and refuse — the recipient could
    /// never submit, however well it followed the procedure.
    work: Option<crate::server::work_contract::ActiveWork>,
}

impl CapturedContexts {
    /// Snapshot whichever task-locals the current turn has installed.
    /// Absent contexts stay absent — the detached run then behaves
    /// exactly like a turn that never had them.
    fn capture() -> Self {
        Self {
            cancel: crate::harness::cancel::current(),
            plan: crate::tools::plan::PLAN_CONTEXT
                .try_with(|c| c.clone())
                .ok(),
            research: crate::tools::research::RESEARCH_LLM
                .try_with(|f| f.clone())
                .ok(),
            bot_factory: crate::groups::bot_factory::BOT_FACTORY_CONTEXT
                .try_with(|c| c.clone())
                .ok(),
            dm: crate::groups::dm::DM_CONTEXT.try_with(|c| c.clone()).ok(),
            primary_note: crate::groups::primary_map::PRIMARY_NOTE_CONTEXT
                .try_with(|c| c.clone())
                .ok(),
            retrieval: crate::tools::retrieval::RETRIEVAL_CONTEXT
                .try_with(|c| c.clone())
                .ok(),
            work: crate::server::work_contract::ACTIVE_WORK
                .try_with(|c| c.clone())
                .ok(),
        }
    }

    /// The captured turn-cancel signal, if the spawning turn had
    /// one (a background spawn forwards it into the job's own
    /// signal, so the owner's Stop still reaches the detached job
    /// while the spawning turn lives).
    fn parent_cancel(&self) -> Option<Arc<crate::harness::cancel::CancelSignal>> {
        self.cancel.clone()
    }

    /// Run `fut` with every captured context re-scoped around it,
    /// but under a DIFFERENT cancel signal than the captured one:
    /// background jobs run under their own per-job signal (so
    /// `subagent_cancel` can stop one job without touching the
    /// parent turn), while every other context — plan, bot, DM —
    /// still comes from the spawning turn.
    async fn scope_around_with_cancel<F>(
        mut self,
        cancel: Arc<crate::harness::cancel::CancelSignal>,
        fut: F,
    ) -> F::Output
    where
        F: std::future::Future + Send,
        F::Output: Send,
    {
        self.cancel = Some(cancel);
        self.scope_around(fut).await
    }

    /// Run `fut` with every captured context re-scoped around it.
    async fn scope_around<F>(self, fut: F) -> F::Output
    where
        F: std::future::Future + Send,
        F::Output: Send,
    {
        let mut boxed: std::pin::Pin<
            Box<dyn std::future::Future<Output = F::Output> + Send>,
        > = Box::pin(fut);
        if let Some(sig) = self.cancel {
            boxed = Box::pin(crate::harness::cancel::TURN_CANCEL.scope(sig, boxed));
        }
        if let Some(ctx) = self.plan {
            boxed = Box::pin(crate::tools::plan::PLAN_CONTEXT.scope(ctx, boxed));
        }
        if let Some(factory) = self.research {
            boxed = Box::pin(crate::tools::research::RESEARCH_LLM.scope(factory, boxed));
        }
        if let Some(ctx) = self.bot_factory {
            boxed = Box::pin(crate::groups::bot_factory::BOT_FACTORY_CONTEXT.scope(ctx, boxed));
        }
        if let Some(ctx) = self.dm {
            boxed = Box::pin(crate::groups::dm::DM_CONTEXT.scope(ctx, boxed));
        }
        if let Some(ctx) = self.primary_note {
            boxed = Box::pin(
                crate::groups::primary_map::PRIMARY_NOTE_CONTEXT.scope(ctx, boxed),
            );
        }
        if let Some(collector) = self.retrieval {
            boxed = Box::pin(
                crate::tools::retrieval::RETRIEVAL_CONTEXT.scope(collector, boxed),
            );
        }
        if let Some(work) = self.work {
            boxed = Box::pin(
                crate::server::work_contract::ACTIVE_WORK.scope(work, boxed),
            );
        }
        boxed.await
    }
}

#[cfg(test)]
mod tests;
