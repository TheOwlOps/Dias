//! Agent execution harness: the think → act → observe machinery.
//!
//! Submodules mirror the Python sources they were ported from:
//!
//! | module | Python source |
//! |---|---|
//! | [`react`] | `agent/src/loop/react.py`, `tool_selector.py`, `smart_turns.py` |
//! | [`trajectory`] | `agent/src/loop/trajectory.py` |
//! | [`types`] | shared data types + the `LlmClient` / `ToolExecutor` seams |
//!
//! (A planner/DAG/reasoning layer ported from the Python
//! `orchestration/` + `reasoning/` packages was removed on
//! 2026-10-21: it was never wired into the runtime — every turn has
//! always run through [`react`] via the wiring layer.)

pub mod cancel;
pub mod council;
pub mod loop_guard;
/// The loop guard's fixed verification battery (DESIGN §Lớp 4):
/// scripted-engine scenarios that gate every threshold / prior /
/// learning change. Test-only; see the file's header for how to
/// run it.
#[cfg(test)]
mod loop_guard_battery_tests;
pub mod react;
pub mod subagent;
pub mod trajectory;
pub mod types;
pub mod watchdog;

pub use types::{AgentError, LlmClient, Message, ToolCall, ToolExecutor, ToolResult, TurnPhase, TurnResult};

/// Top-level knobs for every harness component.
///
/// Mirrors the constructor arguments of the Python `ReActLoop`
/// (`max_turns`, `token_budget`, `parallel_tools`, `smart_exit`,
/// `system_prompt`, `channel`, `session_id`).
#[derive(Debug, Clone)]
pub struct HarnessConfig {
    /// Hard cap on model/tool iterations per turn (Python default: 6;
    /// coding tasks bump it to 10 — set explicitly by the caller).
    pub max_turns: usize,
    /// Optional spend ceiling for one turn, counted the loop's way
    /// (fixed presentation counted once, then per-step input beyond
    /// that prefix plus all output — see `react::ReActLoop`).
    /// `None` means unbounded.
    pub token_budget: Option<u64>,
    /// Run one assistant turn's tool calls concurrently (`tokio::JoinSet`)
    /// instead of one at a time. Recording into the trajectory stays
    /// strictly sequential in the original tool-call order either way.
    pub parallel_tools: bool,
    /// Enable the [`react::TurnController`] smart early-exit
    /// (repeated calls / empty observations / repeated errors).
    pub smart_exit: bool,
    /// Anti-loop guard mode ([`loop_guard`]): per-call, cross-step
    /// loop detection with an escalation ladder. The wiring layer
    /// resolves this from the persisted setting + the
    /// `BOOM_LOOP_GUARD` env override (DESIGN §9.5); the bare
    /// default is `shadow` — detect and log, never intervene.
    /// `active` (P3) enforces the ladder — NOTE injected, REFUSE
    /// blocks at dispatch, STOP ends the turn — but is only ever
    /// reached through the persisted setting / env override, never
    /// as a compiled default. Independent of `smart_exit`: in
    /// shadow the `TurnController` keeps stopping authority.
    pub loop_guard_mode: loop_guard::LoopGuardMode,
    /// Home directory of the loop guard's learning store (P4,
    /// DESIGN §Lớp 3): when set, the guard loads per-(bot, tool,
    /// surface) baselines from `<home>/loop_guard/stats.json`
    /// and learns from clearly-ended turns. The wiring layer
    /// sets this to `$BOOM_HOME`; the bare default is `None`
    /// (learning off, thresholds are pure priors), which is how
    /// tests and the fixed battery scenarios run hermetically.
    pub loop_guard_store: Option<std::path::PathBuf>,
    /// Fixed role prompt; replaces any environment-built system prompt.
    pub system_prompt: Option<String>,
    /// Byte offset in `system_prompt` where its stable region ends:
    /// the ReAct loop seats the ToolDeck index there (inside the
    /// cross-turn cached prefix) instead of appending it after the
    /// prompt's volatile tail. `None` → append at the end, the
    /// historical seating. Only composers that know their prompt's
    /// layout set this (see `compose_system_prompt` in the server).
    pub tool_index_at: Option<usize>,
    /// Platform channel the tone is tuned for (e.g. `"tui"`, `"telegram"`).
    pub channel: String,
    /// Session this harness instance is serving.
    pub session_id: String,
    /// Optional sink for real-time turn progress. When set, the ReAct loop
    /// emits a [`TurnPhase`] for every step that actually runs (LLM
    /// reasoning, each tool call, final writing). `None` → the turn runs
    /// silently (non-streaming routes).
    pub progress: Option<tokio::sync::mpsc::UnboundedSender<TurnPhase>>,
    /// Images attached to the turn's opening user message (vision
    /// input). Empty for text-only turns.
    pub initial_images: Vec<crate::harness::types::MessageImage>,
    /// Turn watchdog bounds (BITE 1, [`watchdog`]): the
    /// no-progress window and the total wall-clock cap the ReAct
    /// loop races its long awaits against. Defaults are the
    /// production bounds; tests shrink them.
    pub watchdog: watchdog::WatchdogBounds,
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            max_turns: 6,
            token_budget: None,
            parallel_tools: true,
            smart_exit: true,
            loop_guard_mode: loop_guard::LoopGuardMode::Shadow,
            loop_guard_store: None,
            system_prompt: None,
            tool_index_at: None,
            channel: "tui".to_string(),
            session_id: "default".to_string(),
            progress: None,
            initial_images: Vec::new(),
            watchdog: watchdog::WatchdogBounds::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_matches_python_defaults() {
        let cfg = HarnessConfig::default();
        assert_eq!(cfg.max_turns, 6);
        assert_eq!(cfg.token_budget, None);
        assert!(cfg.parallel_tools);
        assert!(cfg.smart_exit);
        assert_eq!(cfg.loop_guard_mode, loop_guard::LoopGuardMode::Shadow);
        assert_eq!(cfg.channel, "tui");
        assert_eq!(cfg.session_id, "default");
    }
}
