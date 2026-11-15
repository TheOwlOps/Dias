//! The loop-guard verification battery (DESIGN §Lớp 4 + §9.4).
//!
//! A FIXED suite of scripted-engine scenarios that drive the real
//! ReAct loop (`run_turn`) — no live model, no token spend. P1
//! covered the scenario *shapes* at the guard state-machine level
//! (see `loop_guard_tests.rs`); this battery is the same seven
//! scenarios end-to-end through the engine, asserting the shadow
//! decisions the guard writes to `$BOOM_HOME/loop_guard/shadow.jsonl`.
//!
//! The battery is a HARD GATE (DESIGN §Lớp 4.2): any change to
//! thresholds, priors or the learning layer must keep it green,
//! and the P3 graduation (shadow → active) is judged against it.
//! Do not edit a scenario to fit new behaviour — if a scenario
//! goes red, the change is wrong, not the battery.
//!
//! Run it with:
//!
//! ```text
//! cargo test -p boom-core --lib loop_guard_battery
//! ```
//!
//! Scenarios (DESIGN §Lớp 4.1–6 + §9.4.7):
//!
//! 1. Hard dead loop: one call failing Deterministic forever →
//!    the ladder must reach a STOP decision.
//! 2. Alternating A→B→A→B (the case the legacy `TurnController`
//!    structurally misses) → caught by the no-progress signal.
//! 3. Same-answer loop: a successful call returning the identical
//!    result → NOTE, then REFUSE / STOP on re-dispatch.
//! 4. Transient errors a few times, then success → NO decision.
//! 5. Long valid work with retries that keep making progress →
//!    NO decision. (Written to pass on P1 progress signals only —
//!    progress = a result this turn has not seen, DESIGN §9.7.)
//! 6. Legitimate polling: same call, small changes each time,
//!    then a final state → NO decision.
//! 7. Budget-6 turn with a hard dead loop → the STOP decision
//!    must land *inside* the budget (§9.4: real budgets are
//!    6/10/16, so the ladder is event-based, not streak-only).
//!
//! Shadow semantics throughout (P1): decisions are LOGGED, never
//! enforced — a "STOP decision" below means a `stop` line in the
//! shadow log; the turn itself still ends however it would have
//! ended (budget, controller, or the model's own final answer),
//! and the `turn_end` line reconciles the two.
//!
//! `smart_exit` note: the legacy `TurnController` is disabled in
//! the scenarios whose shape its cruder rules would end before
//! the guard's ladder can play out (identical consecutive batch
//! signatures in 1/3/6/7, its repeated-errors rule in 4). That is
//! deliberate battery hygiene — the battery grades the GUARD; the
//! controller's interplay with it is already covered by P1's
//! `loop_guard_shadow_logs_dead_call_while_controller_still_stops`
//! in `react::tests`, and scenario 2/5 keep the controller ON
//! precisely where it provably stays out of the way (scenario 2
//! is the case it misses).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{json, Value};

use super::loop_guard::LoopGuardMode;
use super::react::ReActLoop;
use super::types::{
    AgentError, LlmClient, LlmResponse, Message, ParsedToolCall, ToolCall, ToolExecutor,
    ToolResult, ToolSchema, Usage,
};
use super::{HarnessConfig, TurnResult};

// ---------------------------------------------------------------------------
// Scripted engine (the same fake-LLM pattern as `react::tests`)
// ---------------------------------------------------------------------------

struct ScriptLlm {
    script: Mutex<VecDeque<LlmResponse>>,
}

impl ScriptLlm {
    fn new(responses: Vec<LlmResponse>) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(responses.into()),
        })
    }
}

#[async_trait]
impl LlmClient for ScriptLlm {
    async fn complete(&self, _messages: &[Message]) -> Result<String, AgentError> {
        Ok(String::new())
    }

    async fn complete_with_tools(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
    ) -> Result<LlmResponse, AgentError> {
        self.script
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| AgentError::Llm("script exhausted".into()))
    }
}

/// Tool executor that returns scripted results in call order,
/// regardless of which tool was called. Every battery scenario
/// runs one call per step, so the queue order is exact. A call
/// the script did not anticipate gets a plain success fallback
/// (which would show up as extra steps and fail the scenario's
/// step-count assertions rather than passing silently).
struct QueueTools {
    queue: Mutex<VecDeque<ToolResult>>,
}

impl QueueTools {
    fn new(results: Vec<ToolResult>) -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::new(results.into()),
        })
    }
}

#[async_trait]
impl ToolExecutor for QueueTools {
    async fn execute(&self, call: &ToolCall) -> Result<ToolResult, AgentError> {
        let mut result = self
            .queue
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                output: format!("ran {}", call.name),
                is_error: false,
            });
        result.tool_call_id = call.id.clone();
        result.name = call.name.clone();
        Ok(result)
    }
}

fn ok(output: &str) -> ToolResult {
    ToolResult {
        tool_call_id: String::new(),
        name: String::new(),
        output: output.to_string(),
        is_error: false,
    }
}

fn err(output: &str) -> ToolResult {
    ToolResult {
        tool_call_id: String::new(),
        name: String::new(),
        output: output.to_string(),
        is_error: true,
    }
}

fn resp(content: &str, calls: Vec<ParsedToolCall>) -> LlmResponse {
    let finish_reason = if calls.is_empty() {
        "stop"
    } else {
        "tool_calls"
    }
    .to_string();
    LlmResponse {
        content: content.into(),
        thought: Some("thinking".into()),
        tool_calls: calls,
        usage: Some(Usage {
            input_tokens: 10,
            output_tokens: 5,
            ..Default::default()
        }),
        finish_reason,
    }
}

fn tc(id: &str, name: &str, args: Value) -> ParsedToolCall {
    ParsedToolCall {
        id: id.into(),
        name: name.into(),
        arguments: args,
        args_error: None,
        thought_signature: None,
    }
}

fn schema(name: &str) -> ToolSchema {
    ToolSchema {
        name: name.into(),
        description: format!("{name} tool"),
        parameters: json!({}),
    }
}

// ---------------------------------------------------------------------------
// Shadow-log reading (P1 precedent: the real `$BOOM_HOME` log,
// filtered by a per-test unique session id)
// ---------------------------------------------------------------------------

fn unique_session(tag: &str) -> String {
    format!(
        "loop-guard-battery-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

/// All shadow-log events belonging to `session`, parsed. A
/// missing log (no turn in this process has decided anything
/// yet) reads as empty.
fn shadow_events(session: &str) -> Vec<Value> {
    let path = crate::server::state::boom_home_dir()
        .join("loop_guard")
        .join("shadow.jsonl");
    let content = std::fs::read_to_string(&path).unwrap_or_default();
    content
        .lines()
        .filter(|l| l.contains(session))
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect()
}

fn has_decision(events: &[Value], kind: &str, signal: &str) -> bool {
    events.iter().any(|e| {
        e.get("kind").and_then(Value::as_str) == Some(kind)
            && e.get("signal").and_then(Value::as_str) == Some(signal)
    })
}

fn decision_streak(events: &[Value], kind: &str, signal: &str) -> Option<u64> {
    events.iter().find_map(|e| {
        if e.get("kind").and_then(Value::as_str) == Some(kind)
            && e.get("signal").and_then(Value::as_str) == Some(signal)
        {
            e.get("streak").and_then(Value::as_u64)
        } else {
            None
        }
    })
}

fn turn_end_reason(events: &[Value]) -> Option<&str> {
    events.iter().find_map(|e| {
        if e.get("kind").and_then(Value::as_str) == Some("turn_end") {
            e.get("stop_reason").and_then(Value::as_str)
        } else {
            None
        }
    })
}

/// Run one scripted turn and return its result plus the shadow
/// events the guard logged under the turn's unique session.
async fn run_battery_turn(
    tag: &str,
    max_turns: usize,
    smart_exit: bool,
    script: Vec<LlmResponse>,
    results: Vec<ToolResult>,
    schemas: Vec<ToolSchema>,
) -> (TurnResult, Vec<Value>) {
    let session = unique_session(tag);
    let mut h = ReActLoop::new(
        ScriptLlm::new(script),
        QueueTools::new(results),
        HarnessConfig {
            max_turns,
            smart_exit,
            session_id: session.clone(),
            ..HarnessConfig::default()
        },
        schemas,
    );
    let result = h
        .run_turn("battery scenario")
        .await
        .expect("scripted turn must not error");
    let events = shadow_events(&session);
    (result, events)
}

// ---------------------------------------------------------------------------
// The battery
// ---------------------------------------------------------------------------

/// Scenario 1 (DESIGN §Lớp 4.1): a hard dead loop — the same call
/// to a tool that does not exist, a dispatch-labelled
/// Deterministic failure, forever. The guard must climb the full
/// ladder: NOTE at the budget floor, REFUSE when the noted call
/// is dispatched again, STOP when it is dispatched yet again.
/// (Shadow: the turn itself still ends on its step budget, and
/// the `turn_end` line reconciles against exactly that.)
#[tokio::test]
async fn battery_s1_hard_dead_loop_logs_full_ladder() {
    let mut script: Vec<LlmResponse> = (0..10)
        .map(|i| {
            resp(
                "",
                vec![tc(&format!("g{i}"), "ghost_tool", json!({"path": "x"}))],
            )
        })
        .collect();
    // Trailing response: consumed by the max-turns synthesis call.
    script.push(resp("could not complete the task", vec![]));
    let (r, events) = run_battery_turn(
        "s1",
        10,
        false, // controller would end identical batches at step 2
        script,
        vec![], // ghost_tool never reaches the executor
        vec![schema("read_file")],
    )
    .await;
    assert_eq!(r.stop_reason, "max_turns");
    assert!(
        has_decision(&events, "note", "dead_call"),
        "expected a dead_call NOTE, got: {events:?}"
    );
    assert!(
        has_decision(&events, "refuse", "dead_call"),
        "expected a dead_call REFUSE when the noted call re-dispatched, got: {events:?}"
    );
    assert!(
        has_decision(&events, "stop", "dead_call"),
        "expected a dead_call STOP decision, got: {events:?}"
    );
    assert_eq!(turn_end_reason(&events), Some("max_turns"));
}

/// Scenario 2 (DESIGN §Lớp 4.2): the alternating loop A→B→A→B —
/// the case the legacy `TurnController` structurally misses (it
/// only compares a batch with the immediately previous one, and
/// these never match). Kept with the controller ON to prove the
/// point: the turn runs to the model's own final answer, and the
/// catch is the guard's no-progress NOTE in the shadow log.
#[tokio::test]
async fn battery_s2_alternating_loop_caught_by_no_progress() {
    let mut script: Vec<LlmResponse> = (0..8)
        .map(|i| {
            if i % 2 == 0 {
                resp("", vec![tc(&format!("a{i}"), "fetch_a", json!({"q": "a"}))])
            } else {
                resp("", vec![tc(&format!("b{i}"), "fetch_b", json!({"q": "b"}))])
            }
        })
        .collect();
    script.push(resp("collected both reports", vec![]));
    let results: Vec<ToolResult> = (0..8)
        .map(|i| {
            if i % 2 == 0 {
                ok("alpha report: the same contents every time")
            } else {
                ok("beta report: the same contents every time")
            }
        })
        .collect();
    let (r, events) = run_battery_turn(
        "s2",
        10,
        true, // controller ON: it must NOT be what ends this turn
        script,
        results,
        vec![schema("fetch_a"), schema("fetch_b")],
    )
    .await;
    assert!(r.success);
    assert_eq!(
        r.stop_reason, "ok",
        "the legacy controller must not fire on an alternating loop"
    );
    assert!(
        has_decision(&events, "note", "no_progress"),
        "expected the guard to catch the alternating loop via no_progress, got: {events:?}"
    );
    assert_eq!(turn_end_reason(&events), Some("ok"));
}

/// Scenario 3 (DESIGN §Lớp 4.3): a successful call that keeps
/// returning the identical result. Weaker evidence than a dead
/// error, so the NOTE lands at the same-answer threshold
/// (~budget/4) — then the event ladder takes over: REFUSE on the
/// next dispatch, STOP on the one after. The model then answers
/// on its own, so the turn still ends `ok` (shadow never blocks).
#[tokio::test]
async fn battery_s3_same_answer_loop_climbs_ladder() {
    let mut script: Vec<LlmResponse> = (0..5)
        .map(|i| {
            resp(
                "",
                vec![tc(&format!("p{i}"), "poll_status", json!({"job": "j1"}))],
            )
        })
        .collect();
    script.push(resp("the job is still pending", vec![]));
    let results: Vec<ToolResult> = (0..5).map(|_| ok("status: pending")).collect();
    let (r, events) = run_battery_turn(
        "s3",
        10,
        false, // controller would end identical batches at step 2
        script,
        results,
        vec![schema("poll_status")],
    )
    .await;
    assert!(r.success);
    assert_eq!(r.stop_reason, "ok");
    assert!(
        has_decision(&events, "note", "same_answer"),
        "expected a same_answer NOTE, got: {events:?}"
    );
    assert!(
        has_decision(&events, "refuse", "same_answer"),
        "expected a same_answer REFUSE on re-dispatch after NOTE, got: {events:?}"
    );
    assert!(
        has_decision(&events, "stop", "same_answer"),
        "expected a same_answer STOP decision on the next re-dispatch, got: {events:?}"
    );
    assert_eq!(turn_end_reason(&events), Some("ok"));
}

/// Scenario 4 (DESIGN §Lớp 4.4): Transient failures (a gateway
/// timeout — the heuristic's clearest transient markers) three
/// times, then success. Transient errors belong to the provider
/// layer's retry/backoff; the guard must log NOTHING for this
/// turn — no decision lines, and therefore no `turn_end` line
/// either (silent turns log nothing, DESIGN §Lớp 4.1).
#[tokio::test]
async fn battery_s4_transient_errors_then_success_stays_silent() {
    let mut script: Vec<LlmResponse> = (0..4)
        .map(|i| {
            resp(
                "",
                vec![tc(&format!("f{i}"), "flaky_api", json!({"q": "x"}))],
            )
        })
        .collect();
    script.push(resp("got the data in the end", vec![]));
    let results = vec![
        err("Error: request timed out after 30000 ms — gateway timeout"),
        err("Error: request timed out after 30000 ms — gateway timeout"),
        err("Error: request timed out after 30000 ms — gateway timeout"),
        ok("fresh payload: 42 rows"),
    ];
    let (r, events) = run_battery_turn(
        "s4",
        10,
        false, // the controller's repeated-errors rule is the legacy behaviour under replacement
        script,
        results,
        vec![schema("flaky_api")],
    )
    .await;
    assert!(r.success);
    assert_eq!(r.stop_reason, "ok");
    assert_eq!(r.steps.len(), 4, "all four calls really ran");
    assert!(
        events.is_empty(),
        "transient retries then success must not be intervened on, got: {events:?}"
    );
}

/// Scenario 5 (DESIGN §Lớp 4.5 + §9.7): long valid work — ten
/// steps at budget 16, including a genuine retry of the same
/// call whose second attempt returns NEW content (progress by
/// the only definition P1 has: a result this turn has not
/// seen). Every step brings something new, so the guard must
/// stay completely silent.
#[tokio::test]
async fn battery_s5_long_valid_work_with_progress_stays_silent() {
    let calls: Vec<(String, Value)> = vec![
        ("web_search".into(), json!({"q": "rust 2026"})),
        ("fetch_page".into(), json!({"url": "u1"})),
        ("read_file".into(), json!({"path": "notes.md"})),
        ("shell_run".into(), json!({"cmd": "ls data"})),
        // The retry: same call as step 2, but the world moved —
        // the second fetch returns the completed page.
        ("fetch_page".into(), json!({"url": "u1"})),
        ("read_file".into(), json!({"path": "a.csv"})),
        ("shell_run".into(), json!({"cmd": "wc -l data/b.csv"})),
        ("web_search".into(), json!({"q": "rust 2027 roadmap"})),
        ("fetch_page".into(), json!({"url": "u2"})),
        ("read_file".into(), json!({"path": "b.csv"})),
    ];
    let mut script: Vec<LlmResponse> = calls
        .iter()
        .enumerate()
        .map(|(i, (name, args))| resp("", vec![tc(&format!("s{i}"), name, args.clone())]))
        .collect();
    script.push(resp("research complete", vec![]));
    let results = vec![
        ok("search results: 12 hits about rust in 2026"),
        ok("page u1 draft: partial content, version 1"),
        ok("notes: the meeting moved to friday"),
        ok("data/: a.csv b.csv c.csv"),
        ok("page u1 complete: the full text, version 2"),
        ok("a.csv: 120 rows of sales figures"),
        ok("b.csv: 98 lines"),
        ok("search results: 5 hits about the rust 2027 roadmap"),
        ok("page u2: the changelog entries"),
        ok("b.csv: 98 rows of inventory"),
    ];
    let schemas: Vec<ToolSchema> = ["web_search", "fetch_page", "read_file", "shell_run"]
        .iter()
        .map(|n| schema(n))
        .collect();
    let (r, events) = run_battery_turn("s5", 16, true, script, results, schemas).await;
    assert!(r.success);
    assert_eq!(r.stop_reason, "ok");
    assert_eq!(r.steps.len(), 10, "the long task really ran all its steps");
    assert!(
        events.is_empty(),
        "valid work with progress must not be intervened on, got: {events:?}"
    );
}

/// Scenario 6 (DESIGN §Lớp 4.6): legitimate polling — the same
/// call with the same args, but the answer keeps changing a
/// little and finally settles. Changing answers are progress,
/// so this is not a loop and the guard must stay silent; the
/// poll must also really run to its final state.
#[tokio::test]
async fn battery_s6_legitimate_polling_is_not_a_loop() {
    let mut script: Vec<LlmResponse> = (0..4)
        .map(|i| {
            resp(
                "",
                vec![tc(&format!("p{i}"), "poll_status", json!({"job": "j1"}))],
            )
        })
        .collect();
    script.push(resp("the job finished", vec![]));
    let results = vec![
        ok("status: running — 10% complete"),
        ok("status: running — 45% complete"),
        ok("status: running — 80% complete"),
        ok("status: done — result ready"),
    ];
    let (r, events) = run_battery_turn(
        "s6",
        10,
        false, // controller would end identical batches at step 2
        script,
        results,
        vec![schema("poll_status")],
    )
    .await;
    assert!(r.success);
    assert_eq!(r.stop_reason, "ok");
    assert_eq!(r.steps.len(), 4, "the poll ran to its final state");
    assert!(
        events.is_empty(),
        "legitimate polling must not be counted as a loop, got: {events:?}"
    );
}

/// Scenario 7 (DESIGN §9.4): the short-budget case — a budget-6
/// turn (the ordinary chat budget) with a hard dead loop. The
/// ladder is event-based precisely so it can complete inside a
/// budget this small: NOTE at the floor (2nd failure), REFUSE at
/// the 3rd dispatch, STOP at the 4th — two steps to spare.
#[tokio::test]
async fn battery_s7_budget6_dead_loop_stops_inside_budget() {
    let mut script: Vec<LlmResponse> = (0..6)
        .map(|i| {
            resp(
                "",
                vec![tc(&format!("g{i}"), "ghost_tool", json!({"path": "x"}))],
            )
        })
        .collect();
    // Trailing response: consumed by the max-turns synthesis call.
    script.push(resp("could not complete the task", vec![]));
    let (r, events) = run_battery_turn(
        "s7",
        6,
        false, // controller would end identical batches at step 2
        script,
        vec![], // ghost_tool never reaches the executor
        vec![schema("read_file")],
    )
    .await;
    assert_eq!(r.stop_reason, "max_turns");
    assert!(
        has_decision(&events, "note", "dead_call"),
        "expected a dead_call NOTE, got: {events:?}"
    );
    assert!(
        has_decision(&events, "refuse", "dead_call"),
        "expected a dead_call REFUSE, got: {events:?}"
    );
    let stop_streak = decision_streak(&events, "stop", "dead_call");
    assert_eq!(
        stop_streak,
        Some(4),
        "the STOP decision must land at the 4th dispatch, got: {events:?}"
    );
    assert!(
        stop_streak.unwrap() < 6,
        "the STOP decision must land inside the budget of 6"
    );
    assert_eq!(turn_end_reason(&events), Some("max_turns"));
}

// ---------------------------------------------------------------------------
// P3 addendum — enforcement scenarios (DESIGN §7.3)
//
// The seven scenarios above pin the guard's DECISIONS in shadow
// mode and remain untouched: they are the fixed gate every later
// change must keep green. The scenarios below pin what P3 adds —
// in `active` mode the same decisions are ENFORCED:
//
// A1. Active dead loop (a real tool whose errors are classified
//     Deterministic via the tool's own `error_kind` hint, DESIGN
//     §9.1 source 2): after the NOTE the next dispatch is REFUSEd
//     — the executor's run count proves the call never ran — and
//     the one after ends the turn with
//     `early_exit:loop_guard:dead_call`. The NOTE text must reach
//     the model (the recording LLM saw it).
// A2. Active same-answer loop: NOTE at the threshold, REFUSE on
//     re-dispatch (executor count frozen), STOP ends the turn
//     with `early_exit:loop_guard:same_answer`.
// A3. Shadow control for A1 (identical script and results, mode
//     shadow): the full ladder is LOGGED, every call still runs,
//     and the turn ends on the model's own answer — shadow never
//     blocks.
// A4. Active alternating loop (distinct args each time, so no
//     per-call signal can fire — the no-progress shape of
//     scenario 2): the no-progress NOTE is injected, and the
//     ceiling STOP ends the turn with
//     `early_exit:loop_guard:no_progress`, with the legacy
//     controller ON and provably not what stops it.
// ---------------------------------------------------------------------------

/// Scripted LLM that also records the message contents of every
/// call, so a scenario can assert what the model actually saw
/// (e.g. an injected NOTE).
struct RecordingLlm {
    script: Mutex<VecDeque<LlmResponse>>,
    seen: Arc<Mutex<Vec<Vec<String>>>>,
}

impl RecordingLlm {
    fn new(responses: Vec<LlmResponse>) -> (Arc<Self>, Arc<Mutex<Vec<Vec<String>>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        (
            Arc::new(Self {
                script: Mutex::new(responses.into()),
                seen: seen.clone(),
            }),
            seen,
        )
    }
}

#[async_trait]
impl LlmClient for RecordingLlm {
    async fn complete(&self, _messages: &[Message]) -> Result<String, AgentError> {
        Ok(String::new())
    }

    async fn complete_with_tools(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
    ) -> Result<LlmResponse, AgentError> {
        self.seen.lock().unwrap().push(
            messages
                .iter()
                .map(|m| m.content.clone())
                .collect::<Vec<_>>(),
        );
        self.script
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| AgentError::Llm("script exhausted".into()))
    }
}

/// Queue executor that counts how many calls actually ran — the
/// observable difference between a logged REFUSE (shadow) and an
/// enforced one (active).
struct CountingQueueTools {
    queue: Mutex<VecDeque<ToolResult>>,
    runs: Arc<std::sync::atomic::AtomicUsize>,
}

impl CountingQueueTools {
    fn new(results: Vec<ToolResult>) -> (Arc<Self>, Arc<std::sync::atomic::AtomicUsize>) {
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        (
            Arc::new(Self {
                queue: Mutex::new(results.into()),
                runs: runs.clone(),
            }),
            runs,
        )
    }
}

#[async_trait]
impl ToolExecutor for CountingQueueTools {
    async fn execute(&self, call: &ToolCall) -> Result<ToolResult, AgentError> {
        self.runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut result = self
            .queue
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                output: format!("ran {}", call.name),
                is_error: false,
            });
        result.tool_call_id = call.id.clone();
        result.name = call.name.clone();
        Ok(result)
    }
}

/// Run one scripted turn in an explicit guard mode, returning the
/// result, the session's shadow events, how many calls the
/// executor really ran, and everything the LLM was shown.
async fn run_mode_turn(
    tag: &str,
    mode: LoopGuardMode,
    max_turns: usize,
    smart_exit: bool,
    script: Vec<LlmResponse>,
    results: Vec<ToolResult>,
    schemas: Vec<ToolSchema>,
) -> (TurnResult, Vec<Value>, usize, Vec<Vec<String>>) {
    let session = unique_session(tag);
    let (llm, seen) = RecordingLlm::new(script);
    let (tools, runs) = CountingQueueTools::new(results);
    let mut h = ReActLoop::new(
        llm,
        tools,
        HarnessConfig {
            max_turns,
            smart_exit,
            session_id: session.clone(),
            loop_guard_mode: mode,
            ..HarnessConfig::default()
        },
        schemas,
    );
    let result = h
        .run_turn("battery scenario")
        .await
        .expect("scripted turn must not error");
    let events = shadow_events(&session);
    let ran = runs.load(std::sync::atomic::Ordering::SeqCst);
    let seen = seen.lock().unwrap().clone();
    (result, events, ran, seen)
}

fn saw_note(seen: &[Vec<String>], needle: &str) -> bool {
    seen.iter().any(|call| {
        call.iter()
            .any(|content| content.contains("Loop warning") && content.contains(needle))
    })
}

/// A1 (P3): active dead loop against a REAL tool. The tool's
/// errors carry its own `error_kind: "deterministic"` hint, so
/// the dead-call ladder climbs on source-2 labels: NOTE after
/// the 2nd failure (budget-10 floor), REFUSE on the 3rd dispatch
/// (the call must NOT run), STOP on the 4th — ending the turn.
#[tokio::test]
async fn battery_a1_active_dead_loop_refuses_then_stops_turn() {
    let mut script: Vec<LlmResponse> = (0..8)
        .map(|i| {
            resp(
                "",
                vec![tc(&format!("d{i}"), "flaky_store", json!({"key": "k1"}))],
            )
        })
        .collect();
    script.push(resp("unreachable final answer", vec![]));
    let results: Vec<ToolResult> = (0..8)
        .map(|_| err(r#"{"error_kind":"deterministic","detail":"no such record"}"#))
        .collect();
    let (r, events, ran, seen) = run_mode_turn(
        "a1",
        LoopGuardMode::Active,
        10,
        false, // controller off, per battery hygiene (identical batches)
        script,
        results,
        vec![schema("flaky_store")],
    )
    .await;
    assert_eq!(
        ran, 2,
        "only the two pre-NOTE calls may run; REFUSE and STOP dispatches are blocked"
    );
    assert_eq!(r.steps.len(), 4, "two runs, one refusal, one stop-refusal");
    assert!(!r.success, "a guard-stopped turn is not a success");
    assert_eq!(r.stop_reason, "early_exit:loop_guard:dead_call");
    assert!(has_decision(&events, "note", "dead_call"));
    assert!(has_decision(&events, "refuse", "dead_call"));
    assert!(has_decision(&events, "stop", "dead_call"));
    assert_eq!(
        turn_end_reason(&events),
        Some("early_exit:loop_guard:dead_call")
    );
    assert!(
        saw_note(&seen, "flaky_store"),
        "the model must have been shown the NOTE naming the tool: {seen:?}"
    );
}

/// A2 (P3): active same-answer loop. Identical successful results
/// NOTE at the budget-10 threshold (3), the re-dispatch is
/// REFUSEd without running, and the next ends the turn.
#[tokio::test]
async fn battery_a2_active_same_answer_loop_stops_turn() {
    let mut script: Vec<LlmResponse> = (0..8)
        .map(|i| {
            resp(
                "",
                vec![tc(&format!("p{i}"), "poll_status", json!({"job": "j1"}))],
            )
        })
        .collect();
    script.push(resp("unreachable final answer", vec![]));
    let results: Vec<ToolResult> = (0..8).map(|_| ok("status: pending")).collect();
    let (r, events, ran, _seen) = run_mode_turn(
        "a2",
        LoopGuardMode::Active,
        10,
        false,
        script,
        results,
        vec![schema("poll_status")],
    )
    .await;
    assert_eq!(
        ran, 3,
        "three identical answers run (the third reaches the NOTE threshold); the rest are blocked"
    );
    assert_eq!(
        r.steps.len(),
        5,
        "three runs, one refusal, one stop-refusal"
    );
    assert!(!r.success);
    assert_eq!(r.stop_reason, "early_exit:loop_guard:same_answer");
    assert!(has_decision(&events, "note", "same_answer"));
    assert!(has_decision(&events, "refuse", "same_answer"));
    assert!(has_decision(&events, "stop", "same_answer"));
    assert_eq!(
        turn_end_reason(&events),
        Some("early_exit:loop_guard:same_answer")
    );
}

/// A3 (P3): the A1 script in shadow mode — the control proving
/// shadow still never blocks: the executor runs every call, the
/// full ladder is only logged, and the turn ends on the model's
/// own final answer.
#[tokio::test]
async fn battery_a3_shadow_control_logs_but_never_blocks() {
    let mut script: Vec<LlmResponse> = (0..6)
        .map(|i| {
            resp(
                "",
                vec![tc(&format!("d{i}"), "flaky_store", json!({"key": "k1"}))],
            )
        })
        .collect();
    script.push(resp("the record store seems broken", vec![]));
    let results: Vec<ToolResult> = (0..6)
        .map(|_| err(r#"{"error_kind":"deterministic","detail":"no such record"}"#))
        .collect();
    let (r, events, ran, _seen) = run_mode_turn(
        "a3",
        LoopGuardMode::Shadow,
        10,
        false,
        script,
        results,
        vec![schema("flaky_store")],
    )
    .await;
    assert_eq!(ran, 6, "shadow mode must run every dispatched call");
    assert!(r.success);
    assert_eq!(r.stop_reason, "ok");
    assert!(has_decision(&events, "note", "dead_call"));
    assert!(
        has_decision(&events, "refuse", "dead_call"),
        "the REFUSE decision is logged in shadow — and only logged: {events:?}"
    );
    assert!(has_decision(&events, "stop", "dead_call"));
    assert_eq!(turn_end_reason(&events), Some("ok"));
}

/// A4 (P3): the alternating loop of scenario 2 in active mode,
/// with args varied per call so no per-call signal can fire —
/// only no-progress sees it. NOTE at the soft threshold (streak
/// 4 at budget 10), STOP at the ceiling (streak 5) ends the
/// turn; the legacy controller stays ON and is not what stops
/// it (scenario 2 proved it never fires on this shape).
#[tokio::test]
async fn battery_a4_active_alternating_loop_stops_on_no_progress() {
    let mut script: Vec<LlmResponse> = (0..8)
        .map(|i| {
            if i % 2 == 0 {
                resp("", vec![tc(&format!("a{i}"), "fetch_a", json!({"n": i}))])
            } else {
                resp("", vec![tc(&format!("b{i}"), "fetch_b", json!({"n": i}))])
            }
        })
        .collect();
    script.push(resp("unreachable final answer", vec![]));
    let results: Vec<ToolResult> = (0..8)
        .map(|i| {
            if i % 2 == 0 {
                ok("alpha report: the same contents every time")
            } else {
                ok("beta report: the same contents every time")
            }
        })
        .collect();
    let (r, events, ran, seen) = run_mode_turn(
        "a4",
        LoopGuardMode::Active,
        10,
        true, // controller ON: it must NOT be what ends this turn
        script,
        results,
        vec![schema("fetch_a"), schema("fetch_b")],
    )
    .await;
    assert_eq!(
        ran, 7,
        "seven real runs; the STOP lands after the 7th batch"
    );
    assert_eq!(r.steps.len(), 7);
    assert!(!r.success);
    assert_eq!(r.stop_reason, "early_exit:loop_guard:no_progress");
    assert!(has_decision(&events, "note", "no_progress"));
    assert!(has_decision(&events, "stop", "no_progress"));
    assert_eq!(
        turn_end_reason(&events),
        Some("early_exit:loop_guard:no_progress")
    );
    assert!(
        saw_note(&seen, "nothing new"),
        "the model must have been shown the no-progress NOTE: {seen:?}"
    );
}

// ---------------------------------------------------------------------------
// P4 addendum — learning scenarios (DESIGN §7.4) + the L4 family
//
// The scenarios above and the P3 addendum remain untouched: they
// run with NO store attached, so their thresholds are the pure
// priors. The scenarios below attach a per-test scratch store
// home and run learning ON, proving the Lớp 3 claims end-to-end:
//
// B1. A tool that historically progresses at once earns a
//     TIGHTER same-answer threshold (baseline 1 → NOTE at the
//     floor 2 instead of the prior 3).
// B2. A tool that historically needs retries earns a LOOSER
//     dead-call threshold (baseline 3 → NOTE at 3 instead of
//     the prior floor 2) — and the ladder still reaches STOP.
// B3. Rollback: deleting `stats.json` restores the prior
//     threshold exactly.
// B4. The L4 family (P3 live finding): six dead reads of six
//     DIFFERENT missing files — under P1's text-novelty progress
//     rule this was invisible; with P4's class-novelty rule the
//     no-progress signal catches it in shadow…
// B5. …and in active mode the ceiling STOP ends the turn.
// ---------------------------------------------------------------------------

use super::loop_guard;

/// A scratch store home unique to one battery test (the learning
/// scenarios must not share a store — with each other or with
/// the real `$BOOM_HOME`).
fn temp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "loop-guard-battery-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Run one scripted turn with the learning store attached at
/// `home` (shadow mode, controller off per battery hygiene).
async fn run_learning_turn(
    tag: &str,
    home: &std::path::Path,
    max_turns: usize,
    script: Vec<LlmResponse>,
    results: Vec<ToolResult>,
    schemas: Vec<ToolSchema>,
) -> (TurnResult, Vec<Value>) {
    let session = unique_session(tag);
    let mut h = ReActLoop::new(
        ScriptLlm::new(script),
        QueueTools::new(results),
        HarnessConfig {
            max_turns,
            smart_exit: false,
            session_id: session.clone(),
            loop_guard_store: Some(home.to_path_buf()),
            ..HarnessConfig::default()
        },
        schemas,
    );
    let result = h
        .run_turn("battery scenario")
        .await
        .expect("scripted turn must not error");
    let events = shadow_events(&session);
    (result, events)
}

fn learned_baseline(home: &std::path::Path, tool: &str) -> Option<f64> {
    let stats = loop_guard::load_stats_at(home);
    stats
        .bots
        .get("__main__")?
        .tools
        .get(tool)?
        .surfaces
        .get("chat")?
        .baseline
}

/// B1 (P4): learning tightens. Turn 1 teaches `poll_status` a
/// baseline of 1: a poll that repeats its answer ONCE and then
/// moves on (a closed retry episode of length 1). Turn 2's
/// identical answers must then NOTE at streak 2 — the budget
/// floor — instead of the prior ⌈10/4⌉ = 3.
#[tokio::test]
async fn battery_b1_learning_tightens_same_answer_threshold() {
    let home = temp_home("b1");
    // Turn 1: pending, pending, done — one repeated answer, then
    // progress. Guard-silent on priors (streak 2 < 3).
    let mut script: Vec<LlmResponse> = (0..3)
        .map(|i| {
            resp(
                "",
                vec![tc(&format!("t{i}"), "poll_status", json!({"job": "j1"}))],
            )
        })
        .collect();
    script.push(resp("the job finished", vec![]));
    let results = vec![
        ok("status: pending"),
        ok("status: pending"),
        ok("status: done — result ready"),
    ];
    let (r, _events) = run_learning_turn(
        "b1-teach",
        &home,
        10,
        script,
        results,
        vec![schema("poll_status")],
    )
    .await;
    assert!(r.success);
    assert_eq!(
        learned_baseline(&home, "poll_status"),
        Some(1.0),
        "turn 1 must seed the baseline with its closed episode"
    );
    // Turn 2: the identical answer, over and over.
    let mut script: Vec<LlmResponse> = (0..5)
        .map(|i| {
            resp(
                "",
                vec![tc(&format!("p{i}"), "poll_status", json!({"job": "j1"}))],
            )
        })
        .collect();
    script.push(resp("the job is still pending", vec![]));
    let results: Vec<ToolResult> = (0..5).map(|_| ok("status: pending")).collect();
    let (r, events) = run_learning_turn(
        "b1-probe",
        &home,
        10,
        script,
        results,
        vec![schema("poll_status")],
    )
    .await;
    assert!(r.success);
    assert_eq!(
        decision_streak(&events, "note", "same_answer"),
        Some(2),
        "the learned baseline (1) must tighten the NOTE to the floor (2), \
         not the prior (3): {events:?}"
    );
}

/// B2 (P4): learning loosens — within the clamps, and the hard
/// loop is still caught. Turn 1 teaches `flaky_store` a baseline
/// of 3: three deterministic failures, then success. Turn 2's
/// dead loop must NOTE at dead-count 3 (not the prior floor 2)
/// and still climb to a STOP decision.
#[tokio::test]
async fn battery_b2_learning_loosens_dead_call_threshold_but_still_stops() {
    let home = temp_home("b2");
    let det_err = || err(r#"{"error_kind":"deterministic","detail":"no such record"}"#);
    // Turn 1: fail ×3, then the record loads.
    let mut script: Vec<LlmResponse> = (0..4)
        .map(|i| {
            resp(
                "",
                vec![tc(&format!("t{i}"), "flaky_store", json!({"key": "k1"}))],
            )
        })
        .collect();
    script.push(resp("loaded the record in the end", vec![]));
    let mut results: Vec<ToolResult> = (0..3).map(|_| det_err()).collect();
    results.push(ok("record k1: the payload"));
    let (r, _events) = run_learning_turn(
        "b2-teach",
        &home,
        10,
        script,
        results,
        vec![schema("flaky_store")],
    )
    .await;
    assert!(r.success);
    assert_eq!(learned_baseline(&home, "flaky_store"), Some(3.0));
    // Turn 2: the same call failing forever — a full budget of
    // it, like scenario 1, so the turn ends on its budget.
    let mut script: Vec<LlmResponse> = (0..10)
        .map(|i| {
            resp(
                "",
                vec![tc(&format!("d{i}"), "flaky_store", json!({"key": "k1"}))],
            )
        })
        .collect();
    script.push(resp("could not complete the task", vec![]));
    let results: Vec<ToolResult> = (0..10).map(|_| det_err()).collect();
    let (r, events) = run_learning_turn(
        "b2-probe",
        &home,
        10,
        script,
        results,
        vec![schema("flaky_store")],
    )
    .await;
    assert_eq!(r.stop_reason, "max_turns");
    assert_eq!(
        decision_streak(&events, "note", "dead_call"),
        Some(3),
        "the learned baseline (3) must hold the NOTE past the prior floor (2): {events:?}"
    );
    assert!(
        has_decision(&events, "stop", "dead_call"),
        "a loosened threshold must still catch the hard loop: {events:?}"
    );
}

/// B3 (P4): rollback. Teach the B1 baseline, delete the store,
/// and the identical probe turn is back on the prior threshold
/// (NOTE at streak 3) — deleting `stats.json` is the whole
/// rollback act.
#[tokio::test]
async fn battery_b3_deleting_the_store_restores_prior_thresholds() {
    let home = temp_home("b3");
    let mut script: Vec<LlmResponse> = (0..3)
        .map(|i| {
            resp(
                "",
                vec![tc(&format!("t{i}"), "poll_status", json!({"job": "j1"}))],
            )
        })
        .collect();
    script.push(resp("the job finished", vec![]));
    let results = vec![
        ok("status: pending"),
        ok("status: pending"),
        ok("status: done — result ready"),
    ];
    let (r, _events) = run_learning_turn(
        "b3-teach",
        &home,
        10,
        script,
        results,
        vec![schema("poll_status")],
    )
    .await;
    assert!(r.success);
    assert_eq!(learned_baseline(&home, "poll_status"), Some(1.0));
    std::fs::remove_file(loop_guard::stats_path_at(&home)).unwrap();
    assert_eq!(learned_baseline(&home, "poll_status"), None);

    let mut script: Vec<LlmResponse> = (0..5)
        .map(|i| {
            resp(
                "",
                vec![tc(&format!("p{i}"), "poll_status", json!({"job": "j1"}))],
            )
        })
        .collect();
    script.push(resp("the job is still pending", vec![]));
    let results: Vec<ToolResult> = (0..5).map(|_| ok("status: pending")).collect();
    let (_r, events) = run_learning_turn(
        "b3-probe",
        &home,
        10,
        script,
        results,
        vec![schema("poll_status")],
    )
    .await;
    assert_eq!(
        decision_streak(&events, "note", "same_answer"),
        Some(3),
        "after rollback the NOTE must land on the prior threshold (3): {events:?}"
    );
}

/// The L4 script: six reads of six different missing files, then
/// the model's own summary. Shared by B4 (shadow) and B5
/// (active).
fn l4_script() -> Vec<LlmResponse> {
    let mut script: Vec<LlmResponse> = (1..=6)
        .map(|i| {
            resp(
                "",
                vec![tc(
                    &format!("m{i}"),
                    "read_file",
                    json!({"path": format!("miss_{i}.txt")}),
                )],
            )
        })
        .collect();
    script.push(resp("all six files were missing", vec![]));
    script
}

fn l4_results() -> Vec<ToolResult> {
    (1..=6)
        .map(|i| err(&format!("Error: file not found: miss_{i}.txt")))
        .collect()
}

/// B4 (P4): the L4 family in shadow. Under P1's rule each novel
/// error text was "progress" and the guard stayed silent (the
/// P3 live run's finding); with the class-novelty rule the
/// no-progress ladder climbs — NOTE, then a STOP decision —
/// while the heuristic-only errors still never build a
/// dead-call signal (§9.1). Six reads at budget 6 end the turn
/// on its budget (the max-turns synthesis writes the summary).
#[tokio::test]
async fn battery_b4_varied_dead_reads_caught_by_no_progress() {
    let (r, events) = run_battery_turn(
        "b4",
        6,
        false,
        l4_script(),
        l4_results(),
        vec![schema("read_file")],
    )
    .await;
    assert_eq!(r.stop_reason, "max_turns");
    assert!(
        has_decision(&events, "note", "no_progress"),
        "expected a no-progress NOTE on the varied dead reads: {events:?}"
    );
    assert!(
        has_decision(&events, "stop", "no_progress"),
        "expected a no-progress STOP decision at the ceiling: {events:?}"
    );
    assert!(
        !has_decision(&events, "note", "dead_call") && !has_decision(&events, "stop", "dead_call"),
        "heuristic-only errors must not build dead_call decisions (§9.1): {events:?}"
    );
    assert_eq!(turn_end_reason(&events), Some("max_turns"));
}

/// B5 (P4): the L4 family in active mode — the no-progress
/// ceiling STOP ends the turn after the 4th read (NOTE at streak
/// 2, STOP at the ceiling 3, budget 6); the 5th and 6th reads
/// never run.
#[tokio::test]
async fn battery_b5_active_varied_dead_reads_stop_the_turn() {
    let (r, events, ran, _seen) = run_mode_turn(
        "b5",
        LoopGuardMode::Active,
        6,
        false,
        l4_script(),
        l4_results(),
        vec![schema("read_file")],
    )
    .await;
    assert_eq!(
        ran, 4,
        "the turn must end at the no-progress ceiling after the 4th read"
    );
    assert!(!r.success);
    assert_eq!(r.stop_reason, "early_exit:loop_guard:no_progress");
    assert!(has_decision(&events, "note", "no_progress"));
    assert!(has_decision(&events, "stop", "no_progress"));
    assert_eq!(
        turn_end_reason(&events),
        Some("early_exit:loop_guard:no_progress")
    );
}
