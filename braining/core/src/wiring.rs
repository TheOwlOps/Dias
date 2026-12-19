//! Adapter layer: wires the three independently-built subsystems together.
//!
//! The crate's `harness`, `providers`, `tools` and `server` modules were
//! written against *different* seams, so they cannot be plugged into each
//! other directly:
//!
//! | seam | consumer | producer |
//! |---|---|---|
//! | LLM calls | [`harness::types::LlmClient`][harness_llm] (`&[Message] -> String` / native tool calls) | [`providers::LlmClient`][prov_llm] (`ChatRequest -> ChatResponse`) |
//! | tool execution | [`harness::types::ToolExecutor`][exec] (`ToolCall -> ToolResult`) | [`tools::ToolRegistry`][core_reg] (dispatch by name) |
//! | HTTP tools API | [`server::state::ToolRegistry`][srv_reg] (`list_tools` / `run_tool`) | [`tools::ToolRegistry`][core_reg] |
//!
//! This module provides the adapters that close those gaps, plus
//! [`WiredHarness`] — a [`server::state::Harness`] implementation that runs
//! the real [`harness::react::ReActLoop`] over a real provider client and the
//! real tool registry, so the server can replace its no-op harness default
//! ([`server::defaults::NoHarness`]) with a working backend. (The tool
//! registry already ships the real built-in tools by default via
//! [`ServerToolRegistry`]; [`server::defaults::EmptyToolRegistry`] remains
//! as an opt-in no-op for tests that need the honest-empty state.)
//!
//! [harness_llm]: crate::harness::types::LlmClient
//! [prov_llm]: crate::providers::LlmClient
//! [exec]: crate::harness::types::ToolExecutor
//! [core_reg]: crate::tools::ToolRegistry
//! [srv_reg]: crate::server::state::ToolRegistry
//!
//! ## Usage
//!
//! ```no_run
//! use std::sync::Arc;
//! use dias_core::{
//!     providers::{self, ProviderConfig},
//!     server::AppState,
//!     tools::ToolRegistry,
//!     wiring::{ActiveClient, ProviderLlmAdapter, ServerToolRegistry, WiredHarness},
//! };
//!
//! let tools = Arc::new(ToolRegistry::with_builtins());
//! let mut state = AppState::with_defaults();
//! state.tools = Arc::new(ServerToolRegistry::new(tools.clone()));
//! // WiredHarness needs a factory that builds the ACTIVE client per
//! // turn: `providers::from_config` yields the raw LLM client, which
//! // the factory wraps into an `ActiveClient` carrying the provider
//! // id / model / effort the turn runs with. (The server's own
//! // factory does the same, additionally routing the client through
//! // `proxy::wrap`.)
//! state.harness = Arc::new(WiredHarness::new(
//!     Arc::new(|| {
//!         let cfg = ProviderConfig::new("openai", "gpt-4o").with_api_key("sk-...");
//!         providers::from_config(&cfg).map(|client| ActiveClient {
//!             client,
//!             provider_id: "openai".to_string(),
//!             model: "gpt-4o".to_string(),
//!             effort: None,
//!         })
//!     }),
//!     "gpt-4o",
//!     tools,
//! ));
//! ```

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Map, Value};

use crate::harness::react::ReActLoop;
use crate::harness::types as htypes;
use crate::harness::HarnessConfig;
use crate::providers;
use crate::server::state as sstate;
use crate::tools;

mod provider;
mod registry;
mod routing;
#[cfg(test)]
mod tests;

use provider::resolve_turn_model;
pub use provider::{llm_error_from_provider, ProviderLlmAdapter};
pub use registry::{RegistryToolExecutor, ServerToolRegistry};
pub(crate) use registry::schemas_for_registry;
pub(crate) use routing::{classify_research_depth, gate_research_tools, has_action_request, ResearchDepth};
use registry::{skydive_schemas, turn_seed_names};
use routing::{is_chitchat, needs_live_data, react_system_prompt, CHITCHAT_HONESTY_RULE};

/// A [`sstate::Harness`] that runs the real [`ReActLoop`] over a real
/// provider client and the real tool registry.
///
/// The provider client is built per turn by `make_client`, so API keys and
/// model selection stay the app layer's business (e.g. read from the
/// server's [`sstate::ProviderRegistry`]); this module never touches
/// config files or environment variables.
///
/// Notes / deliberate limits:
/// - Every strategy (`auto`, `react`, `dag`, `mass`) runs the
///   ReAct loop; the result is labelled `"react"` honestly. (The
///   DAG/Brain orchestration layer was removed on 2026-10-21 — it
///   was never wired into this path.)
/// - Turns are stateless across calls: a fresh [`ReActLoop`] is built per
///   turn (the server already serializes turns with its turn lock, and
///   session restore is the storage worker's job).
/// - A missing/broken client factory maps to [`sstate::TurnError::Failed`];
///   the route answers 500 `"chat turn failed"` exactly like Python's
///   brain-error branch.
/// A freshly-built provider client plus the per-turn metadata the harness
/// needs: the provider id (for usage/cost records) and the provider's
/// configured reasoning effort (Settings → Providers, never a global).
pub struct ActiveClient {
    pub client: Box<dyn providers::LlmClient>,
    pub provider_id: String,
    pub model: String,
    pub effort: Option<providers::EffortLevel>,
}

/// Per-turn budget override (P2, work-until-done): a task-local a
/// long-run executor installs around ONE turn so the ReAct loop
/// runs with a bigger step budget and a watchdog total cap equal
/// to the run's budget instead of the defaults. No scope installed
/// → the turn is configured exactly as before (this mechanism is
/// invisible to every ordinary turn).
#[derive(Debug, Clone, Copy, Default)]
pub struct TurnBudgetOverride {
    /// Replaces the effort-derived `max_turns` when set.
    pub max_turns: Option<usize>,
    /// Replaces the watchdog's total cap (seconds) when set; the
    /// no-progress window keeps its default.
    pub watchdog_total_secs: Option<u64>,
}

tokio::task_local! {
    /// The current turn's budget override, when its executor
    /// installed one (see [`with_turn_budget`]).
    pub static TURN_BUDGET: TurnBudgetOverride;
}

/// Run `fut` with a per-turn budget override installed for every
/// turn started inside it.
pub async fn with_turn_budget<F: std::future::Future>(
    budget: TurnBudgetOverride,
    fut: F,
) -> F::Output {
    TURN_BUDGET.scope(budget, fut).await
}

/// Which autonomous engine opened a turn, when one did. Ordinary
/// owner turns carry no kind: the distinction is what scopes the
/// repeat guard's enforcement (see [`scoped_loop_guard_mode`]) and
/// the broker's sticky payment denial to self-started work only —
/// a chat turn the owner is watching keeps the historical
/// behaviour byte-identical.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutonomousTurnKind {
    /// A Goal Runner continuation turn.
    GoalRunner,
    /// A work-until-done long run.
    LongRun,
    /// A post-meeting follow-up turn (summary + notify_owner).
    Meeting,
}

tokio::task_local! {
    /// The autonomous engine that opened the current turn, when
    /// its executor installed one (see [`with_autonomous_turn`]).
    pub static AUTONOMOUS_TURN: AutonomousTurnKind;
}

/// Run `fut` with an autonomous-turn scope installed for every
/// turn started inside it. The Goal Runner continuation and the
/// long-run executor wrap their turn call in this; nothing else
/// does, so `autonomous_turn_kind()` is `None` on every ordinary
/// turn.
pub async fn with_autonomous_turn<F: std::future::Future>(
    kind: AutonomousTurnKind,
    fut: F,
) -> F::Output {
    AUTONOMOUS_TURN.scope(kind, fut).await
}

/// The autonomous engine that opened the current turn, if any.
pub fn autonomous_turn_kind() -> Option<AutonomousTurnKind> {
    AUTONOMOUS_TURN.try_with(|k| *k).ok()
}

/// The loop guard mode a turn actually runs with. The resolved
/// setting stays the owner's word — except that an autonomous
/// turn under `shadow` is promoted to `active`: a bot working
/// unattended is exactly the case the guard's ladder exists for,
/// and nobody is watching its shadow logs. An explicit `off`
/// still wins over the promotion, and `active` stays `active`.
pub fn scoped_loop_guard_mode(
    resolved: crate::harness::loop_guard::LoopGuardMode,
    autonomous: bool,
) -> crate::harness::loop_guard::LoopGuardMode {
    use crate::harness::loop_guard::LoopGuardMode;
    match (autonomous, resolved) {
        (true, LoopGuardMode::Shadow) => LoopGuardMode::Active,
        _ => resolved,
    }
}

pub struct WiredHarness {
    make_client: Arc<
        dyn Fn() -> Result<ActiveClient, providers::ProviderError> + Send + Sync,
    >,
    /// Optional factory for per-bot provider overrides:
    /// `(provider_id, model_override) -> client`.
    make_client_for: Option<
        Arc<
            dyn Fn(&str, Option<&str>) -> Result<ActiveClient, providers::ProviderError>
                + Send
                + Sync,
        >,
    >,
    model: String,
    registry: Arc<tools::ToolRegistry>,
    max_turns: usize,
    /// Session retention for deferred tool loading (ToolDeck):
    /// tool names a conversation's earlier turns discovered via
    /// `search_tools`, keyed by session id. Loops are built fresh
    /// per turn, so this store is the only place a discovery can
    /// outlive its turn: `run_react_turn` seeds the new loop's deck
    /// from here and harvests the loop's discoveries back at turn
    /// end. Retention is a cache, not state — see
    /// [`WiredHarness::record_discovered_tools`] for the bounds.
    discovered_tools: Mutex<HashMap<String, Vec<String>>>,
}

/// Bounds for the per-session discovered-tool retention store on
/// [`WiredHarness`] (see `record_discovered_tools`).
const MAX_RETAINED_TOOLS_PER_SESSION: usize = 8;
const MAX_RETAINED_SESSIONS: usize = 1024;

/// Effective ReAct turn cap for a turn, scaled by the provider's
/// configured reasoning effort.
///
/// Higher effort means the model is expected to do deeper, longer
/// work, so it gets a higher turn floor: Low → 6, Medium → 10,
/// High → 16. With no effort configured (`None`), the base cap is
/// used unchanged. The result is `max(base, effort_cap)`, so an
/// explicit [`WiredHarness::with_max_turns`] override always stays
/// a floor and is never lowered by the effort setting.
pub(crate) fn effective_max_turns(base: usize, effort: Option<providers::EffortLevel>) -> usize {
    let effort_cap = match effort {
        Some(providers::EffortLevel::Low) => 6,
        Some(providers::EffortLevel::Medium) => 10,
        Some(providers::EffortLevel::High) => 16,
        None => return base,
    };
    base.max(effort_cap)
}

impl WiredHarness {
    pub fn new(
        make_client: Arc<
            dyn Fn() -> Result<ActiveClient, providers::ProviderError> + Send + Sync,
        >,
        model: impl Into<String>,
        registry: Arc<tools::ToolRegistry>,
    ) -> Self {
        Self {
            make_client,
            make_client_for: None,
            model: model.into(),
            registry,
            max_turns: 6,
            discovered_tools: Mutex::new(HashMap::new()),
        }
    }

    /// Tool names earlier turns of this session discovered (the
    /// seed for a new loop's deck). Empty for a fresh session.
    fn discovered_for_session(&self, session_id: &str) -> Vec<String> {
        self.discovered_tools
            .lock()
            .unwrap()
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Merge a finished turn's discoveries into the session store.
    ///
    /// Retention rule: the union of a session's discoveries, in
    /// first-discovery order, kept for the life of the process.
    /// Two bounds keep the cache honest: at most
    /// [`MAX_RETAINED_TOOLS_PER_SESSION`] names per session (the
    /// oldest discoveries are evicted first — a session that keeps
    /// discovering new tools re-discovers cheaply), and when the
    /// store grows past [`MAX_RETAINED_SESSIONS`] sessions it is
    /// cleared wholesale rather than LRU-tracked. Neither bound can
    /// widen a bot's reach: the deck's seed step filters names
    /// against the loop's own scoped list.
    fn record_discovered_tools(&self, session_id: &str, names: &[String]) {
        if names.is_empty() {
            return;
        }
        let mut store = self.discovered_tools.lock().unwrap();
        if store.len() > MAX_RETAINED_SESSIONS && !store.contains_key(session_id) {
            store.clear();
        }
        let entry = store.entry(session_id.to_string()).or_default();
        for name in names {
            if !entry.contains(name) {
                entry.push(name.clone());
            }
        }
        if entry.len() > MAX_RETAINED_TOOLS_PER_SESSION {
            let excess = entry.len() - MAX_RETAINED_TOOLS_PER_SESSION;
            entry.drain(..excess);
        }
    }

    /// Override the ReAct turn cap (default 6, mirroring the Python loop).
    pub fn with_max_turns(mut self, max_turns: usize) -> Self {
        self.max_turns = max_turns.max(1);
        self
    }

    /// Run one turn and map the harness result onto the server's contract.
    /// Fast path for simple chitchat: a single direct LLM call, no ReAct
    /// loop, no tools. This is what makes "chào em" reply in ~1s instead
    /// of 5s+ through the full agent loop.
    ///
    /// Returns the turn result plus the usage the provider reported for
    /// the call (`None` when it reported none — e.g. a legacy
    /// `{"done":true}` stream end). The caller writes it to the usage
    /// ledger exactly like an agent turn; nothing is recorded for the
    /// `None` case, so a fast-path turn never fabricates token counts.
    async fn run_chitchat_turn(
        &self,
        adapter: &ProviderLlmAdapter,
        req: &sstate::TurnRequest,
    ) -> Result<(sstate::TurnResult, Option<htypes::Usage>), sstate::TurnError> {
        use htypes::Message;
        let mut messages = Vec::new();
        if let Some(sys) = &req.system_prompt {
            let mut m = Message::system(sys.clone());
            // Same prompt-cache boundary the ReAct path marks: the
            // composed prompt's stable region ends at
            // `tool_index_at` (the fast path seats no deck index).
            m.cache_boundary = req.tool_index_at;
            messages.push(m);
        }
        messages.push(Message::system(CHITCHAT_HONESTY_RULE.to_string()));
        // The prompt already contains recent history (history_block).
        let mut opening = Message::user(req.prompt.clone());
        opening.images = req.images.clone();
        messages.push(opening);
        // True token streaming through the same path the agent loop
        // uses: tokens (and reasoning) flow to the UI as TurnPhase
        // events on the request's progress channel.
        use crate::harness::types::LlmClient as _;
        let resp = match crate::harness::cancel::await_cancellable(
            adapter.stream_with_tools(&messages, &[], req.progress.as_ref()),
        )
        .await
        {
            Some(r) => r.map_err(|e| match e {
                htypes::AgentError::Llm(le) => sstate::TurnError::FailedWithLlm {
                    msg: format!("chitchat turn failed: LLM call failed: {le}"),
                    err: le,
                },
                other => sstate::TurnError::Failed(format!("chitchat turn failed: {other}")),
            })?,
            None => {
                // Stopped mid-generation: no reply text, flagged in
                // errors so the route/UI can settle as "stopped"
                // instead of showing an empty answer.
                let mut errors = Map::new();
                errors.insert(
                    "cancelled".to_string(),
                    serde_json::Value::String("cancelled".to_string()),
                );
                return Ok((
                    sstate::TurnResult {
                        reply: String::new(),
                        strategy: "chitchat".to_string(),
                        errors,
                    },
                    None,
                ));
            }
        };
        Ok((
            sstate::TurnResult {
                reply: resp.content.trim().to_string(),
                strategy: "chitchat".to_string(),
                errors: Map::new(),
            },
            resp.usage,
        ))
    }

    /// Set the per-bot provider factory. Called once at startup.
    pub fn with_client_for(
        mut self,
        f: Arc<
            dyn Fn(&str, Option<&str>) -> Result<ActiveClient, providers::ProviderError>
                + Send
                + Sync,
        >,
    ) -> Self {
        self.make_client_for = Some(f);
        self
    }

    async fn run_react_turn(
        &self,
        mut req: sstate::TurnRequest,
    ) -> Result<sstate::TurnResult, sstate::TurnError> {
        // Live computer state: append the "right now" addendum to
        // the turn's system prompt before the chitchat/ReAct split,
        // so BOTH paths see it. This seam is async and runs once per
        // turn with `req.bot_id` in hand — `resolve_bot_context`
        // (sync, ~10 call sites) can only contribute disk truth.
        // The panel drives the host desktop, not the bot's Chromium profile.
        let owner_input = tools::retrieval::OWNER_INPUT.try_with(|input| {
            req.prompt.ends_with(input).then(|| input.clone())
        }).ok().flatten();
        let sky_input = owner_input.as_deref().and_then(|s| s.strip_prefix("[Skydive session]"));
        let skydive = if sky_input.is_some() {
            crate::tools::desktop::skydive_teach_for(req.bot_id.as_deref())
        } else {
            None
        };
        let computer_signal = skydive.is_none() && enrich_with_computer_state(&mut req).await;
        // Per-bot provider/model override: this bot calls its own provider.
        let active = match (&req.provider_override, &self.make_client_for) {
            (Some(ov), Some(factory)) => factory(&ov.provider_id, ov.model.as_deref())
                .map_err(|e| {
                    sstate::TurnError::Failed(format!(
                        "bot provider '{}' unavailable: {e}",
                        ov.provider_id
                    ))
                })?,
            _ => (self.make_client)().map_err(|e| {
                sstate::TurnError::Failed(format!("LLM provider unavailable: {e}"))
            })?,
        };
        // Model resolution:
        // - Per-bot override: use the bot's provider model (stored in
        //   ActiveClient by client_from_provider_entry).
        // - Global: the factory re-reads the provider config on every
        //   turn, so the SAVED model wins — a provider/model switch in
        //   Settings takes effect on the next turn, no restart. The
        //   construction-time model is only a fallback for factories
        //   that report no model, then the client's own default.
        let has_override = req.provider_override.is_some();
        let model = resolve_turn_model(
            has_override,
            &active.model,
            &self.model,
            active.client.default_model(),
        );
        let provider_id = active.provider_id.clone();
        let adapter = ProviderLlmAdapter::new(active.client, model.clone())
            .with_effort(active.effort)
            // Prompt-cache routing key: every turn of one bot shares
            // the same long stable prefix, so a per-bot key routes
            // them to the same provider cache (see
            // `ChatRequest::cache_key`). The bot-less main chat gets
            // its own key — its prefix is the shared base prompt.
            .with_cache_key(Some(match req.bot_id.as_deref() {
                Some(b) if skydive.is_some() => format!("dias-skydive-{b}"),
                Some(b) if !b.is_empty() => format!("dias-bot-{b}"),
                _ => "dias-main".to_string(),
            }));
        // Fast path: simple chitchat skips the ReAct loop entirely.
        // There is NO manual mode any more (the Chat / Cowork
        // composer toggle was removed): the bot reads the
        // prompt and routes itself. Chitchat (is_chitchat) takes the
        // fast path; EVERYTHING else runs the agent loop with tools.
        // Two signals escalate even a chat-shaped prompt, because the
        // fast path has no tools and could only answer from stale
        // memory:
        // 1. a question that needs LIVE external data (today's
        //    trending repos, news, prices, weather, a URL to read);
        // 2. a prompt the research router scores Deep — explicit
        //    research/comparison intent in ANY supported language
        //    (classify_research_depth's markers are multilingual;
        //    before this exception existed, a French research request
        //    silently stayed on the tool-less fast path because
        //    needs_live_data's markers were Vietnamese/English only).
        let needs_live = needs_live_data(&req.prompt);
        let depth = classify_research_depth(&req.prompt);
        let wants_deep = depth == ResearchDepth::Deep;
        // `req.force_agent`: the caller pinned this turn to the agent
        // path (Primary Bot turns, §10.2-S4 — the primary must always
        // be able to call `dm_bot`, and the fast path has no tools).
        let force_agent = needs_live || wants_deep || req.force_agent;
        let quick = !force_agent && is_chitchat(&req.prompt);
        // Classify before retrieval: document text must not route tools or change the cache prefix.
        let system_prompt = if quick { None } else { react_system_prompt(&req) };
        let query = sky_input.and_then(|s| s.split_once("\n\nInstruction: ").map(|(_, q)| q))
            .or(owner_input.as_deref());
        let mut evidence = String::new();
        if let (Some(input), Some(q)) = (&owner_input, query.filter(|_| req.tools.allows("search_knowledge"))) {
            evidence = tools::knowledge::owner_evidence(q).await;
            req.prompt.insert_str(req.prompt.len() - input.len(), &evidence);
        }
        if quick {
            let (mut result, usage) = self.run_chitchat_turn(&adapter, &req).await?;
            if let Some(q) = query {
                tools::retrieval::flag_gaps(&mut result.reply, q, &evidence, &[], false);
            }
            // Persistent usage/cost ledger: the fast path records with
            // the same call as the ReAct path below — one record per
            // turn, built from the provider-reported usage of the single
            // direct call — so chitchat turns stop consuming tokens
            // invisibly. Best-effort, like the agent path. When the
            // provider reported no usage, nothing is recorded (never
            // fabricated zeros); `record_usage` also skips a 0/0 report.
            if let Some(usage) = usage {
                crate::server::usage::record_usage(
                    &provider_id,
                    &model,
                    usage.input_tokens,
                    usage.output_tokens,
                    usage.cache_read_tokens,
                    usage.cache_write_tokens,
                    req.bot_id.as_deref(),
                    Some(&req.session_id),
                );
            }
            return Ok(result);
        }
        let llm: Arc<dyn htypes::LlmClient> = Arc::new(adapter);
        // Search routing (classify_research_depth, computed above):
        // a quick-lookup turn physically loses the deep_research
        // tool — in its schemas AND at the executor — so a one-fact
        // question can never inflate into a minute-long research run,
        // whatever the model prefers.
        let blocked: Vec<String> = if depth == ResearchDepth::Quick
            && !matches!(req.tools, sstate::BotTools::Allow(_))
        {
            vec!["deep_research".to_string()]
        } else {
            Vec::new()
        };
        let executor: Arc<dyn htypes::ToolExecutor> = Arc::new(
            RegistryToolExecutor::new(self.registry.clone()).with_blocked(blocked),
        );

        // P2: a long-run executor may have installed a per-turn
        // budget override around this turn; absent one, the
        // configuration is exactly the historical default.
        let turn_budget = TURN_BUDGET.try_with(|b| *b).unwrap_or_default();
        // Scoped repeat guard: a turn an autonomous engine opened
        // (Goal Runner continuation, long run) enforces the loop
        // guard even when the owner's setting is shadow — see
        // `scoped_loop_guard_mode`. Ordinary turns are untouched.
        let autonomous = autonomous_turn_kind().is_some();
        let config = HarnessConfig {
            max_turns: turn_budget
                .max_turns
                .unwrap_or_else(|| effective_max_turns(self.max_turns, active.effort)),
            // Loop guard mode (DESIGN §9.5): read from the
            // persisted setting each turn, with the
            // `DIAS_LOOP_GUARD` env var overriding — graduating
            // shadow → active is a settings flip, not a rebuild.
            loop_guard_mode: scoped_loop_guard_mode(
                crate::harness::loop_guard::resolve_loop_guard_mode(),
                autonomous,
            ),
            // Loop guard learning (P4, DESIGN §Lớp 3): production
            // turns learn into `$DIAS_HOME/loop_guard/stats.json`.
            loop_guard_store: Some(crate::server::state::dias_home_dir()),
            session_id: req.session_id.clone(),
            system_prompt,
            tool_index_at: req.tool_index_at,
            progress: req.progress.clone(),
            initial_images: req.images.clone(),
            watchdog: turn_budget
                .watchdog_total_secs
                .map(|secs| {
                    crate::harness::watchdog::WatchdogBounds::new(
                        crate::harness::watchdog::DEFAULT_NO_PROGRESS_SECS,
                        secs,
                    )
                })
                .unwrap_or_default(),
            ..HarnessConfig::default()
        };

        let effective_tools = gate_research_tools(&req.tools, depth);
        let schemas = match skydive {
            Some(teach) => skydive_schemas(&self.registry, &effective_tools, teach),
            None => schemas_for_registry(&self.registry, &effective_tools),
        };
        // Only pre-load the browser suite when discovery is unavailable.
        let preload_browser = computer_signal
            && !schemas.iter().any(|s| s.name == crate::tools::discovery::TOOL_NAME);
        // Permission broker: brokered tool classes need the user's
        // sanction (floor / exact grants / parked card) — see
        // server::approvals. The policy is built per turn with the
        // identity this layer already holds (bot + session), which
        // is how the broker keys grants, pendings and consent.
        // Turn watchdog park oracle (BITE 1): the broker's live
        // pendings are the ground truth for "this turn is parked on
        // an approval" — the same source the ticket pump reconciles
        // blocked tickets against. While this session has a live
        // pending, the watchdog freezes its clocks.
        let park_session = req.session_id.clone();
        let park_session_for_plan = req.session_id.clone();
        let park_bot = req.bot_id.clone();
        #[cfg(windows)]
        let direct = skydive == Some(false) && !autonomous && req.images.is_empty()
            && schemas.iter().any(|s| s.name == "desktop_windows")
            && req.bot_id.as_deref().is_some_and(|id| tools::session_scope::is_owner_direct(
                id, Some(&req.session_id), tools::session_scope::context_dm_depth(),
            ));
        let mut react_loop = ReActLoop::new(llm, executor, config, schemas)
            .with_policy(Arc::new(
                crate::server::approvals::ApprovalGatePolicy::for_turn_scoped(
                    req.bot_id.clone(),
                    req.session_id.clone(),
                    autonomous,
                ),
            ))
            .with_park_check(Arc::new(move || {
                // Broker parks freeze the watchdog — and so do
                // plan-approval parks (P3): both are owner waits,
                // not stalls. A synchronous bot-to-bot DM wait is
                // the third bounded wait: the recipient's turn is
                // leashed and the exchange resolves visibly, so a
                // bot blocked on a teammate's reply is waiting, not
                // wedged (groups::dm DM-wait registry). The fourth
                // is the challenge-help wait (CAPTCHA Direction 1):
                // a fetch parked while the owner clears a human
                // check in the bot's live browser view is an owner
                // wait with the same 900s bound, not a stall
                // (tools::challenge_help wait registry).
                crate::server::approvals::pending_session_ids()
                    .iter()
                    .any(|s| s == &park_session)
                    || crate::server::plan_gate::has_pending_for_session(
                        &park_session_for_plan,
                    )
                    || park_bot
                        .as_deref()
                        .is_some_and(|b| crate::groups::dm::is_waiting_on_dm(b))
                    || park_bot.as_deref().is_some_and(|b| {
                        crate::tools::challenge_help::is_waiting_on_challenge_help(b)
                    })
            }));
        // Deferred tool loading (ToolDeck) session retention: seed
        // the deck with what earlier turns of this conversation
        // discovered recently, avoiding repeated searches.
        // Seeding can never widen reach — the deck filters the seed
        // against this turn's scoped schema list.
        if skydive.is_none() {
            react_loop.seed_discovered_tools(&turn_seed_names(
                self.discovered_for_session(&req.session_id),
                preload_browser,
            ));
        }
        #[cfg(windows)]
        let _badge = (skydive == Some(false)).then(tools::desktop::win::show_badge);
        let run = async {
            #[cfg(windows)]
            if direct {
                if let Some((names, vi)) = tools::desktop::win::quick_apps(sky_input.unwrap_or_default()).await {
                    if !crate::harness::cancel::is_cancelled() {
                        if let Some(tx) = &req.progress {
                            let _ = tx.send(htypes::TurnPhase::with_detail("tool_call", "desktop_windows · open"));
                        }
                        let step = react_loop.run_single_tool("", htypes::ToolCall {
                            id: uuid::Uuid::new_v4().to_string(), name: "desktop_windows".into(),
                            arguments: serde_json::json!({"action":"open", "apps":names}), thought_signature: None,
                        }).await;
                        let result = step.observation.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or_default();
                        let cancelled = crate::harness::cancel::is_cancelled();
                        let success = !cancelled && result["ok"] == true;
                        let answer = if cancelled { String::new() } else if success {
                            format!("{}: {}.", if vi { "Đã mở" } else { "Opened" }, names.join(", "))
                        } else {
                            let rows = result["apps"].as_array().map(|a| a.iter().map(|v| {
                                format!("{} {}", if v["status"] == "visible" { "✓" } else { "?" }, v["name"].as_str().unwrap_or_default())
                            }).collect::<Vec<_>>().join(" · ")).unwrap_or_default();
                            format!("{} {}", if vi { "Chưa xác minh được tất cả ứng dụng." } else { "Could not verify all apps." }, rows)
                        };
                        return Ok(htypes::TurnResult {
                            success, final_answer: answer, steps: vec![step], input_tokens: 0, output_tokens: 0,
                            stop_reason: if cancelled { "cancelled" } else if success { "ok" } else { "unverified" }.into(),
                            error: None,
                        });
                    }
                }
            }
            react_loop.run_turn(&req.prompt).await
        };
        #[cfg(windows)]
        let outcome = {
            tokio::pin!(run);
            tokio::select! {
                result = &mut run => result,
                _ = crate::tools::desktop::watch_takeover(), if skydive == Some(false) => run.await,
            }
        };
        #[cfg(not(windows))]
        let outcome = run.await;
        // Harvest this turn's discoveries back into the session
        // store (best-effort cache; see record_discovered_tools).
        if skydive.is_none() {
            self.record_discovered_tools(&req.session_id, &react_loop.discovered_tool_names());
        }
        // Turn end: any broker request still parked for this turn
        // (e.g. inside a detached background subagent that outlived
        // the turn) resolves to Deny — a card never outlives its
        // turn (DESIGN §3).
        crate::server::approvals::deny_turn_pendings(
            req.bot_id.as_deref().unwrap_or("main"),
            &req.session_id,
        );
        // Same teardown for a parked plan (P3): a plan approval
        // never outlives its turn either.
        crate::server::plan_gate::expire_turn_pendings(
            req.bot_id.as_deref().unwrap_or("main"),
            &req.session_id,
        );
        // Persistent usage/cost ledger: one record per turn, even on
        // failure (partial turns still spent tokens). Best-effort — a
        // failed write never fails the turn.
        let ledger = react_loop.token_ledger();
        crate::server::usage::record_usage(
            &provider_id,
            &model,
            ledger.input_tokens,
            ledger.output_tokens,
            ledger.cache_read_tokens,
            ledger.cache_write_tokens,
            req.bot_id.as_deref(),
            Some(&req.session_id),
        );
        // Evidence digest: the first programmatic consumer of the
        // turn's recorded trajectory. Computed from the steps the loop
        // actually recorded (plus the session's plan progress at turn
        // end) and persisted per session, so later verification can
        // compare the turn's claims against what it did. Best-effort,
        // like the usage record above — and recorded on failure too:
        // a failed turn's partial work is still evidence.
        {
            let plan = crate::tools::plan::load_plan(&req.session_id).and_then(|p| {
                if p.steps.is_empty() {
                    None
                } else {
                    Some(crate::harness::trajectory::PlanDigest {
                        done: p
                            .steps
                            .iter()
                            .filter(|s| s.status == "done")
                            .count(),
                        total: p.steps.len(),
                    })
                }
            });
            let (success, stop_reason) = match &outcome {
                Ok(turn) => (turn.success, turn.stop_reason.as_str()),
                Err(_) => (false, "error"),
            };
            let mut digest = react_loop
                .trajectory()
                .digest(plan, success, stop_reason);
            // IDEA 1 trace: stamp the ticket this turn executed
            // for, resolved by session through the installed ticket
            // store. Direct-chat turns resolve to None and the
            // digest serializes exactly as before (field absent).
            digest.ticket_id =
                crate::server::tickets::ticket_id_for_session(&digest.session_id);
            // Parallel-chat trace: stamp the TurnPool identity of
            // the turn that produced this digest, when the turn ran
            // under a turn-meta scope (`/api/chat` P1). Other
            // surfaces leave both fields absent, exactly as before.
            if let Some(meta) = crate::server::turn_pool::current_turn_meta() {
                digest.turn_id = Some(meta.turn_id);
                digest.seq = Some(meta.seq);
            }
            crate::server::digests::record_turn_digest(&digest);
            // Learning loop (L2): a tool that failed and later
            // succeeded in this same turn drafts a failure_fix
            // lesson for the bot. Drafts are NOT injectable until
            // the owner approves them in the Learnings queue.
            // Best-effort, like the digest itself — drafting never
            // fails the turn, and the secret shield inside
            // add_lesson refuses anything carrying a tracked secret.
            if let Some(bot_id) = req.bot_id.as_deref().filter(|b| !b.is_empty()) {
                if crate::tools::lessons::learning_enabled(bot_id) {
                    let steps: Vec<(String, Option<String>)> = react_loop
                        .trajectory()
                        .steps()
                        .iter()
                        .filter_map(|s| {
                            s.action_tool
                                .clone()
                                .map(|t| (t, s.observation.clone()))
                        })
                        .collect();
                    for draft in crate::tools::lessons::failure_fix_drafts(&req.session_id, &steps) {
                        let _ = crate::tools::lessons::add_lesson(bot_id, &draft);
                    }
                }
            }
        }
        match outcome {
            Ok(mut turn) => {
                if let Some(q) = query.filter(|_| turn.success) {
                    tools::retrieval::flag_gaps(&mut turn.final_answer, q, &evidence, &turn.steps, needs_live_data(q));
                }
                let mut errors = Map::new();
                if turn.stop_reason == "cancelled" {
                    errors.insert(
                        "cancelled".to_string(),
                        serde_json::Value::String("cancelled".to_string()),
                    );
                }
                // Watchdog cut (BITE 1): the reply IS the visible
                // cut notice; the errors map carries the stop reason
                // so ticket-born callers (cron, channel runner) can
                // stamp the outcome on their records.
                if turn.stop_reason.starts_with("watchdog") {
                    errors.insert(
                        "watchdog".to_string(),
                        serde_json::Value::String(turn.stop_reason.clone()),
                    );
                }
                // Unsuccessful turn (bug hunt 2026-11-05, Bug B):
                // the loop flagged the turn unsuccessful (truthful
                // abort: early_exit / budget_exhausted / max_turns
                // without a synthesized answer). The digest already
                // records `success: false`, but the outcome itself
                // dropped the flag — cron recorded such a routine
                // turn as Ok/done (fake success). Stamp the stop
                // reason so ticket-born callers record the truth.
                if !turn.success {
                    errors.insert(
                        "unsuccessful".to_string(),
                        serde_json::Value::String(turn.stop_reason.clone()),
                    );
                }
                Ok(sstate::TurnResult {
                    reply: turn.final_answer,
                    strategy: "react".to_string(),
                    errors,
                })
            }
            Err(e) => Err(match e {
                htypes::AgentError::Llm(le) => sstate::TurnError::FailedWithLlm {
                    msg: format!("LLM call failed: {le}"),
                    err: le,
                },
                other => sstate::TurnError::Failed(other.to_string()),
            }),
        }
    }
}

impl sstate::Harness for WiredHarness {
    /// Dynamic: the factory re-reads the provider config (file, env, or
    /// wherever the app layer keeps it) on every turn, so a provider
    /// saved after startup flips this to `true` without a restart.
    /// `false` when no provider is configured or the saved config cannot
    /// build a client — the route answers 503 before taking the turn lock.
    fn is_configured(&self) -> bool {
        (self.make_client)().is_ok()
    }

    fn model_name(&self) -> Option<String> {
        // Report the model turns will actually use: the factory re-reads
        // the provider config on every call, so a model saved after
        // startup is what counts (mirrors `resolve_turn_model`). The
        // startup snapshot and the client's static default are only
        // fallbacks. `None` (→ "unconfigured") when no provider is
        // configured at all.
        if let Ok(active) = (self.make_client)() {
            if !active.model.trim().is_empty() {
                return Some(active.model.clone());
            }
            if !self.model.is_empty() {
                return Some(self.model.clone());
            }
            let d = active.client.default_model().to_string();
            if !d.is_empty() {
                return Some(d);
            }
        }
        if !self.model.is_empty() {
            return Some(self.model.clone());
        }
        None
    }

    fn run_turn(&self, req: sstate::TurnRequest) -> sstate::BoxFuture<'_, Result<sstate::TurnResult, sstate::TurnError>> {
        Box::pin(async move {
            // Every turn runs inside a plan context so the update_plan
            // tool knows which session its plan belongs to and where
            // to stream it.
            let ctx = crate::tools::plan::PlanContext {
                session_id: req.session_id.clone(),
                progress: req.progress.clone(),
            };
            // The deep_research tool plans and digests with the turn's
            // own provider/model: hand it a factory that rebuilds that
            // client on demand (same task-local pattern as the plan
            // context), honoring this turn's per-bot override.
            let research_factory = research_llm_factory(self, &req);
            let turn = crate::tools::plan::PLAN_CONTEXT.scope(ctx, self.run_react_turn(req));
            crate::tools::research::RESEARCH_LLM
                .scope(research_factory, turn)
                .await
        })
    }
}

/// Build the `deep_research` tool's LLM factory for one turn. The
/// closure rebuilds the turn's client with the same resolution rules
/// as `run_react_turn` — per-bot override wins, the saved model wins
/// over the startup snapshot — so research runs on the user's real
/// provider, never on a stale or default one.
fn research_llm_factory(
    harness: &WiredHarness,
    req: &sstate::TurnRequest,
) -> Arc<crate::tools::research::ResearchLlmFactory> {
    let make_client = harness.make_client.clone();
    let make_client_for = harness.make_client_for.clone();
    let startup_model = harness.model.clone();
    let ov = req.provider_override.clone();
    Arc::new(move || {
        let active = match (&ov, &make_client_for) {
            (Some(o), Some(factory)) => factory(&o.provider_id, o.model.as_deref()).ok()?,
            _ => (make_client)().ok()?,
        };
        let model = resolve_turn_model(
            ov.is_some(),
            &active.model,
            &startup_model,
            active.client.default_model(),
        );
        let adapter = ProviderLlmAdapter::new(active.client, model).with_effort(active.effort);
        Some(Arc::new(adapter) as Arc<dyn htypes::LlmClient>)
    })
}

/// Layer the live computer addendum onto a turn's system prompt.
///
/// Gated twice so non-browser turns pay nothing: no bot id (the
/// user's main chat has no per-bot computer) or a tool shape that
/// clearly leaves the bot no browser tool → prompt untouched. The
/// probe itself never spawns the sidecar
/// ([`crate::tools::browser::BrowserManager::live_computer_addendum`]):
/// a dead sidecar means "computer off" at zero cost, and a failed
/// or unparseable status means NO addendum — unknown state is
/// never invented.
async fn enrich_with_computer_state(req: &mut sstate::TurnRequest) -> bool {
    let Some(bot_id) = req.bot_id.as_deref().filter(|s| !s.trim().is_empty()) else {
        return false;
    };
    if !crate::tools::browser::bot_tools_allow_any_browser(&req.tools) {
        return false;
    }
    let computer_signal = true;
    let Some(addendum) = crate::tools::browser::manager()
        .live_computer_addendum(bot_id)
        .await
    else {
        return computer_signal;
    };
    req.system_prompt = Some(match req.system_prompt.take() {
        Some(base) if !base.trim().is_empty() => format!("{base}\n\n{addendum}"),
        _ => addendum,
    });
    // WS-A turn-start pre-warm: while the model thinks, launch this
    // bot's browser context (warm tier) so a browser call later in
    // the turn skips the Chromium launch. Fire-and-forget and
    // self-gating (never spawns the sidecar, only bots with a saved
    // profile, idle-reaped as usual) — see
    // `BrowserManager::warm_up`. Runs AFTER the addendum above was
    // composed, so the prompt's "right now" line stays truthful
    // about the state at turn start.
    let warm_bot_id = bot_id.to_string();
    tokio::spawn(async move {
        crate::tools::browser::manager().warm_up(&warm_bot_id).await;
    });
    computer_signal
}
