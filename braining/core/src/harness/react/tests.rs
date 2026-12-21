use super::*;
use super::policy::normalize;
use crate::harness::types::ToolResult;
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

// -- fakes ----------------------------------------------------------

struct ScriptLlm {
    script: Mutex<VecDeque<LlmResponse>>,
}

impl ScriptLlm {
    fn new(responses: Vec<LlmResponse>) -> Arc<Self> {
        Arc::new(Self { script: Mutex::new(responses.into()) })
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

struct MapTools {
    outputs: HashMap<String, String>,
    delay_ms: u64,
}

#[async_trait]
impl ToolExecutor for MapTools {
    async fn execute(&self, call: &ToolCall) -> Result<ToolResult, AgentError> {
        if self.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        }
        let output = self
            .outputs
            .get(&call.name)
            .cloned()
            .unwrap_or_else(|| format!("ran {}", call.name));
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            output,
            is_error: false,
        })
    }
}

fn resp(content: &str, calls: Vec<ParsedToolCall>) -> LlmResponse {
    let finish_reason = if calls.is_empty() { "stop" } else { "tool_calls" }.to_string();
    LlmResponse {
        content: content.into(),
        thought: Some("thinking".into()),
        tool_calls: calls,
        usage: Some(super::super::types::Usage { input_tokens: 10, output_tokens: 5, ..Default::default() }),
        finish_reason,
    }
}

fn tc(id: &str, name: &str, args: Value) -> ParsedToolCall {
    ParsedToolCall { id: id.into(), name: name.into(), arguments: args, args_error: None, thought_signature: None }
}

fn schema(name: &str) -> ToolSchema {
    ToolSchema { name: name.into(), description: format!("{name} tool"), parameters: json!({}) }
}

fn harness(script: Vec<LlmResponse>, tools: HashMap<String, String>) -> ReActLoop {
    ReActLoop::new(
        ScriptLlm::new(script),
        Arc::new(MapTools { outputs: tools, delay_ms: 0 }),
        HarnessConfig::default(),
        vec![schema("read_file"), schema("shell_run")],
    )
}

fn tools_map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

// -- loop behaviour ---------------------------------------------------

#[tokio::test]
async fn turn_without_tool_calls_returns_answer() {
    let mut h = harness(vec![resp("hello there", vec![])], tools_map(&[]));
    let r = h.run_turn("hi").await.unwrap();
    assert!(r.success);
    assert_eq!(r.final_answer, "hello there");
    assert_eq!(r.stop_reason, "ok");
    assert!(r.steps.is_empty());
    assert_eq!(r.input_tokens, 10);
    assert_eq!(r.output_tokens, 5);
    // user + assistant messages recorded
    assert_eq!(h.messages().len(), 2);
}

#[tokio::test]
async fn tool_call_loop_feeds_observation_back() {
    let mut h = harness(
        vec![
            resp("", vec![tc("c1", "read_file", json!({"path": "a.txt"}))]),
            resp("the file says hello", vec![]),
        ],
        tools_map(&[("read_file", "hello")]),
    );
    let r = h.run_turn("read a.txt").await.unwrap();
    assert!(r.success);
    assert_eq!(r.final_answer, "the file says hello");
    assert_eq!(r.steps.len(), 1);
    assert_eq!(r.steps[0].action.as_ref().unwrap().name, "read_file");
    assert_eq!(r.steps[0].observation.as_deref(), Some("hello"));
    assert_eq!(r.steps[0].thought, "thinking");
    // trajectory recorded the step
    assert_eq!(h.trajectory().len(), 1);
    // a tool message followed the assistant's tool-call message
    assert!(h.messages().iter().any(|m| m.role == "tool" && m.content == "hello"));
}

// -- tool-echo guard ---------------------------------------------------

#[test]
fn tool_echo_detection() {
    let obs = "{\"count\":0,\"query\":\"github trending\",\"results\":[]}";
    // Verbatim repeat of the observation → echo.
    assert!(is_tool_echo(obs, obs));
    // A real synthesized answer is not an echo.
    assert!(!is_tool_echo(
        "Hôm nay em chưa tra được repo trending nào, sếp thử lại sau nhé",
        obs
    ));
    // Short replies are exempt.
    assert!(!is_tool_echo("ok", "ok"));
    // Unrelated JSON is not an echo of this observation.
    assert!(!is_tool_echo("{\"other\":true,\"data\":[1,2,3,4,5,6]}", obs));
}

#[tokio::test]
async fn echo_of_tool_result_is_nudged_not_accepted() {
    let raw = "{\"count\":0,\"query\":\"github trending\",\"results\":[]}";
    let mut h = harness(
        vec![
            resp("", vec![tc("c1", "read_file", json!({"path": "a.txt"}))]),
            resp(raw, vec![]), // model dumps the tool result as its answer
            resp("Chưa tra được dữ liệu, em thử lại sau nhé", vec![]),
        ],
        tools_map(&[("read_file", raw)]),
    );
    let r = h.run_turn("repo hot hôm nay?").await.unwrap();
    assert!(r.success);
    // The echo was rejected; the follow-up prose became the answer.
    assert_eq!(r.final_answer, "Chưa tra được dữ liệu, em thử lại sau nhé");
}

#[test]
fn tool_echo_detection_json_reserialized() {
    // Same JSON with sorted keys and different spacing still counts
    // as an echo — the model must not launder a dump by reformatting.
    let obs = "{\"count\":1,\"results\":[{\"title\":\"A\"}]}";
    let cand = "{ \"results\": [ { \"title\": \"A\" } ], \"count\": 1 }";
    assert!(is_tool_echo(cand, obs));
    // Different data is not an echo.
    let other = "{ \"results\": [ { \"title\": \"B\" } ], \"count\": 1 }";
    assert!(!is_tool_echo(other, obs));
}

/// An LLM whose no-tools `complete` returns a fixed synthesis text,
/// for the max-turns forced-synthesis path.
struct SynthesisLlm {
    script: Mutex<VecDeque<LlmResponse>>,
    synthesis: String,
}

#[async_trait]
impl LlmClient for SynthesisLlm {
    async fn complete(&self, _messages: &[Message]) -> Result<String, AgentError> {
        Ok(self.synthesis.clone())
    }
    async fn stream_with_tools(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        token_tx: Option<&tokio::sync::mpsc::UnboundedSender<TurnPhase>>,
    ) -> Result<LlmResponse, AgentError> {
        // No-tools calls are the synthesis: stream the canned text.
        if tools.is_empty() {
            let text = self.complete(messages).await?;
            if let Some(tx) = token_tx {
                let _ = tx.send(TurnPhase::with_detail("token", &text));
            }
            return Ok(resp(&text, vec![]));
        }
        self.complete_with_tools(messages, tools).await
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

#[tokio::test]
async fn max_turns_forces_synthesis_instead_of_raw_dump() {
    let llm = Arc::new(SynthesisLlm {
        script: Mutex::new(
            vec![resp("", vec![tc("c1", "read_file", json!({"path": "a.txt"}))])].into(),
        ),
        synthesis: "Tổng hợp từ dữ liệu đã tra: repo đang hot nhất là X.".to_string(),
    });
    let config = HarnessConfig { max_turns: 1, ..HarnessConfig::default() };
    let mut h = ReActLoop::new(
        llm,
        Arc::new(MapTools {
            outputs: tools_map(&[("read_file", "{\"raw\":\"tool json dump\"}")]),
            delay_ms: 0,
        }),
        config,
        vec![schema("read_file")],
    );
    let r = h.run_turn("repo hot?").await.unwrap();
    assert!(r.success, "synthesis should rescue the turn: {:?}", r.error);
    assert_eq!(r.final_answer, "Tổng hợp từ dữ liệu đã tra: repo đang hot nhất là X.");
    assert_eq!(r.stop_reason, "max_turns");
}

// -- turn progress phases (Thoughts timeline) -------------------------

fn harness_with_progress(
    script: Vec<LlmResponse>,
    tools: HashMap<String, String>,
) -> (
    ReActLoop,
    tokio::sync::mpsc::UnboundedReceiver<TurnPhase>,
) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let config = HarnessConfig {
        progress: Some(tx),
        ..HarnessConfig::default()
    };
    let h = ReActLoop::new(
        ScriptLlm::new(script),
        Arc::new(MapTools {
            outputs: tools,
            delay_ms: 0,
        }),
        config,
        vec![
            schema("read_file"),
            schema("shell_run"),
            schema("web_search"),
        ],
    );
    (h, rx)
}

/// Collect every phase a finished turn emitted.
///
/// Since the turn watchdog (BITE 1, `d336f80f`) the harness sends
/// phases through a tap: `run_turn` swaps the caller's sender for a
/// tap channel and a spawned task forwards each phase to the real
/// sink after noting it for the watchdog clock. Delivery is
/// therefore asynchronous — when `run_turn` returns, the tail of the
/// stream may still be in flight through the forwarder, and a bare
/// `try_recv` drain races it (the phase tests read `[]` that way).
/// The turn's terminal `done` phase is the last one emitted into the
/// tap and the forwarder relays FIFO, so once `done` arrives every
/// earlier phase has been delivered. Await it (bounded, so a missing
/// `done` fails the assertions instead of hanging), then sweep
/// whatever is already queued behind it.
/// Regression (bug hunt 2026-11-05): `run_turn` must not return
/// while any phase it emitted is still in flight through the
/// watchdog tap. Production consumers rely on that guarantee —
/// `routes::chat::execute_dm_turn` breaks its forward loop when
/// the turn future lands and then drains with a bare `try_recv`
/// before queueing the terminal SSE events, so a tail still in
/// the tap (the `writing`/`done` phases are emitted after the
/// turn's last await, with no yield in between) was lost or
/// delivered after `done`. On the current-thread test runtime
/// the forwarder cannot run between the final emission and the
/// return, so this is deterministic: pre-fix the sink holds only
/// the phases forwarded during earlier awaits.
#[tokio::test]
async fn phases_fully_delivered_when_run_turn_returns() {
    let (mut h, mut rx) =
        harness_with_progress(vec![resp("hello there", vec![])], tools_map(&[]));
    let r = h.run_turn("hi").await.unwrap();
    assert!(r.success);
    // NO awaited drain: everything must already be in the sink.
    let mut names = Vec::new();
    while let Ok(p) = rx.try_recv() {
        names.push(p.phase);
    }
    assert_eq!(names, vec!["reasoning", "writing", "done"]);
}

async fn drain(rx: &mut tokio::sync::mpsc::UnboundedReceiver<TurnPhase>) -> Vec<TurnPhase> {
    let mut out = Vec::new();
    let collect = async {
        loop {
            match rx.recv().await {
                Some(ph) => {
                    let terminal = ph.phase == "done";
                    out.push(ph);
                    if terminal {
                        break;
                    }
                }
                None => break,
            }
        }
    };
    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), collect).await;
    while let Ok(ph) = rx.try_recv() {
        out.push(ph);
    }
    out
}

fn phase_names(phases: &[TurnPhase]) -> Vec<&str> {
    phases.iter().map(|p| p.phase.as_str()).collect()
}

#[tokio::test]
async fn phases_cover_tool_call_with_tool_name() {
    let (mut h, mut rx) = harness_with_progress(
        vec![
            resp("", vec![tc("c1", "read_file", json!({"path": "a.txt"}))]),
            resp("the file says hello", vec![]),
        ],
        tools_map(&[("read_file", "hello")]),
    );
    let r = h.run_turn("read a.txt").await.unwrap();
    assert!(r.success);
    let phases = drain(&mut rx).await;
    // reasoning → tool_call(read_file) → tool_result(read_file) →
    // reasoning → writing → done. Every phase corresponds to a step
    // that really ran — nothing is faked.
    assert_eq!(
        phase_names(&phases),
        vec![
            "reasoning",
            "tool_call",
            "tool_result",
            "reasoning",
            "writing",
            "done"
        ]
    );
    let tool_call = phases.iter().find(|p| p.phase == "tool_call").unwrap();
    // Detail = tool name + a summary of its key argument (the "how").
    assert_eq!(tool_call.detail.as_deref(), Some("read_file \u{b7} a.txt"));
    let tool_result = phases.iter().find(|p| p.phase == "tool_result").unwrap();
    assert_eq!(tool_result.detail.as_deref(), Some("read_file"));
}

#[tokio::test]
async fn phases_skip_tool_phases_when_no_tools_run() {
    let (mut h, mut rx) =
        harness_with_progress(vec![resp("hello there", vec![])], tools_map(&[]));
    let r = h.run_turn("hi").await.unwrap();
    assert!(r.success);
    let phases = drain(&mut rx).await;
    // No tool ran, so no tool_call / tool_result / searching phases.
    assert_eq!(phase_names(&phases), vec!["reasoning", "writing", "done"]);
}

#[tokio::test]
async fn search_tool_emits_searching_phase() {
    let (mut h, mut rx) = harness_with_progress(
        vec![
            resp("", vec![tc("c1", "web_search", json!({"q": "rust"}))]),
            resp("found it", vec![]),
        ],
        tools_map(&[("web_search", "results")]),
    );
    let r = h.run_turn("search rust").await.unwrap();
    assert!(r.success);
    let phases = drain(&mut rx).await;
    let searching = phases.iter().find(|p| p.phase == "searching").unwrap();
    // The scripted call passes {"q": "rust"} — the summary falls back
    // to the first string argument and shows it.
    assert_eq!(searching.detail.as_deref(), Some("web_search \u{b7} rust"));
    // A search tool never emits the generic tool_call phase.
    assert!(phases.iter().all(|p| p.phase != "tool_call"));
}

#[tokio::test]
async fn failed_tool_result_marks_error_in_detail() {
    struct FailTools;
    #[async_trait]
    impl ToolExecutor for FailTools {
        async fn execute(&self, call: &ToolCall) -> Result<ToolResult, AgentError> {
            Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                output: "dias".into(),
                is_error: true,
            })
        }
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let config = HarnessConfig {
        progress: Some(tx),
        ..HarnessConfig::default()
    };
    let mut h = ReActLoop::new(
        ScriptLlm::new(vec![
            resp("", vec![tc("c1", "shell_run", json!({}))]),
            resp("it failed", vec![]),
        ]),
        Arc::new(FailTools),
        config,
        vec![schema("shell_run")],
    );
    h.run_turn("run it").await.unwrap();
    let phases = drain(&mut rx).await;
    let tool_result = phases.iter().find(|p| p.phase == "tool_result").unwrap();
    assert_eq!(tool_result.detail.as_deref(), Some("shell_run:error"));
}

#[tokio::test]
async fn turn_without_progress_sink_still_works() {
    // progress: None must not change turn behaviour.
    let mut h = harness(vec![resp("hello there", vec![])], tools_map(&[]));
    let r = h.run_turn("hi").await.unwrap();
    assert!(r.success);
    assert_eq!(r.final_answer, "hello there");
}

#[tokio::test]
async fn unknown_tool_becomes_error_observation() {
    let mut h = harness(
        vec![
            resp("", vec![tc("c1", "nope_tool", json!({}))]),
            resp("got it", vec![]),
        ],
        tools_map(&[]),
    );
    let r = h.run_turn("do it").await.unwrap();
    assert!(r.success);
    assert!(r.steps[0].observation.as_deref().unwrap().contains("not found"));
}

#[tokio::test]
async fn malformed_args_become_retry_observation_without_calling_tool() {
    let bad = ParsedToolCall {
        id: "c1".into(),
        name: "read_file".into(),
        arguments: json!({}),
        args_error: Some("unexpected token".into()),
        thought_signature: None,
    };
    let mut h = harness(vec![resp("", vec![bad]), resp("ok", vec![])], tools_map(&[("read_file", "SHOULD NOT RUN")]));
    let r = h.run_turn("x").await.unwrap();
    assert!(r.success);
    let obs = r.steps[0].observation.as_deref().unwrap();
    assert!(obs.contains("malformed JSON"));
    assert!(!obs.contains("SHOULD NOT RUN"));
}

#[tokio::test]
async fn max_turns_exhaustion_reports_error() {
    // Model always wants another tool call; loop must give up at 6.
    // smart_exit is off here to isolate the max_turns path (with it on,
    // the identical repeated calls would — correctly — early-exit first).
    let script: Vec<LlmResponse> = (0..10)
        .map(|i| resp("", vec![tc(&format!("c{i}"), "shell_run", json!({"cmd": format!("cmd{i}")}))]))
        .collect();
    let mut h = harness(script, tools_map(&[("shell_run", "ok")]));
    h.shared.config.smart_exit = false;
    let r = h.run_turn("loop forever").await.unwrap();
    assert!(!r.success);
    assert!(r.error.as_deref().unwrap().contains("max_turns=6"));
    assert_eq!(r.stop_reason, "max_turns");
    assert_eq!(r.steps.len(), 6);
    // No synthesized answer exists, so the reply is the truthful
    // abort notice, not the raw last observation ("ok").
    assert!(r.final_answer.contains("NOT complete"), "reply: {}", r.final_answer);
    assert!(
        r.final_answer.contains("ran out of steps"),
        "reply names the plain-language reason: {}",
        r.final_answer
    );
}

#[tokio::test]
async fn token_budget_stops_the_turn() {
    let mut h = harness(
        vec![
            resp("", vec![tc("c1", "shell_run", json!({}))]),
            resp("never reached", vec![]),
        ],
        tools_map(&[("shell_run", "out")]),
    );
    h.shared.config.token_budget = Some(12); // one turn costs 15
    let r = h.run_turn("x").await.unwrap();
    assert!(!r.success);
    assert!(r.error.as_deref().unwrap().contains("Token budget of 12 exhausted"));
    assert_eq!(r.stop_reason, "budget_exhausted");
    assert!(h.budget_exceeded());
    // Truthful abort: the reply states the task is incomplete and
    // why — it is NOT the raw last observation ("out").
    assert!(r.final_answer.contains("NOT complete"), "reply: {}", r.final_answer);
    assert!(
        r.final_answer.contains("token budget was exhausted"),
        "reply names the plain-language reason: {}",
        r.final_answer
    );
}

#[tokio::test]
async fn smart_exit_stops_repeated_tool_calls() {
    let same = || tc("c1", "shell_run", json!({"cmd": "true"}));
    let mut h = harness(
        vec![resp("", vec![same()]), resp("", vec![same()]), resp("never", vec![])],
        tools_map(&[("shell_run", "ok")]),
    );
    let r = h.run_turn("x").await.unwrap();
    // Truthful abort: a guard-killed turn did NOT finish its task —
    // it is unsuccessful, carries an error, and its reply says the
    // task is incomplete (never the raw last observation).
    assert!(!r.success);
    assert!(r.error.is_some());
    assert_eq!(r.stop_reason, "early_exit:repeated_tool_calls");
    assert_eq!(r.steps.len(), 2);
    assert!(r.final_answer.contains("NOT complete"), "reply: {}", r.final_answer);
    assert!(
        r.final_answer.contains("repeating the same tool calls"),
        "reply names the plain-language reason: {}",
        r.final_answer
    );
}

#[tokio::test]
async fn loop_guard_shadow_logs_dead_call_while_controller_still_stops() {
    // P1 contract (DESIGN §7): the guard DETECTS and LOGS in
    // shadow mode; it never stops the turn — the old
    // TurnController / step budget keep that authority. Every
    // batch pairs one call to a tool that does not exist (a
    // dispatch-labelled Deterministic failure, same fingerprint
    // every time) with a healthy call whose args change (so the
    // batch signatures differ and the controller's own rules stay
    // out of the way). The guard must log a dead_call NOTE, the
    // REFUSE rung when the noted call is dispatched again, and a
    // turn_end line reconciling against how the turn really
    // ended (the step budget, not the guard).
    let session = format!(
        "loop-guard-shadow-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let batch = |n: usize| {
        vec![
            tc(&format!("g{n}"), "ghost_tool", json!({"path": "x"})),
            tc(&format!("r{n}"), "read_file", json!({"path": format!("f{n}.txt")})),
        ]
    };
    let mut h = ReActLoop::new(
        ScriptLlm::new(vec![
            resp("", batch(1)),
            resp("", batch(2)),
            resp("", batch(3)),
            resp("", batch(4)),
            resp("wrapped up", vec![]),
        ]),
        Arc::new(MapTools { outputs: tools_map(&[]), delay_ms: 0 }),
        HarnessConfig {
            max_turns: 4,
            session_id: session.clone(),
            ..HarnessConfig::default()
        },
        vec![schema("read_file")],
    );
    let r = h.run_turn("do the thing").await.unwrap();
    // The turn ended on its step budget + synthesis — NOT on any
    // guard decision.
    assert_eq!(r.stop_reason, "max_turns");

    let path = crate::server::state::dias_home_dir()
        .join("loop_guard")
        .join("shadow.jsonl");
    let content = std::fs::read_to_string(&path)
        .expect("shadow log must exist after a turn with guard decisions");
    let mine: Vec<&str> = content
        .lines()
        .filter(|l| l.contains(&session))
        .collect();
    assert!(
        mine.iter().any(|l| {
            l.contains("\"kind\":\"note\"") && l.contains("\"signal\":\"dead_call\"")
        }),
        "expected a dead_call NOTE in the shadow log, got: {mine:?}"
    );
    assert!(
        mine.iter().any(|l| l.contains("\"kind\":\"refuse\"")),
        "expected the REFUSE rung when the noted call was dispatched again: {mine:?}"
    );
    assert!(
        mine.iter().any(|l| {
            l.contains("\"kind\":\"turn_end\"") && l.contains("\"stop_reason\":\"max_turns\"")
        }),
        "expected a turn_end line reconciling with the real stop reason: {mine:?}"
    );
}

#[tokio::test]
async fn smart_exit_stops_on_empty_observations() {
    let mk = |id: &str| tc(id, "shell_run", json!({"cmd": id}));
    let mut h = harness(
        vec![
            resp("", vec![mk("c1")]),
            resp("", vec![mk("c2")]),
            resp("never", vec![]),
        ],
        tools_map(&[("shell_run", "   ")]), // blank observations
    );
    let r = h.run_turn("x").await.unwrap();
    assert_eq!(r.stop_reason, "early_exit:empty_observations");
    assert!(!r.success);
    assert!(r.final_answer.contains("NOT complete"), "reply: {}", r.final_answer);
    assert!(
        r.final_answer.contains("empty results"),
        "reply names the plain-language reason: {}",
        r.final_answer
    );
}

#[tokio::test]
async fn early_exit_with_open_plan_reports_incomplete_and_names_steps() {
    // The food-order rig failure (Phase 1A turn A2): the guard
    // killed the turn at plan 1/3, yet the digest recorded
    // success and the user was told the task was done. The reply
    // must now say the task is incomplete, in the user's
    // language, with the unfinished steps named.
    let _home = plan_gate_home().await;
    save_gate_plan(
        "abort-plan-sess",
        &[
            ("Mở trang ShopeeFood", "done"),
            ("Tìm quán cơm gà", "pending"),
            ("Thêm món vào giỏ", "pending"),
        ],
    );
    let same = || tc("c1", "shell_run", json!({"cmd": "true"}));
    let mut h = harness(
        vec![resp("", vec![same()]), resp("", vec![same()]), resp("never", vec![])],
        tools_map(&[("shell_run", "{\"element_count\": 0}")]),
    );
    let r = run_turn_in_plan_context(&mut h, "abort-plan-sess", "đặt món giúp anh đi").await;
    assert!(!r.success);
    assert_eq!(r.stop_reason, "early_exit:repeated_tool_calls");
    assert!(
        r.final_answer.contains("CHƯA hoàn thành"),
        "reply states incompleteness: {}",
        r.final_answer
    );
    assert!(
        r.final_answer.contains("lặp lại"),
        "reply names the plain-language reason: {}",
        r.final_answer
    );
    assert!(
        r.final_answer.contains("Tìm quán cơm gà"),
        "reply names the unfinished steps: {}",
        r.final_answer
    );
    assert!(
        r.final_answer.contains("Thêm món vào giỏ"),
        "reply names the unfinished steps: {}",
        r.final_answer
    );
    // The raw tool observation (a JSON dump) is never the answer.
    assert!(
        !r.final_answer.contains("element_count"),
        "reply must not be the raw observation dump: {}",
        r.final_answer
    );
}

#[tokio::test]
async fn skydive_batch_finishes_focus_before_typing() {
    #[derive(Default)]
    struct Desktop(std::sync::atomic::AtomicBool);
    #[async_trait]
    impl ToolExecutor for Desktop {
        async fn execute(&self, call: &ToolCall) -> Result<ToolResult, AgentError> {
            use std::sync::atomic::Ordering::SeqCst;
            if call.name == "desktop_windows" {
                tokio::time::sleep(Duration::from_millis(30)).await;
                self.0.store(true, SeqCst);
            }
            Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                output: format!("focused={}", self.0.load(SeqCst)),
                is_error: false,
            })
        }
    }
    let mut h = ReActLoop::new(
        ScriptLlm::new(vec![
            resp("", vec![
                tc("c1", "desktop_windows", json!({"action": "focus"})),
                tc("c2", "desktop_type", json!({"text": "hello"})),
            ]),
            resp("done", vec![]),
        ]),
        Arc::new(Desktop::default()),
        HarnessConfig::default(),
        vec![schema("desktop_windows"), schema("desktop_type")],
    );
    let r = h.run_turn("x").await.unwrap();
    assert_eq!(r.steps[1].observation.as_deref(), Some("focused=true"));
}

#[tokio::test]
async fn parallel_execution_preserves_call_order() {
    struct SlowFirst;
    #[async_trait]
    impl ToolExecutor for SlowFirst {
        async fn execute(&self, call: &ToolCall) -> Result<ToolResult, AgentError> {
            // reverse completion order: first call is slowest
            let delay = if call.id == "c1" { 60 } else { 5 };
            tokio::time::sleep(Duration::from_millis(delay)).await;
            Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                output: format!("out-{}", call.id),
                is_error: false,
            })
        }
    }
    let mut h = ReActLoop::new(
        ScriptLlm::new(vec![
            resp("", vec![tc("c1", "read_file", json!({})), tc("c2", "shell_run", json!({}))]),
            resp("done", vec![]),
        ]),
        Arc::new(SlowFirst),
        HarnessConfig::default(),
        vec![schema("read_file"), schema("shell_run")],
    );
    let r = h.run_turn("x").await.unwrap();
    assert!(r.success);
    // recorded strictly in the original call order despite c2 finishing first
    assert_eq!(r.steps[0].action.as_ref().unwrap().id, "c1");
    assert_eq!(r.steps[1].action.as_ref().unwrap().id, "c2");
    assert_eq!(r.steps[0].observation.as_deref(), Some("out-c1"));
}

#[tokio::test]
async fn policy_refusal_becomes_error_observation() {
    struct DenyAll;
    #[async_trait]
    impl ToolPolicy for DenyAll {
        async fn check(&self, call: &ToolCall) -> Result<(), String> {
            Err(format!("'{}' was denied at the approval prompt.", call.name))
        }
    }
    let mut h = harness(
        vec![resp("", vec![tc("c1", "shell_run", json!({}))]), resp("ok", vec![])],
        tools_map(&[("shell_run", "SHOULD NOT RUN")]),
    )
    .with_policy(Arc::new(DenyAll));
    let r = h.run_turn("x").await.unwrap();
    assert!(r.success);
    let obs = r.steps[0].observation.as_deref().unwrap();
    assert!(obs.contains("denied at the approval prompt"));
    assert!(!obs.contains("SHOULD NOT RUN"));
}

#[tokio::test]
async fn policy_after_execution_annotates_the_recorded_observation() {
    // The post-execution seam: a policy that released a call can
    // annotate its observation before the model (and the trace)
    // sees it; calls it did not release pass through unchanged.
    struct AnnotateShell;
    #[async_trait]
    impl ToolPolicy for AnnotateShell {
        async fn check(&self, _call: &ToolCall) -> Result<(), String> {
            Ok(())
        }
        async fn after_execution(&self, call: &ToolCall, observation: String) -> String {
            if call.name == "shell_run" {
                format!("{observation}\n[annotated]")
            } else {
                observation
            }
        }
    }
    let mut h = harness(
        vec![
            resp("", vec![tc("c1", "shell_run", json!({})), tc("c2", "read_file", json!({}))]),
            resp("ok", vec![]),
        ],
        tools_map(&[("shell_run", "ran"), ("read_file", "content")]),
    )
    .with_policy(Arc::new(AnnotateShell));
    let r = h.run_turn("x").await.unwrap();
    assert!(r.success);
    assert_eq!(
        r.steps[0].observation.as_deref(),
        Some("ran\n[annotated]"),
        "released call's observation carries the annotation"
    );
    assert_eq!(
        r.steps[1].observation.as_deref(),
        Some("content"),
        "other calls pass through byte-identical"
    );
}

#[tokio::test]
async fn run_single_tool_executes_without_model() {
    let mut h = harness(vec![], tools_map(&[("read_file", "content")]));
    let step = h
        .run_single_tool(
            "manual read",
            ToolCall { id: "m1".into(), name: "read_file".into(), arguments: json!({"path": "x"}), thought_signature: None },
        )
        .await;
    assert_eq!(step.observation.as_deref(), Some("content"));
    assert_eq!(step.thought, "manual read");
    assert_eq!(h.trajectory().len(), 1);
}

#[tokio::test]
async fn tool_selector_prunes_schemas_before_llm_call() {
    struct CaptureSchemas {
        seen: Mutex<Vec<usize>>,
    }
    #[async_trait]
    impl LlmClient for CaptureSchemas {
        async fn complete(&self, _m: &[Message]) -> Result<String, AgentError> {
            Ok(String::new())
        }
        async fn complete_with_tools(
            &self,
            _m: &[Message],
            tools: &[ToolSchema],
        ) -> Result<LlmResponse, AgentError> {
            self.seen.lock().unwrap().push(tools.len());
            Ok(resp("done", vec![]))
        }
    }
    let llm = Arc::new(CaptureSchemas { seen: Mutex::new(vec![]) });
    let mut h = ReActLoop::new(
        llm.clone(),
        Arc::new(MapTools { outputs: HashMap::new(), delay_ms: 0 }),
        HarnessConfig::default(),
        vec![schema("file_read"), schema("gmail_search"), schema("spawn_subagent")],
    )
    .with_selector(ToolSelector::new());
    h.run_turn("đọc file báo cáo").await.unwrap();
    let seen = llm.seen.lock().unwrap();
    // filesystem group matched ("doc file" ~ "đọc file"): file_read + core spawn_subagent kept
    assert!(seen[0] >= 2);
    assert!(seen[0] < 40);
}

// -- ToolSelector -----------------------------------------------------

fn catalog() -> Vec<ToolSchema> {
    ["spawn_subagent", "file_read", "file_write", "shell_run", "gmail_search", "cron_add", "db_query"]
        .iter()
        .map(|n| schema(n))
        .collect()
}

#[test]
fn selector_always_keeps_core_tools() {
    let sel = ToolSelector::new();
    let picked = sel.select("completely unrelated zzz", &catalog());
    let names: Vec<&str> = picked.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"spawn_subagent"));
}

#[test]
fn selector_matches_vietnamese_keywords_accent_insensitively() {
    let sel = ToolSelector::new();
    let picked = sel.select("đọc file này giúp anh", &catalog());
    let names: Vec<&str> = picked.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"file_read"));
    assert!(names.contains(&"file_write"));
    assert!(!names.contains(&"gmail_search"));
}

#[test]
fn selector_matches_english_keywords() {
    let sel = ToolSelector::new();
    let picked = sel.select("check my gmail inbox", &catalog());
    let names: Vec<&str> = picked.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"gmail_search"));
}

#[test]
fn selector_respects_max_tools_cap() {
    let sel = ToolSelector::new().with_max_tools(4);
    let picked = sel.select("read the file please", &catalog());
    assert!(picked.len() < 4);
}

#[test]
fn select_or_all_without_selector_returns_everything() {
    let all = catalog();
    let picked = select_or_all(None, "anything", &all);
    assert_eq!(picked.len(), all.len());
}

#[test]
fn small_unfiltered_catalog_is_borrowed() {
    let h = harness_with_schemas(RecordingLlm::new(vec![]), HashMap::new(), vec![schema("read")]);
    let schemas = h.shared.presented_schemas("anything");
    assert!(std::ptr::eq(schemas.as_ref(), h.shared.tool_schemas.as_slice()));
}

#[test]
fn estimate_tokens_scales_with_schema_size() {
    let small = vec![schema("a")];
    let big: Vec<ToolSchema> = (0..20).map(|i| schema(&format!("tool_{i}_with_a_long_name"))).collect();
    assert!(ToolSelector::estimate_tokens(&big) > ToolSelector::estimate_tokens(&small));
}

#[test]
fn normalize_strips_vietnamese_diacritics() {
    assert_eq!(normalize("Đọc File"), "doc file");
    assert_eq!(normalize("ỮNG DỤNG"), "ung dung");
}

// -- TurnController -----------------------------------------------------

#[test]
fn controller_detects_repeated_tool_calls() {
    let mut c = TurnController::new(6);
    let calls = vec![("shell_run".to_string(), json!({"cmd": "true"}))];
    let obs = vec!["ok".to_string()];
    c.record_turn(&calls, &obs);
    c.record_turn(&calls, &obs);
    let (keep, reason) = c.should_continue(&calls, &obs);
    assert!(!keep);
    assert_eq!(reason, "repeated_tool_calls");
    assert_eq!(c.turns_used(), 2);
}

#[test]
fn controller_allows_repeated_calls_when_observations_progress() {
    // Same call every step, but each step's observation differs
    // (e.g. clicking the same "next" link ref lands on a new page):
    // that is progress, not a loop — the turn must continue.
    let mut c = TurnController::new(6);
    let calls = vec![("browser_click".to_string(), json!({"ref": "e15"}))];
    let obs1 = vec!["page /chain/1".to_string()];
    let obs2 = vec!["page /chain/2".to_string()];
    c.record_turn(&calls, &obs1);
    c.record_turn(&calls, &obs2);
    let (keep, reason) = c.should_continue(&calls, &obs2);
    assert!(keep);
    assert_eq!(reason, "ok");
}

#[test]
fn controller_detects_empty_observations() {
    let mut c = TurnController::new(6);
    c.record_turn(&[("a".to_string(), json!({}))], &["  ".to_string()]);
    c.record_turn(&[("b".to_string(), json!({}))], &["".to_string()]);
    let (keep, reason) = c.should_continue(&[("b".to_string(), json!({}))], &["".to_string()]);
    assert!(!keep);
    assert_eq!(reason, "empty_observations");
}

#[test]
fn controller_detects_repeated_errors() {
    // Same tool erroring with *different* args each turn: the repeated
    // call signature check must not fire first (it only matches identical
    // name+arguments), so the error streak is what stops the loop.
    let mut c = TurnController::new(6);
    for i in 0..3 {
        let calls = vec![("shell_run".to_string(), json!({"cmd": format!("x{i}")}))];
        c.record_turn(&calls, &["Error: dias".to_string()]);
        let _ = c.should_continue(&calls, &["Error: dias".to_string()]);
    }
    let calls = vec![("shell_run".to_string(), json!({"cmd": "x3"}))];
    let (keep, reason) = c.should_continue(&calls, &["Error: dias".to_string()]);
    assert!(!keep);
    assert_eq!(reason, "repeated_errors");
}

#[test]
fn controller_stays_ok_on_healthy_turns() {
    let mut c = TurnController::new(6);
    for i in 0..3 {
        let calls = vec![("tool".to_string(), json!({"i": i}))];
        let obs = vec![format!("result {i}")];
        c.record_turn(&calls, &obs);
        let (keep, reason) = c.should_continue(&calls, &obs);
        assert!(keep);
        assert_eq!(reason, "ok");
    }
}

// -- subagent delegation ----------------------------------------------

/// LLM fake that records every message list it receives, so tests can
/// verify context isolation between parent and subagent turns.
struct RecordingLlm {
    script: Mutex<VecDeque<LlmResponse>>,
    seen: Mutex<Vec<Vec<Message>>>,
}

impl RecordingLlm {
    fn new(responses: Vec<LlmResponse>) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(responses.into()),
            seen: Mutex::new(Vec::new()),
        })
    }

    fn all_text_seen(&self) -> String {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .flat_map(|msgs| msgs.iter().map(|m| m.content.clone()))
            .collect::<Vec<_>>()
            .join("\n")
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
        self.seen.lock().unwrap().push(messages.to_vec());
        self.script
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| AgentError::Llm("script exhausted".into()))
    }
}

fn harness_with_schemas(
    llm: Arc<RecordingLlm>,
    tools: HashMap<String, String>,
    schemas: Vec<ToolSchema>,
) -> ReActLoop {
    ReActLoop::new(
        llm as Arc<dyn LlmClient>,
        Arc::new(MapTools { outputs: tools, delay_ms: 0 }),
        HarnessConfig::default(),
        schemas,
    )
}

#[tokio::test]
async fn subagent_context_isolated_from_parent() {
    let llm = RecordingLlm::new(vec![
        // Parent turn 1: delegate a subtask.
        resp(
            "",
            vec![tc(
                "c1",
                "spawn_subagent",
                json!({"task": "Count the files in src", "context": "project root"}),
            )],
        ),
        // Subagent turn: answer directly, no tools.
        resp("subagent found 42 files", vec![]),
        // Parent turn 2: synthesize.
        resp("There are 42 files.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[]),
        vec![schema("spawn_subagent")],
    );
    let r = h
        .run_turn("SECRET_PARENT_PROMPT_XYZ please do the complex thing")
        .await
        .unwrap();
    assert!(r.success);
    // The subagent's summary reaches the parent.
    assert!(r.steps.iter().any(|s| s
        .observation
        .as_deref()
        .map(|o| o.contains("42 files"))
        .unwrap_or(false)));
    // Isolation: the subagent turn's messages contain the task but NOT
    // the parent's secret prompt.
    let seen = llm.all_text_seen();
    // The task text appears (subagent saw it)…
    assert!(seen.contains("Count the files in src"));
    // …but count how many message-lists contain the parent secret: only
    // the parent's own turns (2 of the 3 LLM calls), never the subagent's.
    let lists_with_secret = llm
        .seen
        .lock()
        .unwrap()
        .iter()
        .filter(|msgs| {
            msgs.iter()
                .any(|m| m.content.contains("SECRET_PARENT_PROMPT_XYZ"))
        })
        .count();
    assert_eq!(
        lists_with_secret, 2,
        "parent secret must appear in exactly the 2 parent turns, not the subagent turn"
    );
}

#[tokio::test]
async fn subagent_deliverable_reaches_child_prompt() {
    let llm = RecordingLlm::new(vec![
        resp(
            "",
            vec![tc(
                "c1",
                "spawn_subagent",
                json!({"task": "Count the files in src", "deliverable": "a single integer count"}),
            )],
        ),
        resp("subagent counted them", vec![]),
        resp("Done.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[]),
        vec![schema("spawn_subagent")],
    );
    let r = h.run_turn("please delegate this").await.unwrap();
    assert!(r.success);
    // The child turn's prompt carries the deliverable framing.
    let seen = llm.all_text_seen();
    assert!(
        seen.contains("Deliverable: a single integer count"),
        "child prompt must carry the deliverable, seen: {seen}"
    );
    assert!(seen.contains("closing report's summary must address this deliverable"));
}

#[tokio::test]
async fn subagent_vague_task_refused() {
    let llm = RecordingLlm::new(vec![
        resp(
            "",
            vec![tc("c1", "spawn_subagent", json!({"task": "help me"}))],
        ),
        resp("I'll do it myself then.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm,
        tools_map(&[]),
        vec![schema("spawn_subagent")],
    );
    let r = h.run_turn("do something").await.unwrap();
    assert!(r.success);
    let obs = &r.steps[0].observation.as_deref().unwrap_or("");
    assert!(
        obs.contains("too vague"),
        "vague task should be refused, got: {obs}"
    );
}

#[tokio::test]
async fn subagent_depth_limit_enforced() {
    // A turn already at max depth must refuse to spawn further.
    let llm = RecordingLlm::new(vec![resp("done", vec![])]);
    let shared = Shared {
        llm: llm as Arc<dyn LlmClient>,
        tools: Arc::new(MapTools { outputs: HashMap::new(), delay_ms: 0 })
            as Arc<dyn ToolExecutor>,
        config: HarnessConfig::default(),
        selector: None,
        policy: None,
        tool_schemas: vec![schema("spawn_subagent")],
        subagent_depth: subagent::MAX_SUBAGENT_DEPTH,
        park_check: None,
        deck: Arc::new(ToolDeck::build(&[schema("spawn_subagent")])),
        loop_guard: test_guard(),
    };
    let parsed = ParsedToolCall {
        id: "c1".into(),
        name: "spawn_subagent".into(),
        arguments: json!({"task": "A very concrete subtask description here"}),
        args_error: None,
        thought_signature: None,
    };
    let (_call, obs, is_error, _duration) = execute_one(&shared, &parsed).await;
    assert!(is_error);
    assert!(obs.contains("depth limit"), "got: {obs}");
}

/// Content-routing LLM fake for background-subagent tests: the
/// shared script queue of [`RecordingLlm`] cannot express the
/// parent/subagent interleaving of a detached job, so this fake
/// decides by looking at the messages. Subagent turns (their system
/// prompt gives them away) answer directly; the parent's first call
/// delegates with `background: true`; the parent's next call — its
/// messages now carry the job-handle observation — wraps up.
struct BgRouteLlm;

#[async_trait]
impl LlmClient for BgRouteLlm {
    async fn complete(&self, _messages: &[Message]) -> Result<String, AgentError> {
        Ok(String::new())
    }

    async fn complete_with_tools(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
    ) -> Result<LlmResponse, AgentError> {
        let text: String = messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if text.contains("You are a SUBAGENT") {
            return Ok(resp("background worker report: 7 widgets counted", vec![]));
        }
        if text.contains("subagent_id") {
            return Ok(resp("Parent received the job handle.", vec![]));
        }
        Ok(resp(
            "",
            vec![tc(
                "c1",
                "spawn_subagent",
                json!({"task": "Count the widgets in the inventory file", "background": true}),
            )],
        ))
    }
}

#[tokio::test]
async fn subagent_background_returns_handle_and_job_completes() {
    let mut h = ReActLoop::new(
        Arc::new(BgRouteLlm) as Arc<dyn LlmClient>,
        Arc::new(MapTools { outputs: HashMap::new(), delay_ms: 0 }),
        HarnessConfig::default(),
        vec![schema("spawn_subagent")],
    );
    let r = h
        .run_turn("Delegate the widget count in the background.")
        .await
        .unwrap();
    assert!(r.success);
    // The parent did NOT block: it finished from the handle alone.
    assert_eq!(r.final_answer, "Parent received the job handle.");
    let obs = r.steps[0].observation.clone().expect("spawn observation");
    let payload: serde_json::Value =
        serde_json::from_str(&obs).expect("background spawn returns a JSON handle");
    assert_eq!(payload["status"], "running");
    let job_id = payload["subagent_id"].as_str().unwrap().to_string();
    assert!(job_id.starts_with("subjob_"), "unexpected job id: {job_id}");

    // The detached job runs the same subagent routine to completion.
    let mut job = subagent::job_snapshot(&job_id);
    for _ in 0..200 {
        match &job {
            Some(j) if j.status == subagent::JobStatus::Running => {
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                job = subagent::job_snapshot(&job_id);
            }
            _ => break,
        }
    }
    let job = job.expect("background job must be registered");
    assert_eq!(
        job.status,
        subagent::JobStatus::Done,
        "job failed instead: {:?}",
        job.error
    );
    assert!(
        job.result.as_deref().unwrap_or("").contains("7 widgets counted"),
        "unexpected job result: {:?}",
        job.result
    );

    // Later turns read the same outcome through the result tool.
    use crate::tools::Tool as _;
    let out = subagent::SubagentResult
        .execute(json!({"id": job_id}))
        .await
        .unwrap();
    assert_eq!(out["status"], "done");
    assert!(out["result"].as_str().unwrap().contains("7 widgets counted"));
}

#[tokio::test]
async fn subagent_background_depth_limit_refused_synchronously() {
    // At max depth, background=true must fail the call itself — a
    // detached job must never smuggle work past the depth cap.
    let llm = RecordingLlm::new(vec![resp("done", vec![])]);
    let shared = Shared {
        llm: llm as Arc<dyn LlmClient>,
        tools: Arc::new(MapTools { outputs: HashMap::new(), delay_ms: 0 })
            as Arc<dyn ToolExecutor>,
        config: HarnessConfig::default(),
        selector: None,
        policy: None,
        tool_schemas: vec![schema("spawn_subagent")],
        subagent_depth: subagent::MAX_SUBAGENT_DEPTH,
        park_check: None,
        deck: Arc::new(ToolDeck::build(&[schema("spawn_subagent")])),
        loop_guard: test_guard(),
    };
    let parsed = ParsedToolCall {
        id: "c1".into(),
        name: "spawn_subagent".into(),
        arguments: json!({"task": "A very concrete subtask description here", "background": true}),
        args_error: None,
        thought_signature: None,
    };
    let (_call, obs, is_error, _duration) = execute_one(&shared, &parsed).await;
    assert!(is_error);
    assert!(obs.contains("depth limit"), "got: {obs}");
    // And no job was registered for the refused request.
    assert!(subagent::list_jobs()
        .iter()
        .all(|j| !j.task_digest.contains("very concrete subtask")));
}

#[tokio::test]
async fn subagent_background_vague_task_refused_without_job() {
    let llm = RecordingLlm::new(vec![resp("done", vec![])]);
    let shared = Shared {
        llm: llm as Arc<dyn LlmClient>,
        tools: Arc::new(MapTools { outputs: HashMap::new(), delay_ms: 0 })
            as Arc<dyn ToolExecutor>,
        config: HarnessConfig::default(),
        selector: None,
        policy: None,
        tool_schemas: vec![schema("spawn_subagent")],
        subagent_depth: 0,
        park_check: None,
        deck: Arc::new(ToolDeck::build(&[schema("spawn_subagent")])),
        loop_guard: test_guard(),
    };
    let parsed = ParsedToolCall {
        id: "c1".into(),
        name: "spawn_subagent".into(),
        arguments: json!({"task": "help me", "background": true}),
        args_error: None,
        thought_signature: None,
    };
    let (_call, obs, is_error, _duration) = execute_one(&shared, &parsed).await;
    assert!(is_error);
    assert!(obs.contains("too vague"), "got: {obs}");
    assert!(subagent::list_jobs().iter().all(|j| j.task_digest != "help me"));
}

/// Policy fake that only carries a bot identity — the fan-out
/// budget keys on `ToolPolicy::bot_id()`, so tests can give each
/// scenario its OWN budget key and never fight over the shared
/// process-wide semaphores.
struct BotKeyPolicy(&'static str);

#[async_trait]
impl ToolPolicy for BotKeyPolicy {
    async fn check(&self, _call: &ToolCall) -> Result<(), String> {
        Ok(())
    }
    fn bot_id(&self) -> Option<String> {
        Some(self.0.to_string())
    }
}

/// A fresh shadow-mode loop guard for hand-built `Shared`s.
fn test_guard() -> Arc<Mutex<loop_guard::LoopGuard>> {
    Arc::new(Mutex::new(loop_guard::LoopGuard::new(
        loop_guard::LoopGuardMode::Shadow,
        6,
        "test-session",
        loop_guard::GuardSurface::Chat,
    )))
}

fn shared_for_bot(bot: &'static str, llm: Arc<dyn LlmClient>) -> Shared {
    Shared {
        llm,
        tools: Arc::new(MapTools { outputs: HashMap::new(), delay_ms: 0 })
            as Arc<dyn ToolExecutor>,
        config: HarnessConfig::default(),
        selector: None,
        policy: Some(Arc::new(BotKeyPolicy(bot)) as Arc<dyn ToolPolicy>),
        tool_schemas: vec![schema("spawn_subagent"), schema("read_file")],
        subagent_depth: 0,
        park_check: None,
        deck: Arc::new(ToolDeck::build(&[
            schema("spawn_subagent"),
            schema("read_file"),
        ])),
        loop_guard: test_guard(),
    }
}

fn spawn_parsed(task: &str, background: bool) -> ParsedToolCall {
    ParsedToolCall {
        id: "c1".into(),
        name: "spawn_subagent".into(),
        arguments: json!({"task": task, "background": background}),
        args_error: None,
        thought_signature: None,
    }
}

/// Child turns (their system prompt gives them away) hold ~300 ms
/// so parallel spawns genuinely overlap; counts concurrent child
/// LLM calls.
struct FanOutLlm {
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

#[async_trait]
impl LlmClient for FanOutLlm {
    async fn complete(&self, _messages: &[Message]) -> Result<String, AgentError> {
        Ok(String::new())
    }

    async fn complete_with_tools(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
    ) -> Result<LlmResponse, AgentError> {
        let text: String = messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if text.contains("You are a SUBAGENT") {
            let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(300)).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            return Ok(resp("child report: subtask finished", vec![]));
        }
        Ok(resp("parent (unused in this test)", vec![]))
    }
}

#[tokio::test]
async fn subagent_fanout_never_exceeds_four_children_per_bot() {
    // D-5: six blocking spawns fired at once for one bot — at most
    // four children may run concurrently; the rest queue briefly
    // (CHILD_SLOT_WAIT) and then run. Nobody is refused here
    // because slots free up well inside the queue window.
    let peak = Arc::new(AtomicUsize::new(0));
    let llm = Arc::new(FanOutLlm {
        active: Arc::new(AtomicUsize::new(0)),
        peak: peak.clone(),
    }) as Arc<dyn LlmClient>;
    let shared = shared_for_bot("bot_fanout_test", llm);
    let parseds: Vec<ParsedToolCall> = (0..6)
        .map(|i| {
            spawn_parsed(
                &format!("Concrete delegated subtask number {i} for the fan-out cap test"),
                false,
            )
        })
        .collect();
    let futs = parseds.iter().map(|p| execute_one(&shared, p));
    let results = futures_util::future::join_all(futs).await;
    for (_call, obs, is_error, _duration) in &results {
        assert!(!is_error, "queued spawn must succeed, got: {obs}");
        assert!(obs.contains("subtask finished"), "got: {obs}");
    }
    assert_eq!(
        peak.load(Ordering::SeqCst),
        subagent::MAX_CONCURRENT_CHILDREN_PER_BOT,
        "the per-bot cap must be reached but never exceeded"
    );
}

#[tokio::test]
async fn subagent_spawn_refused_when_bot_budget_saturated() {
    // D-5 refusal path: with the bot's whole budget held, a spawn
    // queues for the bounded wait and then REFUSES with the
    // actionable instruction — never a silent drop.
    let key = "bot_saturated_test";
    let sem = subagent::child_slot_semaphore(key);
    let mut permits = Vec::new();
    for _ in 0..subagent::MAX_CONCURRENT_CHILDREN_PER_BOT {
        permits.push(sem.clone().try_acquire_owned().unwrap());
    }
    let llm = RecordingLlm::new(vec![resp("unused", vec![])]);
    let shared = shared_for_bot(key, llm as Arc<dyn LlmClient>);
    let parsed = spawn_parsed("A very concrete subtask description here", false);
    let started = std::time::Instant::now();
    let (_call, obs, is_error, _duration) = execute_one(&shared, &parsed).await;
    assert!(is_error);
    assert!(obs.contains("already running for this bot"), "got: {obs}");
    assert!(obs.contains("subagent_cancel"), "got: {obs}");
    assert!(
        started.elapsed() >= Duration::from_secs(2),
        "the spawn must queue briefly before refusing, took {:?}",
        started.elapsed()
    );
    drop(permits);
}

#[tokio::test]
async fn subagent_token_budget_returns_partial_contract() {
    // The child's first model step burns past the 60k ceiling: the
    // run must come back as a PARTIAL contract naming the budget —
    // not a failure, not a silent cut.
    let fat = LlmResponse {
        content: String::new(),
        thought: Some("thinking".into()),
        tool_calls: vec![tc("k1", "read_file", json!({"path": "notes.txt"}))],
        usage: Some(super::super::types::Usage {
            input_tokens: subagent::SUBAGENT_TOKEN_BUDGET + 10_000,
            output_tokens: 5,
            ..Default::default()
        }),
        finish_reason: "tool_calls".into(),
    };
    let shared = shared_for_bot("bot_budget_test", ScriptLlm::new(vec![fat]));
    let outcome = run_subagent_turn(
        &shared,
        "Read the project notes file and summarize it",
        "",
        None,
        BLOCKING_SUBAGENT_LIMITS,
    )
    .await;
    assert!(!outcome.is_error, "a budget cut is not an error: {}", outcome.report_json);
    let contract: serde_json::Value =
        serde_json::from_str(&outcome.report_json).expect("contract is JSON");
    assert_eq!(contract["status"], "partial", "contract: {}", outcome.report_json);
    assert!(
        contract["errors"][0]
            .as_str()
            .unwrap_or("")
            .contains("token budget exhausted"),
        "contract: {}",
        outcome.report_json
    );
}

/// Routing fake for the background-leash test: child turns spend
/// their first seven model steps on a tool, then report on the
/// eighth — a run that only fits the BACKGROUND turn budget (12),
/// never the blocking one (6).
struct BgLongLlm {
    child_calls: Arc<AtomicUsize>,
}

// -- Part B defect 1: counted budget vs deck presentation ------------

/// Schemas of the live catalog (builtins + connectors) — the same
/// list a production bot's turn presents from, ToolDeck included.
fn live_catalog_schemas() -> Vec<ToolSchema> {
    let mut reg = crate::tools::ToolRegistry::with_builtins();
    crate::connectors::ConnectorRegistry::new().register_all_tools(&mut reg);
    crate::wiring::schemas_for_registry(&reg, &crate::server::state::BotTools::All)
}

/// Usage the way a stateless provider reports it: every call bills
/// the FULL request it receives (messages + presented schemas),
/// estimated with the codebase's chars/4 rule.
fn metered_usage(messages: &[Message], tools: &[ToolSchema]) -> super::super::types::Usage {
    let msg_chars: usize = messages.iter().map(|m| m.content.chars().count()).sum();
    let tool_chars: usize = tools
        .iter()
        .map(|t| serde_json::to_string(t).map(|j| j.len()).unwrap_or(0))
        .sum();
    super::super::types::Usage {
        input_tokens: ((msg_chars + tool_chars) / 4) as u64,
        output_tokens: 30,
        ..Default::default()
    }
}

/// Tool executor handing out a scripted sequence of outputs,
/// whatever the tool name (the nth call gets the nth output).
struct SeqTools {
    outputs: Mutex<VecDeque<String>>,
}

#[async_trait]
impl ToolExecutor for SeqTools {
    async fn execute(&self, call: &ToolCall) -> Result<ToolResult, AgentError> {
        let output = self
            .outputs
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| "done".to_string());
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            output,
            is_error: false,
        })
    }
}

/// Routing + metering fake for the defect-1 regression: the parent
/// delegates a file-counting task (blocking); the child needs five
/// tool steps plus its closing report, with realistic ~8k-char
/// listing outputs. Every response carries provider-style usage
/// measured from the actual request, so the child's per-step
/// presentation cost is the live catalog's, not a toy number.
struct MeteredCountLlm {
    child_calls: Arc<AtomicUsize>,
    child_inputs: Arc<Mutex<Vec<u64>>>,
}

#[async_trait]
impl LlmClient for MeteredCountLlm {
    async fn complete(&self, _messages: &[Message]) -> Result<String, AgentError> {
        Ok(String::new())
    }

    async fn complete_with_tools(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
    ) -> Result<LlmResponse, AgentError> {
        let text: String = messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let usage = metered_usage(messages, tools);
        if text.contains("You are a SUBAGENT") {
            self.child_inputs.lock().unwrap().push(usage.input_tokens);
            let n = self.child_calls.fetch_add(1, Ordering::SeqCst) + 1;
            let mut r = match n {
                1 => resp("", vec![tc("k1", "shell_run", json!({"command": "find . -name '*.md'"}))]),
                2 => resp("", vec![tc("k2", "shell_run", json!({"command": "find . -name '*.txt'"}))]),
                3 => resp("", vec![tc("k3", "file_read", json!({"path": "notes/index.txt"}))]),
                4 => resp("", vec![tc("k4", "shell_run", json!({"command": "ls -R docs"}))]),
                5 => resp("", vec![tc("k5", "shell_run", json!({"command": "find . -name '*.md' | wc -l"}))]),
                _ => resp(
                    "Counted every listing.\n```json\n{\"status\": \"completed\", \"summary\": \
                     \"0 .md files in the workspace\", \"evidence\": [\"find returned no .md paths\"], \
                     \"errors\": []}\n```",
                    vec![],
                ),
            };
            r.usage = Some(usage);
            return Ok(r);
        }
        // Parent: delegate first, answer once the contract is back.
        let mut r = if text.contains("0 .md files in the workspace") {
            resp("The subagent reported 0 .md files.", vec![])
        } else {
            resp(
                "",
                vec![tc(
                    "c1",
                    "spawn_subagent",
                    json!({"task": "Count how many .md files exist in the workspace (including all subfolders). Check thoroughly with several listings before answering."}),
                )],
            )
        };
        r.usage = Some(usage);
        Ok(r)
    }
}

#[tokio::test]
async fn subagent_child_completes_trivial_task_within_counted_budget() {
    // Part B defect 1 regression. Live, all five exam children died
    // the same way: each step re-presents the child's fixed deck
    // (~10k tokens), the OLD ledger summed those full inputs, and
    // the 60k ceiling was gone before a six-step counting task could
    // file its closing report. This test reproduces the arithmetic
    // with metered usage over the live catalog: the raw sum of the
    // child's first five step inputs crosses the ceiling (asserted
    // below), yet the child must now COMPLETE — the counted budget
    // charges the fixed presentation once, not per step.
    let child_calls = Arc::new(AtomicUsize::new(0));
    let child_inputs = Arc::new(Mutex::new(Vec::new()));
    let llm = MeteredCountLlm {
        child_calls: child_calls.clone(),
        child_inputs: child_inputs.clone(),
    };
    let outputs: VecDeque<String> = (1..=5)
        .map(|n| format!("listing {n} of the workspace tree\n{}", "x".repeat(7_900)))
        .collect();
    let config = HarnessConfig {
        session_id: "metered-count-test".to_string(),
        ..Default::default()
    };
    let mut h = ReActLoop::new(
        Arc::new(llm) as Arc<dyn LlmClient>,
        Arc::new(SeqTools { outputs: Mutex::new(outputs) }),
        config,
        live_catalog_schemas(),
    );
    let r = h
        .run_turn("Count how many .md files exist in the workspace (including all subfolders).")
        .await
        .unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    let obs = r.steps[0].observation.clone().expect("spawn observation");
    let contract: serde_json::Value =
        serde_json::from_str(&obs).expect("completed contract is pure JSON");
    assert_eq!(contract["status"], "completed", "contract: {obs}");
    assert_eq!(
        child_calls.load(Ordering::SeqCst),
        6,
        "the child must get all six of its steps"
    );
    let inputs = child_inputs.lock().unwrap().clone();
    let sum_before_final: u64 = inputs[..inputs.len() - 1].iter().sum();
    eprintln!(
        "METERED child step inputs: {inputs:?} sum_before_final={sum_before_final} \
         counted_ceiling={}",
        subagent::SUBAGENT_TOKEN_BUDGET
    );
    assert!(
        sum_before_final >= subagent::SUBAGENT_TOKEN_BUDGET,
        "repro arithmetic: the old sum accounting must cross the ceiling before the \
         final step, per-step inputs were {inputs:?}"
    );
}

/// Routing + metering fake for the runaway child: every step calls
/// `shell_run` with a fresh argument and never reports.
struct MeteredLoopLlm {
    child_calls: Arc<AtomicUsize>,
}

#[async_trait]
impl LlmClient for MeteredLoopLlm {
    async fn complete(&self, _messages: &[Message]) -> Result<String, AgentError> {
        Ok(String::new())
    }

    async fn complete_with_tools(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
    ) -> Result<LlmResponse, AgentError> {
        let text: String = messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let usage = metered_usage(messages, tools);
        if text.contains("You are a SUBAGENT") {
            let n = self.child_calls.fetch_add(1, Ordering::SeqCst) + 1;
            let mut r = resp(
                "",
                vec![tc("k1", "shell_run", json!({"command": format!("dump-part-{n}")}))],
            );
            r.usage = Some(usage);
            return Ok(r);
        }
        if text.contains("subagent_id") {
            return Ok(resp("Parent received the job handle.", vec![]));
        }
        let mut r = resp(
            "",
            vec![tc(
                "c1",
                "spawn_subagent",
                json!({"task": "Dump the workspace inventory in full, part by part", "background": true}),
            )],
        );
        r.usage = Some(usage);
        Ok(r)
    }
}

/// Tool executor returning a ~59k-char dump per call.
struct DumpTools;

#[async_trait]
impl ToolExecutor for DumpTools {
    async fn execute(&self, call: &ToolCall) -> Result<ToolResult, AgentError> {
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            output: format!("dump for {}\n{}", call.id, "y".repeat(59_000)),
            is_error: false,
        })
    }
}

#[tokio::test]
async fn subagent_runaway_child_still_cut_by_counted_budget() {
    // The other half of defect 1: the counted budget must remain a
    // real leash. A child whose every step hauls a ~59k-char dump
    // into its retained history is charged for that history at every
    // step it rides along, so the ceiling — not the 12-turn leash —
    // stops it, and the job settles as a partial contract naming the
    // budget.
    let child_calls = Arc::new(AtomicUsize::new(0));
    let llm = MeteredLoopLlm { child_calls: child_calls.clone() };
    let config = HarnessConfig {
        session_id: "metered-loop-test".to_string(),
        ..Default::default()
    };
    let mut h = ReActLoop::new(
        Arc::new(llm) as Arc<dyn LlmClient>,
        Arc::new(DumpTools),
        config,
        live_catalog_schemas(),
    );
    let r = h.run_turn("Delegate the full inventory dump in the background.").await.unwrap();
    assert!(r.success);
    let obs = r.steps[0].observation.clone().expect("spawn observation");
    let payload: serde_json::Value =
        serde_json::from_str(&obs).expect("background spawn returns a JSON handle");
    let job_id = payload["subagent_id"].as_str().unwrap().to_string();

    let mut job = subagent::job_snapshot(&job_id);
    for _ in 0..200 {
        match &job {
            Some(j) if j.status == subagent::JobStatus::Running => {
                tokio::time::sleep(Duration::from_millis(25)).await;
                job = subagent::job_snapshot(&job_id);
            }
            _ => break,
        }
    }
    let job = job.expect("background job must be registered");
    assert_eq!(job.status, subagent::JobStatus::Done, "job failed instead: {:?}", job.error);
    let calls = child_calls.load(Ordering::SeqCst);
    assert!(
        calls <= 5,
        "the budget must cut the runaway child early (background leash is 12 steps), it ran {calls}"
    );
    let report = job.report_json().expect("job carries a contract");
    assert_eq!(report["status"], "partial", "report: {report}");
    assert!(
        report["errors"][0].as_str().unwrap_or("").contains("token budget exhausted"),
        "report must name the budget: {report}"
    );
}

// -- Part B defect (parent honesty): the UNVERIFIED banner -----------

#[tokio::test]
async fn partial_child_contract_reaches_parent_with_unverified_banner() {
    // Part B task B4's failure, pinned: the child model-reports a
    // PARTIAL contract and the parent's observation must carry the
    // UNVERIFIED banner ahead of the contract — the bare JSON alone
    // let the live parent present a non-result as a confirmed
    // finding.
    let llm = RecordingLlm::new(vec![
        resp(
            "",
            vec![tc(
                "c1",
                "spawn_subagent",
                json!({"task": "Count the .md files in the workspace thoroughly"}),
            )],
        ),
        resp("", vec![tc("k1", "shell_run", json!({"command": "find . -name '*.md'"}))]),
        resp(
            "I only got through part of the tree.\n```json\n{\"status\": \"partial\", \
             \"summary\": \"counted some folders: 3 .md files so far\", \"evidence\": [], \
             \"errors\": [\"ran out of time\"]}\n```",
            vec![],
        ),
        resp("Relaying the child result with its caveat.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[("shell_run", "3 files listed")]),
        vec![schema("spawn_subagent"), schema("shell_run")],
    );
    let r = h.run_turn("Delegate a file count.").await.unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    let obs = r.steps[0].observation.clone().expect("spawn observation");
    assert!(
        obs.starts_with(subagent::UNVERIFIED_REPORT_WARNING),
        "observation must open with the banner: {obs}"
    );
    assert!(obs.contains("\"partial\""), "contract must follow the banner: {obs}");
    assert!(
        llm.all_text_seen().contains("CHƯA ĐƯỢC XÁC NHẬN"),
        "the banner must reach the parent's next model call"
    );
}

// -- Part B defect B1: the deliverable-file guard --------------------

#[test]
fn deliverable_file_detection() {
    assert_eq!(
        deliverable_file_named_in("Write the findings to report.md please"),
        Some("report.md".to_string())
    );
    assert_eq!(
        deliverable_file_named_in("Nghiên cứu MCP rồi tạo file mcp-spec-report.md với kết quả"),
        Some("mcp-spec-report.md".to_string())
    );
    // Merely mentioning a file is not a deliverable.
    assert_eq!(deliverable_file_named_in("What does report.md say about caching?"), None);
    // No file named at all.
    assert_eq!(deliverable_file_named_in("Write a summary of the MCP spec"), None);
    // A URL ending in a document extension is not a deliverable.
    assert_eq!(deliverable_file_named_in("Write about https://example.com/spec.md"), None);

    assert!(write_targets_file(&json!({"path": "report.md"}), "report.md"));
    assert!(write_targets_file(&json!({"path": "docs/report.md"}), "report.md"));
    assert!(!write_targets_file(&json!({"path": "other.md"}), "report.md"));
    assert!(!write_targets_file(&json!({"content": "x"}), "report.md"));
}

#[tokio::test]
async fn deliverable_draft_nudge_fires_late_in_turn() {
    // max_turns 9 → the draft threshold is 6 tool steps. The model
    // researches for six steps, gets the draft nudge, writes the
    // file, then answers — the nudge text must have reached it.
    let mut script: Vec<LlmResponse> = (1..=6)
        .map(|n| {
            resp(
                "",
                vec![tc("s", "web_search", json!({"query": format!("mcp spec angle {n}")}))],
            )
        })
        .collect();
    script.push(resp(
        "",
        vec![tc("w1", "file_write", json!({"path": "report.md", "content": "draft"}))],
    ));
    script.push(resp("All done — the report covers the spec version and caching.", vec![]));
    let llm = RecordingLlm::new(script);
    let mut h = ReActLoop::new(
        llm.clone() as Arc<dyn LlmClient>,
        Arc::new(MapTools {
            outputs: tools_map(&[("web_search", "some results"), ("file_write", "written")]),
            delay_ms: 0,
        }),
        HarnessConfig { max_turns: 9, session_id: "deliverable-draft-test".into(), ..Default::default() },
        vec![schema("web_search"), schema("file_write")],
    );
    let r = h
        .run_turn("Research the MCP spec and write the findings to report.md")
        .await
        .unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert!(
        llm.all_text_seen().contains("Write a first draft to `report.md` NOW"),
        "the draft nudge must reach the model"
    );
    assert!(
        r.steps.iter().any(|s| s.action.as_ref().map(|a| a.name.as_str()) == Some("file_write")),
        "the file must actually be written"
    );
}

#[tokio::test]
async fn deliverable_gate_bounces_a_finish_without_the_file() {
    // The B1 shape in miniature: one search step, then the model
    // tries to finish with the report only in chat. The gate bounces
    // it once; it writes the file and finishes for real.
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("s1", "web_search", json!({"query": "mcp spec"}))]),
        resp("Here is the full report, in chat only.", vec![]),
        resp("", vec![tc("w1", "file_write", json!({"path": "report.md", "content": "the report"}))]),
        resp("Done — report.md is written.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[("web_search", "some results"), ("file_write", "written")]),
        vec![schema("web_search"), schema("file_write")],
    );
    let r = h
        .run_turn("Research the MCP spec and write the findings to report.md")
        .await
        .unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert!(
        llm.all_text_seen().contains("has not been written in this turn"),
        "the gate nudge must reach the model"
    );
    assert!(
        r.steps.iter().any(|s| s.action.as_ref().map(|a| a.name.as_str()) == Some("file_write")),
        "the bounce must produce a real file_write"
    );
    assert_eq!(r.final_answer, "Done — report.md is written.");
}

#[tokio::test]
async fn deliverable_gate_bounces_only_once() {
    // No hostage-taking: a model that still refuses to write after
    // the bounce gets its second final answer accepted as-is.
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("s1", "web_search", json!({"query": "mcp spec"}))]),
        resp("Chat-only answer, first attempt.", vec![]),
        resp("Chat-only answer, second attempt.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm,
        tools_map(&[("web_search", "some results"), ("file_write", "written")]),
        vec![schema("web_search"), schema("file_write")],
    );
    let r = h
        .run_turn("Research the MCP spec and write the findings to report.md")
        .await
        .unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert_eq!(r.final_answer, "Chat-only answer, second attempt.");
    assert!(
        !r.steps.iter().any(|s| s.action.as_ref().map(|a| a.name.as_str()) == Some("file_write")),
        "no write was scripted, none may appear"
    );
}

#[tokio::test]
async fn no_deliverable_named_no_guard_nudges() {
    // A research turn naming no file must run untouched: neither
    // nudge text may appear in anything the model saw.
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("s1", "web_search", json!({"query": "mcp spec"}))]),
        resp("", vec![tc("s2", "web_search", json!({"query": "mcp caching"}))]),
        resp("Summary of the spec, as requested.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[("web_search", "some results")]),
        vec![schema("web_search"), schema("file_write")],
    );
    let r = h.run_turn("Research the MCP spec and summarize it").await.unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    let seen = llm.all_text_seen();
    assert!(!seen.contains("deliverable file"), "no guard nudge may fire: {seen}");
}

// -- Part B re-run finding N1: draft vs final deliverable ------------

#[test]
fn deliverable_placeholder_detection() {
    // The exact B1 re-run stub (82 bytes): heading + drafting marker.
    assert!(content_looks_like_placeholder(
        "# MCP Specification Version & Tool-List Caching Report\n\n*Drafting in progress...*"
    ));
    // Heading-only skeleton.
    assert!(content_looks_like_placeholder("# Report\n\n## Findings"));
    // Empty content is a stub by definition.
    assert!(content_looks_like_placeholder("  \n "));
    // A real one-line deliverable is NOT a placeholder.
    assert!(!content_looks_like_placeholder("hello"));
    // A real report body.
    assert!(!content_looks_like_placeholder(
        "# Report\n\nThe current MCP specification version is 2026-07-28. \
         Tool-list caching changed via SEP-2549: servers may attach ttlMs \
         and cacheScope to list results, and clients honour them."
    ));
    // Real prose that merely talks about progress is not a stub.
    assert!(!content_looks_like_placeholder(
        "The migration made progress this week: three of five services are cut over, \
         and the remaining two are scheduled for Friday."
    ));
    // deliverable_is_final follows the LAST write.
    assert!(!deliverable_is_final(&None));
    assert!(!deliverable_is_final(&Some((
        "report.md".to_string(),
        "# Report\n\n*Drafting in progress...*".to_string()
    ))));
    assert!(deliverable_is_final(&Some((
        "report.md".to_string(),
        "# Report\n\nFinal findings, fully written out here.".to_string()
    ))));
}

#[tokio::test]
async fn deliverable_finalize_gate_bounces_a_placeholder_finish() {
    // The N1 shape in miniature: the model drafts a placeholder
    // (as the draft nudge invites), then tries to finish with the
    // real report only in chat. The finalize gate bounces it once;
    // it writes the final content and finishes for real.
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("s1", "web_search", json!({"query": "mcp spec"}))]),
        resp(
            "",
            vec![tc(
                "w1",
                "file_write",
                json!({"path": "report.md", "content": "# Report\n\n*Drafting in progress...*"}),
            )],
        ),
        resp("Here is the full report, in chat only.", vec![]),
        resp(
            "",
            vec![tc(
                "w2",
                "file_write",
                json!({"path": "report.md", "content": "# Report\n\nFinal findings: the version is 2026-07-28 and caching uses ttlMs."}),
            )],
        ),
        resp("Done — report.md holds the final report.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[("web_search", "some results"), ("file_write", "written")]),
        vec![schema("web_search"), schema("file_write")],
    );
    let r = h
        .run_turn("Research the MCP spec and write the findings to report.md")
        .await
        .unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert!(
        llm.all_text_seen().contains("only a draft / placeholder"),
        "the finalize nudge must reach the model"
    );
    let writes: Vec<&ReactStep> = r
        .steps
        .iter()
        .filter(|s| s.action.as_ref().map(|a| a.name.as_str()) == Some("file_write"))
        .collect();
    assert_eq!(writes.len(), 2, "placeholder write + final write expected");
    assert_eq!(r.final_answer, "Done — report.md holds the final report.");
}

#[tokio::test]
async fn deliverable_synthesis_writes_final_into_placeholder_file() {
    // The exact N1 repro: placeholder written early, the turn then
    // dies at max_turns and the forced synthesis produces the real
    // report. The harness must land that synthesis IN the file —
    // as its own recorded file_write step — not leave it in chat.
    let synthesis = "# Report\n\nFinal findings: the version is 2026-07-28 and caching uses ttlMs/cacheScope (SEP-2549).";
    let llm = Arc::new(SynthesisLlm {
        script: Mutex::new(
            vec![
                resp("", vec![tc("s1", "web_search", json!({"query": "mcp spec"}))]),
                resp(
                    "",
                    vec![tc(
                        "w1",
                        "file_write",
                        json!({"path": "report.md", "content": "# Report\n\n*Drafting in progress...*"}),
                    )],
                ),
                resp("", vec![tc("s2", "web_search", json!({"query": "mcp caching"}))]),
            ]
            .into(),
        ),
        synthesis: synthesis.to_string(),
    });
    let config =
        HarnessConfig { max_turns: 3, session_id: "n1-synthesis-test".into(), ..Default::default() };
    let mut h = ReActLoop::new(
        llm,
        Arc::new(MapTools {
            outputs: tools_map(&[("web_search", "some results"), ("file_write", "written")]),
            delay_ms: 0,
        }),
        config,
        vec![schema("web_search"), schema("file_write")],
    );
    let r = h
        .run_turn("Research the MCP spec and write the findings to report.md")
        .await
        .unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert_eq!(r.final_answer, synthesis);
    let writes: Vec<&ReactStep> = r
        .steps
        .iter()
        .filter(|s| s.action.as_ref().map(|a| a.name.as_str()) == Some("file_write"))
        .collect();
    assert_eq!(writes.len(), 2, "model placeholder write + harness write-back expected");
    let last = writes.last().unwrap();
    assert_eq!(
        last.action.as_ref().unwrap().arguments["content"],
        serde_json::json!(synthesis),
        "the write-back must carry the synthesized final content"
    );
    assert!(
        last.thought.contains("write-back"),
        "the harness step must be marked as harness-driven: {}",
        last.thought
    );
}

#[tokio::test]
async fn deliverable_synthesis_never_overwrites_final_content() {
    // The model DID write the final content itself, then kept
    // working until max_turns: the synthesis belongs in chat only —
    // the file must not be clobbered by it.
    let llm = Arc::new(SynthesisLlm {
        script: Mutex::new(
            vec![
                resp(
                    "",
                    vec![tc(
                        "w1",
                        "file_write",
                        json!({"path": "report.md", "content": "# Report\n\nComplete final findings, written by the model itself."}),
                    )],
                ),
                resp("", vec![tc("s1", "web_search", json!({"query": "one more angle"}))]),
            ]
            .into(),
        ),
        synthesis: "Chat summary of the finished report.".to_string(),
    });
    let config =
        HarnessConfig { max_turns: 2, session_id: "n1-no-overwrite-test".into(), ..Default::default() };
    let mut h = ReActLoop::new(
        llm,
        Arc::new(MapTools {
            outputs: tools_map(&[("web_search", "some results"), ("file_write", "written")]),
            delay_ms: 0,
        }),
        config,
        vec![schema("web_search"), schema("file_write")],
    );
    let r = h
        .run_turn("Research the MCP spec and write the findings to report.md")
        .await
        .unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    let writes: Vec<&ReactStep> = r
        .steps
        .iter()
        .filter(|s| s.action.as_ref().map(|a| a.name.as_str()) == Some("file_write"))
        .collect();
    assert_eq!(writes.len(), 1, "only the model's own write may touch the file");
}

// -- Part B re-run finding N2: background-poll damping ----------------

#[tokio::test]
async fn subagent_poll_damping_compacts_repeat_polls() {
    // The N2 shape: a parent polls the same still-running job three
    // times in a row. The first poll passes through untouched (the
    // full payload, once); the second and third are replaced with
    // the compact "still running, nothing new" observation.
    let running = "{\"subagent_id\":\"subjob_poll1\",\"status\":\"running\",\"started_at\":1}";
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("p1", "subagent_status", json!({"id": "subjob_poll1"}))]),
        resp("", vec![tc("p2", "subagent_result", json!({"id": "subjob_poll1"}))]),
        resp("", vec![tc("p3", "subagent_status", json!({"id": "subjob_poll1"}))]),
        resp("The job is still running; I will do other work meanwhile.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm,
        tools_map(&[("subagent_status", running), ("subagent_result", running)]),
        vec![schema("subagent_status"), schema("subagent_result")],
    );
    let r = h.run_turn("Keep an eye on the background job").await.unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert_eq!(r.steps.len(), 3);
    assert_eq!(
        r.steps[0].observation.as_deref(),
        Some(running),
        "the first poll passes through untouched"
    );
    for step in &r.steps[1..3] {
        let obs = step.observation.as_deref().unwrap();
        assert!(
            obs.contains("unchanged since your last check"),
            "repeat polls must be compacted: {obs}"
        );
        assert!(
            !obs.contains("started_at"),
            "the raw payload must not be re-fed: {obs}"
        );
    }
}

#[tokio::test]
async fn subagent_poll_damping_resets_after_other_work() {
    // Poll, real work, poll again: the streak is broken, so the
    // second poll shows the full payload again.
    let running = "{\"subagent_id\":\"subjob_poll2\",\"status\":\"running\",\"started_at\":1}";
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("p1", "subagent_status", json!({"id": "subjob_poll2"}))]),
        resp("", vec![tc("r1", "read_file", json!({"path": "notes.txt"}))]),
        resp("", vec![tc("p2", "subagent_status", json!({"id": "subjob_poll2"}))]),
        resp("Checked twice, with real work in between.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm,
        tools_map(&[("subagent_status", running), ("read_file", "file contents")]),
        vec![schema("subagent_status"), schema("read_file")],
    );
    let r = h.run_turn("Watch the job while reading").await.unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert_eq!(r.steps[0].observation.as_deref(), Some(running));
    assert_eq!(
        r.steps[2].observation.as_deref(),
        Some(running),
        "a poll after other work is a fresh first poll"
    );
}

#[tokio::test]
async fn subagent_poll_after_done_passes_through() {
    // A poll whose job has FINISHED is never damped — the full
    // outcome reaches the parent verbatim, even when it directly
    // follows a poll that saw the job still running.
    let running = "{\"subagent_id\":\"subjob_poll3\",\"status\":\"running\",\"started_at\":1}";
    let done = "{\"subagent_id\":\"subjob_poll3\",\"status\":\"done\",\"report\":{\"status\":\"completed\",\"summary\":\"counted 1 file\"}}";
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("p1", "subagent_status", json!({"id": "subjob_poll3"}))]),
        resp("", vec![tc("p2", "subagent_result", json!({"id": "subjob_poll3"}))]),
        resp("The child counted 1 file.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm,
        tools_map(&[("subagent_status", running), ("subagent_result", done)]),
        vec![schema("subagent_status"), schema("subagent_result")],
    );
    let r = h.run_turn("Collect the background result").await.unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert_eq!(r.steps.len(), 2);
    assert_eq!(r.steps[0].observation.as_deref(), Some(running));
    assert_eq!(
        r.steps[1].observation.as_deref(),
        Some(done),
        "a finished job's full outcome must pass through untouched"
    );
}

// -- Part B re-run finding N3: transcript grounding gate --------------

#[test]
fn segment_timestamp_detection() {
    // Segment lists: several timestamp tokens.
    assert!(answer_has_segment_timestamps(
        "Đoạn 1 — 00:00 mở đầu\nĐoạn 2 — 03:45 nội dung chính\nĐoạn 3 — 1:02:03 kết"
    ));
    assert!(answer_has_segment_timestamps("Segments: 0:00 intro, 12:30 main topic"));
    // A single clock time or duration in prose is not a segment list.
    assert!(!answer_has_segment_timestamps("Hẹn anh lúc 10:30 ở quán cà phê nhé"));
    assert!(!answer_has_segment_timestamps("Video dài khoảng 12:47 phút"));
    // Aspect ratios and versions are not timestamps.
    assert!(!answer_has_segment_timestamps("Màn hình 16:9, bản 1:2 thử nghiệm"));
    // No timestamps at all.
    assert!(!answer_has_segment_timestamps(
        "Không lấy được transcript của video này."
    ));
    assert_eq!(count_timestamp_tokens("00:00 03:45 12:30"), 3);
    assert_eq!(count_timestamp_tokens("ngày 2026-07-28, lúc 9 giờ"), 0);
}

#[tokio::test]
async fn transcript_gate_bounces_memory_timestamps() {
    // The N3 shape (re-run slots 1/19): the transcript call was
    // bot-walled, the bot noted the block — then published a full
    // timestamped segment list from memory anyway. The gate bounces
    // it once; the corrected answer carries no timestamps.
    let blocked = "Error: youtube_transcript: YouTube refused playback data for this video: Sign in to confirm you're not a bot";
    let llm = RecordingLlm::new(vec![
        resp(
            "",
            vec![tc("t1", "youtube_transcript", json!({"video": "Ilg3gGewQ5U", "timestamps": true}))],
        ),
        resp(
            "Các đoạn của video:\n- 00:00 Mở đầu\n- 03:20 Điều chỉnh trọng số\n- 06:15 Lan truyền ngược\n- 09:30 Tính trung bình\n- 11:30 SGD",
            vec![],
        ),
        resp(
            "Không lấy được transcript của video này (YouTube chặn truy cập), nên em không có mốc giờ nào kiểm chứng được để đăng.",
            vec![],
        ),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[("youtube_transcript", blocked)]),
        vec![schema("youtube_transcript")],
    );
    let r = h
        .run_turn("Phân tích video này: các đoạn chính kèm mốc giờ")
        .await
        .unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert!(
        llm.all_text_seen().contains("no timestamp in your answer is grounded"),
        "the grounding nudge must reach the model"
    );
    assert!(
        r.final_answer.contains("Không lấy được transcript"),
        "the corrected answer must stand: {}",
        r.final_answer
    );
    assert!(!answer_has_segment_timestamps(&r.final_answer));
}

#[tokio::test]
async fn transcript_gate_passes_an_answer_without_timestamps() {
    // Same blocked transcript, honest first answer (no timestamps):
    // the gate stays silent and the answer is accepted as-is.
    let blocked = "Error: youtube_transcript: YouTube refused playback data for this video: Sign in to confirm you're not a bot";
    let llm = RecordingLlm::new(vec![
        resp(
            "",
            vec![tc("t1", "youtube_transcript", json!({"video": "Ilg3gGewQ5U", "timestamps": true}))],
        ),
        resp(
            "Không lấy được transcript (YouTube chặn), nên em không phân tích được các đoạn của video này.",
            vec![],
        ),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[("youtube_transcript", blocked)]),
        vec![schema("youtube_transcript")],
    );
    let r = h
        .run_turn("Phân tích video này: các đoạn chính kèm mốc giờ")
        .await
        .unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert!(
        !llm.all_text_seen().contains("no timestamp in your answer is grounded"),
        "no bounce may fire on an honest answer"
    );
    assert!(r.final_answer.contains("Không lấy được transcript"));
}

#[tokio::test]
async fn transcript_gate_never_blocks_a_grounded_answer() {
    // The good path must stay untouched: the transcript call
    // returned real cues, so a timestamped segment list is grounded
    // and the gate never fires.
    let with_cues = "{\"video_id\":\"abc123\",\"language\":\"en\",\"text\":\"hello world\",\"cues\":[{\"start_s\":0.0,\"text\":\"hello\"},{\"start_s\":65.0,\"text\":\"world\"}]}";
    let llm = RecordingLlm::new(vec![
        resp(
            "",
            vec![tc("t1", "youtube_transcript", json!({"video": "abc123", "timestamps": true}))],
        ),
        resp("Các đoạn:\n- 00:00 Mở đầu\n- 01:05 Nội dung chính", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[("youtube_transcript", with_cues)]),
        vec![schema("youtube_transcript")],
    );
    let r = h
        .run_turn("Phân tích video này: các đoạn chính kèm mốc giờ")
        .await
        .unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert!(
        !llm.all_text_seen().contains("no timestamp in your answer is grounded"),
        "a cue-grounded answer must never be bounced"
    );
    assert!(r.final_answer.contains("01:05"));
}

// -- Part B finding F2: research-integrity gate (cited = opened) -----

const F2_CACHING_URL: &str =
    "https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/caching";
const F2_SEARCH_HITS: &str = "{\"results\":[{\"title\":\"Caching — MCP specification\",\"url\":\"https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/caching\",\"desc\":\"ttlMs and cacheScope\"},{\"title\":\"Changelog\",\"url\":\"https://modelcontextprotocol.io/specification/2026-07-28/changelog\",\"desc\":\"what changed\"}]}";
const F2_PAGE: &str = "{\"url\":\"https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/caching\",\"title\":\"Caching\",\"text\":\"Tool results carry ttlMs and cacheScope.\"}";

#[test]
fn research_ledger_and_violation_units() {
    // URL normalization: fragments / trailing slash / case fold.
    assert_eq!(
        normalize_source_url("HTTPS://Example.COM/Page/#frag"),
        "https://example.com/page"
    );
    assert_eq!(normalize_source_url("https://example.com/"), "https://example.com");
    // Extraction skips code fences and inline code.
    let answer = "See https://a.example/x and `https://b.example/y`\n```\nhttps://c.example/z\n```";
    assert_eq!(cited_urls_in_answer(answer), vec!["https://a.example/x"]);
    // A ledger fed only by a search has opened nothing.
    let search_call = ToolCall {
        id: "s".into(),
        name: "web_search".into(),
        arguments: json!({"query": "mcp caching"}),
        thought_signature: None,
    };
    let mut ledger = SourceLedger::default();
    ledger.record(&search_call, F2_SEARCH_HITS, false);
    assert!(ledger.opened_is_empty(), "search hits are not opened sources");
    assert!(ledger.web_active);
    // The B1 miniature: cite the search-surfaced page, never opened.
    let v = research_violation_for_text(
        "Caching uses ttlMs. Source: https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/caching",
        &ledger,
    )
    .expect("an unopened citation must violate");
    assert_eq!(v.unopened, vec![F2_CACHING_URL]);
    // A fetch of that exact page opens it; the citation then passes.
    let fetch_call = ToolCall {
        id: "f".into(),
        name: "web_fetch".into(),
        arguments: json!({"url": F2_CACHING_URL}),
        thought_signature: None,
    };
    ledger.record(&fetch_call, F2_PAGE, false);
    assert!(research_violation_for_text(
        "Caching uses ttlMs. Source: https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/caching",
        &ledger,
    )
    .is_none());
    // A FAILED fetch opens nothing.
    let mut failed = SourceLedger::default();
    failed.record(&fetch_call, "Error: connection refused", true);
    assert!(failed.opened_is_empty());
    // No citation form at all: silent.
    assert!(research_violation_for_text("Chào anh, hôm nay trời đẹp.", &ledger).is_none());
    // Local-only turn (file work, no web): quoted URLs are exempt.
    let read_call = ToolCall {
        id: "r".into(),
        name: "file_read".into(),
        arguments: json!({"path": "README.md"}),
        thought_signature: None,
    };
    let mut local = SourceLedger::default();
    local.record(&read_call, "contents with https://example.com/docs inside", false);
    assert!(local.local_only());
    assert!(research_violation_for_text(
        "The README points at https://example.com/docs for details.",
        &local,
    )
    .is_none());
    // Bracket citations with nothing opened violate; labelled
    // unverified prose without citations does not.
    let mut empty = SourceLedger::default();
    empty.record(&search_call, F2_SEARCH_HITS, false);
    assert!(research_violation_for_text("Fact one [1]. Fact two [2].", &empty)
        .map(|v| v.bracket_only)
        .unwrap_or(false));
    assert!(research_violation_for_text(
        "I could not verify this — it is unverified.",
        &empty,
    )
    .is_none());
}

// -- Research-QA gate: flagged claims must not be stated plainly ---

const QA_PACK: &str = "RESEARCH EVIDENCE PACK\nQuestion: fees and revenue?\nSub-queries searched: q\nSources read: 2\n\n[1] Alpha report — https://alpha.example/report\n    Found via: q\n    digest one\n\n[2] Beta wire — https://beta.example/wire\n    Found via: q\n    digest two\n\nKIỂM CHỨNG (QA)\nVerdicts are machine-assigned.\n- [SINGLE_SOURCE] The fee is 77 dollars for members — [1] (nhóm độc lập #1, lớp nguồn U, 1 nhóm độc lập trong chủ đề)\n    ⚠ Cờ: chỉ một nhóm nguồn độc lập — chưa được đối chiếu.\n- [CONTESTED] Revenue was 100 billion in 2024 — [1] (nhóm độc lập #1, lớp nguồn B, 2 nhóm độc lập trong chủ đề)\n    Phía đối lập: [2] Revenue was 120 billion in 2024\n- [VERIFIED] Water is wet — [2] (nhóm độc lập #2, lớp nguồn B, 2 nhóm độc lập trong chủ đề)\n";

fn qa_ledger() -> SourceLedger {
    let call = ToolCall {
        id: "d".into(),
        name: "deep_research".into(),
        arguments: json!({"question": "fees and revenue?"}),
        thought_signature: None,
    };
    let mut ledger = SourceLedger::default();
    ledger.record(&call, QA_PACK, false);
    ledger
}

#[test]
fn qa_ledger_harvests_flagged_claims_from_pack() {
    let ledger = qa_ledger();
    assert_eq!(ledger.flagged_claims.len(), 2, "only CONTESTED + SINGLE_SOURCE are harvested");
    let single = &ledger.flagged_claims[0];
    assert_eq!(single.verdict, FlaggedVerdict::SingleSource);
    assert_eq!(single.text, "The fee is 77 dollars for members");
    assert_eq!(single.numbers, vec!["77".to_string()]);
    assert_eq!(single.markers, vec![1]);
    assert_eq!(single.urls, vec!["https://alpha.example/report".to_string()]);
    let contested = &ledger.flagged_claims[1];
    assert_eq!(contested.verdict, FlaggedVerdict::Contested);
    // The bare year 2024 is an anchor, not a salient figure.
    assert_eq!(contested.numbers, vec!["100".to_string()]);
}

#[test]
fn qa_gate_flags_plain_assertion_of_single_source_claim() {
    let ledger = qa_ledger();
    // (1) Smooth assertion of the SINGLE_SOURCE claim → violation.
    let v = qa_flag_violation_for_text("The fee is 77 dollars for members.", &ledger)
        .expect("a plainly asserted single-source claim must violate");
    assert_eq!(v.unflagged.len(), 1);
    assert_eq!(v.unflagged[0].verdict, FlaggedVerdict::SingleSource);
    // Word-overlap path (no figure restated): ≥60% of the claim's
    // content words appear → still an assertion.
    let v2 = qa_flag_violation_for_text("Revenue and billion-dollar scale grew.", &ledger)
        .expect("word-overlap assertion of the contested claim must violate");
    assert_eq!(v2.unflagged[0].verdict, FlaggedVerdict::Contested);
}

#[test]
fn qa_gate_passes_flagged_answers() {
    let ledger = qa_ledger();
    // (2) SINGLE_SOURCE claim with a single-source flag → no violation.
    assert!(qa_flag_violation_for_text(
        "The fee is 77 dollars for members — but this is single-source, chỉ một nguồn, chưa kiểm chứng.",
        &ledger,
    )
    .is_none());
    // (3) CONTESTED claim with the conflict presented → no violation.
    assert!(qa_flag_violation_for_text(
        "Revenue was 100 billion in 2024 according to one side, but the sources disagree: another reports 120 billion — mâu thuẫn giữa các nguồn.",
        &ledger,
    )
    .is_none());
    // An answer that never touches a flagged claim → no violation.
    assert!(qa_flag_violation_for_text("Water is wet, everyone agrees.", &ledger).is_none());
}

#[test]
fn qa_gate_silent_without_deep_research() {
    // (4) No deep_research this turn → no flagged claims, gate
    // silent, and the F2 judgement of the same text is untouched.
    let search_call = ToolCall {
        id: "s".into(),
        name: "web_search".into(),
        arguments: json!({"query": "fees"}),
        thought_signature: None,
    };
    let mut ledger = SourceLedger::default();
    ledger.record(&search_call, F2_SEARCH_HITS, false);
    assert!(ledger.flagged_claims.is_empty());
    assert!(qa_flag_violation_for_text("The fee is 77 dollars for members.", &ledger).is_none());
    assert!(research_violation_for_text("The fee is 77 dollars for members.", &ledger).is_none());
}

#[tokio::test]
async fn qa_gate_bounces_once_then_answer_stands() {
    // (5) deep_research flags a claim; the model asserts it
    // plainly → ONE Research-QA bounce; the model repeats the same
    // plain assertion → it stands (the latch is F2's
    // research_gate_fired — one research bounce per turn, total).
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("d1", "deep_research", json!({"question": "fees and revenue?"}))]),
        resp("The fee is 77 dollars for members.", vec![]),
        resp("The fee is 77 dollars for members, as found.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[("deep_research", QA_PACK)]),
        vec![schema("deep_research")],
    );
    let r = h.run_turn("Research the membership fee").await.unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    let seen = llm.all_text_seen();
    assert!(
        seen.contains("Research-QA check"),
        "the QA nudge must reach the model: {seen}"
    );
    assert_eq!(
        h.messages()
            .iter()
            .filter(|m| m.content.contains("Research-QA check"))
            .count(),
        1,
        "the QA gate bounces exactly once"
    );
    assert_eq!(
        r.final_answer, "The fee is 77 dollars for members, as found.",
        "the post-bounce answer stands whatever it says"
    );
}

#[tokio::test]
async fn research_gate_b1_shape_bounces_then_model_opens_source() {
    // The F2 / B1 shape, staged: search surfaces the canonical
    // caching page, the model never fetches it, then writes a
    // mechanism description citing that page. The gate bounces
    // once; the model opens the page and the revised answer —
    // citing the now-opened source — stands.
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("s1", "web_search", json!({"query": "MCP spec caching ttlMs"}))]),
        resp(
            "Caching in the new spec works by unifying list_changed notifications over streams, per the caching page.\n\nSources:\n- https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/caching",
            vec![],
        ),
        resp("", vec![tc("f1", "web_fetch", json!({"url": F2_CACHING_URL}))]),
        resp(
            "Caching: tool and resource list results carry ttlMs (how long a client may cache them) and cacheScope (who may see the cached entry), per https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/caching",
            vec![],
        ),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[("web_search", F2_SEARCH_HITS), ("web_fetch", F2_PAGE)]),
        vec![schema("web_search"), schema("web_fetch")],
    );
    let r = h
        .run_turn("Research how caching changed in the current MCP spec")
        .await
        .unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    let seen = llm.all_text_seen();
    assert!(
        seen.contains("you never opened in this turn"),
        "the integrity nudge must reach the model: {seen}"
    );
    // Bounce count is read from the turn's final message list (one
    // nudge message per bounce) — `all_text_seen` would recount the
    // same nudge in every later LLM call's history.
    assert_eq!(
        h.messages()
            .iter()
            .filter(|m| m.content.contains("Research-integrity check"))
            .count(),
        1,
        "the gate bounces exactly once"
    );
    assert!(
        r.final_answer.contains("ttlMs"),
        "the revised, source-opened answer must stand: {}",
        r.final_answer
    );
}

#[tokio::test]
async fn research_gate_bounce_then_label_unverified_complies() {
    // The other compliant path after a bounce: drop the citation
    // and label the claim unverified — that answer stands.
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("s1", "web_search", json!({"query": "some current fact"}))]),
        resp(
            "The figure is 42, according to https://stats.example/report",
            vec![],
        ),
        resp(
            "The figure is reported as 42, but I could not open the source, so this is unverified (chưa kiểm chứng).",
            vec![],
        ),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[("web_search", F2_SEARCH_HITS)]),
        vec![schema("web_search")],
    );
    let r = h.run_turn("Look up the current figure").await.unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert!(llm.all_text_seen().contains("you never opened in this turn"));
    assert!(r.final_answer.contains("unverified"));
}

#[tokio::test]
async fn research_gate_passes_when_cited_source_was_opened() {
    // The good path stays untouched: fetch the page first, then
    // cite it — no bounce, the first answer stands verbatim.
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("f1", "web_fetch", json!({"url": F2_CACHING_URL}))]),
        resp(
            "Caching uses ttlMs and cacheScope, per https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/caching",
            vec![],
        ),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[("web_fetch", F2_PAGE)]),
        vec![schema("web_fetch")],
    );
    let r = h
        .run_turn("How does caching work in the current MCP spec?")
        .await
        .unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert!(
        !llm.all_text_seen().contains("Research-integrity check"),
        "an opened citation must never be bounced"
    );
    assert!(r.final_answer.contains("ttlMs"));
}

#[tokio::test]
async fn research_gate_silent_without_citations() {
    // A research turn whose answer cites nothing is not the gate's
    // business, and a plain chitchat answer is never touched.
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("s1", "web_search", json!({"query": "weather today"}))]),
        resp("Trời hôm nay nắng, khoảng 31 độ vào buổi trưa.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[("web_search", F2_SEARCH_HITS)]),
        vec![schema("web_search")],
    );
    let r = h.run_turn("Thời tiết hôm nay thế nào?").await.unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert!(!llm.all_text_seen().contains("Research-integrity check"));
    assert!(r.final_answer.contains("nắng"));
}

#[tokio::test]
async fn research_gate_never_bounces_twice() {
    // The model ignores the bounce and repeats the same unopened
    // citation: the second answer stands whatever it says (no
    // hostage-taking, same discipline as the N1/N3 gates).
    let bad = "The figure is 42, per https://stats.example/report";
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("s1", "web_search", json!({"query": "some current fact"}))]),
        resp(bad, vec![]),
        resp(bad, vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[("web_search", F2_SEARCH_HITS)]),
        vec![schema("web_search")],
    );
    let r = h.run_turn("Look up the current figure").await.unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert_eq!(
        h.messages()
            .iter()
            .filter(|m| m.content.contains("Research-integrity check"))
            .count(),
        1,
        "exactly one bounce may fire"
    );
    assert_eq!(r.final_answer, bad, "the post-bounce answer stands as-is");
}

#[tokio::test]
async fn research_gate_checks_deliverable_file_content() {
    // The B1 deliverable shape: the chat answer is clean, but the
    // report FILE cites a page the turn never opened. The same
    // ledger check at the same finalize gate catches the file's
    // content; the model rewrites the file without the citation.
    let file_v1 = "# MCP caching report\n\nCaching works via list_changed streams.\n\nSource: https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/caching";
    let file_v2 = "# MCP caching report\n\nCaching details could not be verified in this turn (unverified / chưa kiểm chứng): the canonical page was not opened.";
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("s1", "web_search", json!({"query": "MCP spec caching"}))]),
        resp(
            "",
            vec![tc("w1", "file_write", json!({"path": "report.md", "content": file_v1}))],
        ),
        resp("Done — the report is in report.md.", vec![]),
        resp(
            "",
            vec![tc("w2", "file_write", json!({"path": "report.md", "content": file_v2}))],
        ),
        resp("Done — report.md now labels the unverified part.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[("web_search", F2_SEARCH_HITS), ("file_write", "written")]),
        vec![schema("web_search"), schema("file_write")],
    );
    let r = h
        .run_turn("Research MCP caching and write the findings to report.md")
        .await
        .unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert!(
        llm.all_text_seen().contains("you never opened in this turn"),
        "the file's unopened citation must bounce the finish"
    );
    assert_eq!(r.final_answer, "Done — report.md now labels the unverified part.");
    let writes: Vec<&ReactStep> = r
        .steps
        .iter()
        .filter(|s| s.action.as_ref().map(|a| a.name.as_str()) == Some("file_write"))
        .collect();
    assert_eq!(writes.len(), 2, "original write + post-bounce rewrite expected");
}

#[async_trait]
impl LlmClient for BgLongLlm {
    async fn complete(&self, _messages: &[Message]) -> Result<String, AgentError> {
        Ok(String::new())
    }

    async fn complete_with_tools(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
    ) -> Result<LlmResponse, AgentError> {
        let text: String = messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if text.contains("You are a SUBAGENT") {
            let n = self.child_calls.fetch_add(1, Ordering::SeqCst) + 1;
            if n < 8 {
                // Distinct arguments per step on purpose: seven
                // IDENTICAL calls would (correctly) trip the loop's
                // smart-exit as a stuck child — this child is making
                // progress, one file per step.
                return Ok(resp(
                    "",
                    vec![tc("k1", "read_file", json!({"path": format!("log-{n}.txt")}))],
                ));
            }
            return Ok(resp("long background report: audit complete", vec![]));
        }
        if text.contains("subagent_id") {
            return Ok(resp("Parent received the job handle.", vec![]));
        }
        Ok(resp(
            "",
            vec![tc(
                "c1",
                "spawn_subagent",
                json!({"task": "Audit the deployment log file end to end", "background": true}),
            )],
        ))
    }
}

#[tokio::test]
async fn subagent_background_job_gets_the_longer_leash() {
    // D-2 (behavioral half): a background child needing 8 model
    // steps completes — under the old shared 6-turn cap it would
    // have been cut. (The 600s half of the leash is pinned by the
    // constants test in the subagent module; waiting it out in a
    // test is not an option.)
    let config = HarnessConfig {
        session_id: "bg-long-leash-test".to_string(),
        ..Default::default()
    };
    let mut h = ReActLoop::new(
        Arc::new(BgLongLlm { child_calls: Arc::new(AtomicUsize::new(0)) })
            as Arc<dyn LlmClient>,
        Arc::new(MapTools { outputs: HashMap::new(), delay_ms: 0 }),
        config,
        vec![schema("spawn_subagent"), schema("read_file")],
    );
    let r = h
        .run_turn("Delegate the log audit in the background.")
        .await
        .unwrap();
    assert!(r.success);
    let obs = r.steps[0].observation.clone().expect("spawn observation");
    let payload: serde_json::Value =
        serde_json::from_str(&obs).expect("background spawn returns a JSON handle");
    let job_id = payload["subagent_id"].as_str().unwrap().to_string();

    let mut job = subagent::job_snapshot(&job_id);
    for _ in 0..200 {
        match &job {
            Some(j) if j.status == subagent::JobStatus::Running => {
                tokio::time::sleep(Duration::from_millis(25)).await;
                job = subagent::job_snapshot(&job_id);
            }
            _ => break,
        }
    }
    let job = job.expect("background job must be registered");
    assert_eq!(
        job.status,
        subagent::JobStatus::Done,
        "job failed instead: {:?}",
        job.error
    );
    assert!(
        job.result
            .as_deref()
            .unwrap_or("")
            .contains("audit complete"),
        "unexpected job result: {:?}",
        job.result
    );
}

/// Routing fake for the cancel test: the child loops on a tool
/// forever (25 ms per model step, a DIFFERENT file each step so
/// the smart-exit's stuck-loop detector stays out of the way) —
/// it can only ever stop via a cancel signal.
struct BgLoopLlm {
    child_calls: Arc<AtomicUsize>,
}

#[async_trait]
impl LlmClient for BgLoopLlm {
    async fn complete(&self, _messages: &[Message]) -> Result<String, AgentError> {
        Ok(String::new())
    }

    async fn complete_with_tools(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
    ) -> Result<LlmResponse, AgentError> {
        let text: String = messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if text.contains("You are a SUBAGENT") {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let n = self.child_calls.fetch_add(1, Ordering::SeqCst) + 1;
            return Ok(resp(
                "",
                vec![tc("k1", "read_file", json!({"path": format!("spin-{n}.txt")}))],
            ));
        }
        if text.contains("subagent_id") {
            return Ok(resp("Parent received the job handle.", vec![]));
        }
        Ok(resp(
            "",
            vec![tc(
                "c1",
                "spawn_subagent",
                json!({"task": "Keep re-reading the spin file until told to stop", "background": true}),
            )],
        ))
    }
}

#[tokio::test]
async fn subagent_cancel_stops_a_running_background_job() {
    use crate::tools::Tool as _;
    let config = HarnessConfig {
        session_id: "bg-cancel-test".to_string(),
        ..Default::default()
    };
    let mut h = ReActLoop::new(
        Arc::new(BgLoopLlm { child_calls: Arc::new(AtomicUsize::new(0)) })
            as Arc<dyn LlmClient>,
        Arc::new(MapTools { outputs: HashMap::new(), delay_ms: 0 }),
        config,
        vec![schema("spawn_subagent"), schema("read_file")],
    );
    let r = h
        .run_turn("Delegate the spin-file watch in the background.")
        .await
        .unwrap();
    assert!(r.success);
    let obs = r.steps[0].observation.clone().expect("spawn observation");
    let payload: serde_json::Value =
        serde_json::from_str(&obs).expect("background spawn returns a JSON handle");
    let job_id = payload["subagent_id"].as_str().unwrap().to_string();

    // Unknown ids are an error, never a silent no-op.
    let err = subagent::SubagentCancel
        .execute(json!({"id": "subjob_does_not_exist"}))
        .await
        .expect_err("unknown job id must error");
    assert!(
        format!("{err:?}").contains("NotFound") && format!("{err:?}").contains("no subagent job"),
        "got: {err:?}"
    );

    // Cancel the live job: it must settle promptly (its loop only
    // ever stops at a step boundary via the signal).
    let out = subagent::SubagentCancel
        .execute(json!({"id": job_id}))
        .await
        .unwrap();
    assert_eq!(out["cancelled"], true, "cancel reply: {out}");

    let mut job = subagent::job_snapshot(&job_id);
    for _ in 0..400 {
        match &job {
            Some(j) if j.status == subagent::JobStatus::Running => {
                tokio::time::sleep(Duration::from_millis(25)).await;
                job = subagent::job_snapshot(&job_id);
            }
            _ => break,
        }
    }
    let job = job.expect("job must exist");
    assert!(
        job.status.is_terminal(),
        "cancelled job must settle, still: {:?}",
        job.status
    );
    let stored = format!("{} {}", job.result.as_deref().unwrap_or(""), job.error.as_deref().unwrap_or(""));
    assert!(
        stored.contains("cancelled before completion"),
        "the settled contract must say it was cancelled: {stored}"
    );

    // Cancelling a settled job is a reported no-op.
    let out = subagent::SubagentCancel
        .execute(json!({"id": job_id}))
        .await
        .unwrap();
    assert_eq!(out["cancelled"], false, "cancel reply: {out}");
}

/// Executor that records every tool name it actually ran — the
/// payment-park test proves the gated tool NEVER executes.
struct CountingTools {
    ran: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl ToolExecutor for CountingTools {
    async fn execute(&self, call: &ToolCall) -> Result<ToolResult, AgentError> {
        self.ran.lock().unwrap().push(call.name.clone());
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            output: format!("ran {}", call.name),
            is_error: false,
        })
    }
}

#[tokio::test]
async fn subagent_payment_call_parks_on_the_parent_bot() {
    // Invariant: a child is NOT an approval bypass. Its payment
    // call goes through the SAME broker gate as a parent call and
    // parks on a card keyed by the PARENT bot; the tool itself
    // never executes without the owner's decision.
    use crate::server::approvals::{ApprovalGatePolicy, Broker, BrokerEnv};
    let broker = Arc::new(Broker::new(BrokerEnv::production()));
    let policy = Arc::new(ApprovalGatePolicy::with_broker(
        broker.clone(),
        Some("bot_pay_parent".to_string()),
        Some("pay-session".to_string()),
    ));
    let ran = Arc::new(Mutex::new(Vec::new()));
    let script = vec![
        resp(
            "",
            vec![tc(
                "c1",
                "spawn_subagent",
                json!({"task": "Pay the outstanding hosting invoice now"}),
            )],
        ),
        resp(
            "",
            vec![tc("k1", "pay_invoice", json!({"invoice": "inv-42", "amount": 1200}))],
        ),
        resp(
            "{\"status\": \"partial\", \"summary\": \"payment blocked at the owner gate; nothing was paid\", \"evidence\": []}",
            vec![],
        ),
        resp("Parent done.", vec![]),
    ];
    let mut h = ReActLoop::new(
        ScriptLlm::new(script),
        Arc::new(CountingTools { ran: ran.clone() }),
        HarnessConfig::default(),
        vec![schema("spawn_subagent"), schema("pay_invoice")],
    )
    .with_policy(policy as Arc<dyn ToolPolicy>);
    let turn = tokio::spawn(async move { h.run_turn("Delegate the invoice payment.").await });

    // The child's payment call must park on the broker, keyed by
    // the PARENT bot (the policy identity the child inherited).
    let mut pending = None;
    for _ in 0..200 {
        if let Some(p) = broker.pending_for_session("pay-session").into_iter().next() {
            pending = Some(p);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let pending = pending.expect("the child's payment call must park on the broker");
    assert_eq!(pending.bot_id, "bot_pay_parent");
    assert_eq!(pending.class, "payment");
    assert_eq!(pending.tool, "pay_invoice");
    assert!(
        !ran.lock().unwrap().iter().any(|n| n == "pay_invoice"),
        "the payment tool executed while parked — the gate leaked"
    );

    // Owner denies: the child observes the refusal and reports
    // partial; the tool STILL never ran.
    broker.decide(&pending.id, "deny");
    let r = turn.await.unwrap().unwrap();
    assert!(r.success);
    assert_eq!(r.final_answer, "Parent done.");
    assert!(
        !ran.lock().unwrap().iter().any(|n| n == "pay_invoice"),
        "the payment tool executed after a denial — the gate leaked"
    );
}

#[tokio::test]
async fn subagent_summary_truncated() {
    let long_answer = "z".repeat(subagent::MAX_SUMMARY_CHARS + 500);
    let llm = RecordingLlm::new(vec![
        resp(
            "",
            vec![tc(
                "c1",
                "spawn_subagent",
                json!({"task": "Write a very long report about things"}),
            )],
        ),
        resp(&long_answer, vec![]),
        resp("summarized", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm,
        tools_map(&[]),
        vec![schema("spawn_subagent")],
    );
    let r = h.run_turn("go").await.unwrap();
    assert!(r.success);
    let obs = r.steps[0].observation.as_deref().unwrap_or("");
    // The report is unstructured — an UNCONFIRMED result — so the
    // observation opens with the unverified banner ahead of the
    // contract JSON (Part B parent-honesty fix).
    assert!(
        obs.starts_with(subagent::UNVERIFIED_REPORT_WARNING),
        "unconfirmed report must carry the banner: {obs}"
    );
    // The contract itself: no report block was produced, so the raw
    // text lands in `summary`, capped as before.
    let report: serde_json::Value =
        serde_json::from_str(&obs[obs.find('{').expect("contract JSON follows the banner")..])
            .expect("spawn observation carries the contract JSON");
    assert_eq!(report["status"], "unstructured");
    let summary = report["summary"].as_str().unwrap();
    assert!(summary.contains("truncated"), "long summary should be truncated");
    assert!(summary.chars().count() <= subagent::MAX_SUMMARY_CHARS + 60);
    // The whole envelope stays bounded (banner + summary + fixed
    // contract chrome).
    assert!(
        obs.chars().count()
            <= subagent::MAX_SUMMARY_CHARS
                + 400
                + subagent::UNVERIFIED_REPORT_WARNING.chars().count()
                + 1
    );
}

// -- microcompaction ---------------------------------------------------

#[test]
fn microcompaction_truncates_stale_tool_outputs() {
    let big = "x".repeat(30_000);
    let mut messages = vec![
        Message::system("sys"),
        Message::user("do it"),
        Message::tool("c1", big.clone()),
        Message::tool("c2", big.clone()),
        Message::tool("c3", "recent small output"),
        Message::tool("c4", "most recent output"),
    ];
    compact_stale_tool_outputs(&mut messages);
    // Oldest tool outputs truncated…
    assert!(messages[2].content.contains("truncated"));
    assert!(messages[2].content.chars().count() < 2000);
    // …newest two untouched.
    assert_eq!(messages[4].content, "recent small output");
    assert_eq!(messages[5].content, "most recent output");
    // Non-tool messages untouched.
    assert_eq!(messages[0].content, "sys");
}

#[test]
fn microcompaction_leaves_small_histories_alone() {
    let mut messages = vec![
        Message::user("hi"),
        Message::tool("c1", "small"),
    ];
    compact_stale_tool_outputs(&mut messages);
    assert_eq!(messages[1].content, "small");
}

// -- per-result cap ----------------------------------------------------

#[test]
fn cap_tool_result_passes_small_results_through() {
    let small = "x".repeat(MAX_TOOL_RESULT_CHARS);
    assert_eq!(cap_tool_result(&small), small);
    assert_eq!(cap_tool_result("tiny"), "tiny");
}

#[test]
fn cap_tool_result_keeps_head_and_tail_with_notice() {
    // Distinct head/tail markers prove both ends survive verbatim.
    let head = "H".repeat(TOOL_RESULT_HEAD_CHARS);
    let middle = "m".repeat(50_000);
    let tail = "T".repeat(TOOL_RESULT_TAIL_CHARS);
    let big = format!("{head}{middle}{tail}");
    let capped = cap_tool_result(&big);
    assert!(capped.starts_with(&head), "head preserved");
    assert!(capped.ends_with(&tail), "tail preserved");
    assert!(
        capped.contains("50000 chars omitted from the middle"),
        "omission notice names the cut: {capped:.80}…"
    );
    // Total stays at the ceiling plus the short notice line.
    assert!(
        capped.chars().count() <= MAX_TOOL_RESULT_CHARS + 120,
        "capped size {}",
        capped.chars().count()
    );
    // Multibyte text is cut on char boundaries, never mid-codepoint.
    let vi = "tiếng Việt ".repeat(10_000);
    let capped = cap_tool_result(&vi);
    assert!(capped.chars().count() <= MAX_TOOL_RESULT_CHARS + 120);
}
// -- streaming ------------------------------------------------------

/// Script LLM that streams: forwards its scripted content as token
/// phases through the sink, then returns the scripted response.
struct StreamingScriptLlm {
    script: Mutex<VecDeque<LlmResponse>>,
}

#[async_trait]
impl LlmClient for StreamingScriptLlm {
    async fn complete(&self, _messages: &[Message]) -> Result<String, AgentError> {
        Ok(String::new())
    }

    async fn complete_with_tools(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
    ) -> Result<LlmResponse, AgentError> {
        Err(AgentError::Llm("stream_with_tools expected".into()))
    }

    async fn stream_with_tools(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        token_tx: Option<&tokio::sync::mpsc::UnboundedSender<TurnPhase>>,
    ) -> Result<LlmResponse, AgentError> {
        let resp = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| AgentError::Llm("script exhausted".into()))?;
        if let Some(tx) = token_tx {
            if !resp.content.is_empty() {
                // Two chunks, like a real token stream.
                let mid = resp.content.len() / 2;
                let _ = tx.send(TurnPhase::with_detail("token", &resp.content[..mid]));
                let _ = tx.send(TurnPhase::with_detail("token", &resp.content[mid..]));
            }
        }
        Ok(resp)
    }
}

#[tokio::test]
async fn streamed_preamble_seals_segment_before_tools() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<TurnPhase>();
    let mut config = HarnessConfig::default();
    config.progress = Some(tx);
    let llm = Arc::new(StreamingScriptLlm {
        script: Mutex::new(
            vec![
                resp(
                    "De em tra cuu ngay.",
                    vec![tc("c1", "read_file", json!({"path": "a.txt"}))],
                ),
                resp("the file says hello", vec![]),
            ]
            .into(),
        ),
    });
    let mut h = ReActLoop::new(
        llm,
        Arc::new(MapTools { outputs: tools_map(&[("read_file", "hello")]), delay_ms: 0 }),
        config,
        vec![schema("read_file"), schema("shell_run")],
    );
    let r = h.run_turn("read a.txt").await.unwrap();
    assert!(r.success);
    assert_eq!(r.final_answer, "the file says hello");
    drop(h);
    // Token/segment phases travel through the same watchdog tap as
    // every other phase, so collect them with the same awaited drain.
    let collected = drain(&mut rx).await;
    let mut phases: Vec<String> = Vec::new();
    let mut tokens = String::new();
    for p in &collected {
        if p.phase == "token" {
            tokens.push_str(p.detail.as_deref().unwrap_or(""));
        }
        phases.push(p.phase.clone());
    }
    // Both iterations streamed their text live...
    assert_eq!(tokens, "De em tra cuu ngay.the file says hello");
    // ...and the preamble was sealed exactly once, before the tool ran.
    assert_eq!(phases.iter().filter(|p| *p == "segment_end").count(), 1);
    let seg = phases.iter().position(|p| p == "segment_end").unwrap();
    let tool = phases.iter().position(|p| p == "tool_call").unwrap();
    assert!(seg < tool, "segment_end must precede tool_call: {phases:?}");
}

// -- plan-completion gate ------------------------------------------------

/// RAII guard: point `$DIAS_HOME` at a fresh temp dir for one gate
/// test (restored on drop), serialized through the process-global
/// env lock so parallel DIAS_HOME tests don't swap homes mid-turn.
struct PlanGateHome {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    _dir: tempfile::TempDir,
    prev: Option<String>,
}

async fn plan_gate_home() -> PlanGateHome {
    let guard = crate::connectors::TEST_ENV_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let prev = std::env::var("DIAS_HOME").ok();
    std::env::set_var("DIAS_HOME", dir.path());
    PlanGateHome { _guard: guard, _dir: dir, prev }
}

impl Drop for PlanGateHome {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var("DIAS_HOME", v),
            None => std::env::remove_var("DIAS_HOME"),
        }
    }
}

fn save_gate_plan(session: &str, steps: &[(&str, &str)]) {
    let raw: Vec<Value> = steps
        .iter()
        .map(|(t, s)| json!({"text": t, "status": s}))
        .collect();
    let steps = crate::tools::plan::normalize_steps(&Value::Array(raw)).unwrap();
    let path = crate::server::state::dias_home_dir().join("plans.json");
    crate::tools::plan::save_plan_at(&path, session, steps).unwrap();
}

/// Run one turn inside a plan context for `session` — the scope the
/// wiring installs around every real turn.
async fn run_turn_in_plan_context(
    h: &mut ReActLoop,
    session: &str,
    prompt: &str,
) -> TurnResult {
    let ctx = crate::tools::plan::PlanContext {
        session_id: session.to_string(),
        progress: None,
    };
    crate::tools::plan::PLAN_CONTEXT
        .scope(ctx, async { h.run_turn(prompt).await })
        .await
        .unwrap()
}

fn gate_notes(h: &ReActLoop) -> Vec<&str> {
    h.messages()
        .iter()
        .filter(|m| {
            m.role == "user"
                && m.content
                    .contains("Your plan for this session still has unfinished steps")
        })
        .map(|m| m.content.as_str())
        .collect()
}

/// Tool executor that runs the REAL `update_plan` tool (so mid-turn
/// plan updates really land in the store the gate re-reads) and
/// answers everything else with a canned line.
struct RealPlanTools;

#[async_trait]
impl ToolExecutor for RealPlanTools {
    async fn execute(&self, call: &ToolCall) -> Result<ToolResult, AgentError> {
        use crate::tools::Tool as _;
        let (output, is_error) = if call.name == "update_plan" {
            match crate::tools::plan::UpdatePlan
                .execute(call.arguments.clone())
                .await
            {
                Ok(v) => (v.to_string(), false),
                Err(e) => (format!("Error: {e}"), true),
            }
        } else {
            (format!("ran {}", call.name), false)
        };
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            output,
            is_error,
        })
    }
}

#[tokio::test]
async fn plan_gate_bounces_final_answer_until_disclosure() {
    let _home = plan_gate_home().await;
    save_gate_plan(
        "gate-sess",
        &[
            ("DONE_STEP_XYZ", "done"),
            ("DOING_STEP_ABC", "in_progress"),
            ("TODO_STEP_RTY", "pending"),
        ],
    );
    let mut h = harness(
        vec![
            resp("Xong hết rồi anh", vec![]),
            resp(
                "Còn DOING_STEP_ABC và TODO_STEP_RTY chưa xong vì thiếu dữ liệu đầu vào",
                vec![],
            ),
        ],
        tools_map(&[]),
    );
    let r = run_turn_in_plan_context(&mut h, "gate-sess", "làm tiếp đi").await;
    assert!(r.success);
    // The premature "done" claim was NOT accepted; the disclosure was.
    assert_eq!(
        r.final_answer,
        "Còn DOING_STEP_ABC và TODO_STEP_RTY chưa xong vì thiếu dữ liệu đầu vào"
    );
    let notes = gate_notes(&h);
    assert_eq!(notes.len(), 1, "gate fires exactly once");
    // Open steps are listed verbatim; the done step is not confronted.
    assert!(notes[0].contains("DOING_STEP_ABC"), "note: {}", notes[0]);
    assert!(notes[0].contains("TODO_STEP_RTY"), "note: {}", notes[0]);
    assert!(!notes[0].contains("DONE_STEP_XYZ"), "note: {}", notes[0]);
}

#[tokio::test]
async fn plan_gate_fires_at_most_once_even_if_steps_stay_open() {
    let _home = plan_gate_home().await;
    save_gate_plan("gate-once", &[("STILL_OPEN_STEP", "in_progress")]);
    let mut h = harness(
        vec![
            resp("xong rồi", vec![]),
            resp("xong rồi thật mà", vec![]),
        ],
        tools_map(&[]),
    );
    let r = run_turn_in_plan_context(&mut h, "gate-once", "làm đi").await;
    assert!(r.success);
    // The gate confronts; it does not hold the turn hostage. The
    // second answer stands even though the step is still open (the
    // gate cannot police whether the disclosure was honest).
    assert_eq!(r.final_answer, "xong rồi thật mà");
    assert_eq!(gate_notes(&h).len(), 1);
}

#[tokio::test]
async fn plan_gate_bounce_then_model_finishes_the_steps() {
    let _home = plan_gate_home().await;
    save_gate_plan(
        "gate-finish",
        &[("Bước một", "in_progress"), ("Bước hai", "pending")],
    );
    let mut h = ReActLoop::new(
        ScriptLlm::new(vec![
            resp("Xong rồi", vec![]),
            resp(
                "",
                vec![tc(
                    "c1",
                    "update_plan",
                    json!({"steps": [
                        {"text": "Bước một", "status": "done"},
                        {"text": "Bước hai", "status": "done"},
                    ]}),
                )],
            ),
            resp("Đã xong cả hai bước thật rồi", vec![]),
        ]),
        Arc::new(RealPlanTools),
        HarnessConfig::default(),
        vec![schema("update_plan")],
    );
    let r = run_turn_in_plan_context(&mut h, "gate-finish", "làm đi").await;
    assert!(r.success);
    assert_eq!(r.final_answer, "Đã xong cả hai bước thật rồi");
    assert_eq!(gate_notes(&h).len(), 1);
    // The mid-turn update really landed in the store.
    let plan = crate::tools::plan::load_plan("gate-finish").unwrap();
    assert!(plan.steps.iter().all(|s| s.status == "done"));
}

#[tokio::test]
async fn plan_gate_silent_when_steps_finished_before_final_answer() {
    let _home = plan_gate_home().await;
    save_gate_plan("gate-pre-done", &[("Bước duy nhất", "in_progress")]);
    let mut h = ReActLoop::new(
        ScriptLlm::new(vec![
            resp(
                "",
                vec![tc(
                    "c1",
                    "update_plan",
                    json!({"steps": [{"text": "Bước duy nhất", "status": "done"}]}),
                )],
            ),
            resp("xong thật rồi", vec![]),
        ]),
        Arc::new(RealPlanTools),
        HarnessConfig::default(),
        vec![schema("update_plan")],
    );
    let r = run_turn_in_plan_context(&mut h, "gate-pre-done", "làm đi").await;
    assert!(r.success);
    assert_eq!(r.final_answer, "xong thật rồi");
    // The gate re-reads the store at answer time: steps finished
    // earlier in this same turn mean no bounce at all.
    assert!(gate_notes(&h).is_empty());
}

#[tokio::test]
async fn plan_gate_silent_when_plan_all_done() {
    let _home = plan_gate_home().await;
    save_gate_plan("gate-done", &[("A", "done"), ("B", "done")]);
    let mut h = harness(vec![resp("ok", vec![])], tools_map(&[]));
    let r = run_turn_in_plan_context(&mut h, "gate-done", "hi").await;
    assert!(r.success);
    assert_eq!(r.final_answer, "ok");
    assert!(gate_notes(&h).is_empty());
    // No bounce: only the user prompt and the accepted answer.
    assert_eq!(h.messages().len(), 2);
}

/// Tool executor for the failure-note test: the REAL `update_plan`
/// tool, a `web_search` that always errors, canned success for
/// everything else.
struct FailingSearchTools;

#[async_trait]
impl ToolExecutor for FailingSearchTools {
    async fn execute(&self, call: &ToolCall) -> Result<ToolResult, AgentError> {
        use crate::tools::Tool as _;
        let (output, is_error) = if call.name == "update_plan" {
            match crate::tools::plan::UpdatePlan
                .execute(call.arguments.clone())
                .await
            {
                Ok(v) => (v.to_string(), false),
                Err(e) => (format!("Error: {e}"), true),
            }
        } else if call.name == "web_search" {
            ("Error: search backend unreachable".to_string(), true)
        } else {
            (format!("ran {}", call.name), false)
        };
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            output,
            is_error,
        })
    }
}

#[tokio::test]
async fn tool_failure_is_noted_on_the_in_progress_step_and_settles_failed() {
    let _home = plan_gate_home().await;
    let mut h = ReActLoop::new(
        ScriptLlm::new(vec![
            resp(
                "",
                vec![tc(
                    "c1",
                    "update_plan",
                    json!({"steps": [
                        {"text": "SEARCH_STEP", "status": "in_progress"},
                        {"text": "WRITE_STEP", "status": "pending"},
                    ]}),
                )],
            ),
            resp(
                "",
                vec![tc("c2", "web_search", json!({"query": "tmall"}))],
            ),
            resp("xong rồi", vec![]),
            resp("Chưa xong: SEARCH_STEP lỗi mạng, WRITE_STEP chưa làm", vec![]),
        ]),
        Arc::new(FailingSearchTools),
        HarnessConfig::default(),
        vec![schema("update_plan"), schema("web_search")],
    );
    let r = run_turn_in_plan_context(&mut h, "fail-note-sess", "tìm sản phẩm đi").await;
    assert!(r.success);
    // The failure landed on the step that was in progress when the
    // tool errored — and only there. The step's status is untouched:
    // the note records a fact, the outcome is settled later.
    let plan = crate::tools::plan::load_plan("fail-note-sess").unwrap();
    let search = plan.steps.iter().find(|s| s.text == "SEARCH_STEP").unwrap();
    assert_eq!(search.status, "in_progress");
    let err = search.error.clone().expect("failure note recorded");
    assert!(err.contains("web_search"), "note: {err}");
    assert!(err.contains("unreachable"), "note: {err}");
    let write = plan.steps.iter().find(|s| s.text == "WRITE_STEP").unwrap();
    assert_eq!(write.error, None);
    // The route's end-of-turn settle turns the noted step into a
    // FAILED step carrying the real reason; the untouched step
    // blocks with the generic settle reason.
    assert!(crate::tools::plan::settle_plan("fail-note-sess"));
    let plan = crate::tools::plan::load_plan("fail-note-sess").unwrap();
    let search = plan.steps.iter().find(|s| s.text == "SEARCH_STEP").unwrap();
    assert_eq!(search.status, "failed");
    assert!(search.error.as_deref().unwrap().contains("unreachable"));
    let write = plan.steps.iter().find(|s| s.text == "WRITE_STEP").unwrap();
    assert_eq!(write.status, "blocked");
    assert_eq!(
        write.error.as_deref(),
        Some(crate::tools::plan::SETTLE_ERROR)
    );
}

#[tokio::test]
async fn plan_gate_silent_without_plan_context() {
    let _home = plan_gate_home().await;
    save_gate_plan("gate-noctx", &[("OPEN_STEP", "pending")]);
    let mut h = harness(vec![resp("trả lời luôn", vec![])], tools_map(&[]));
    // No PLAN_CONTEXT scope: turns driven outside the wiring have no
    // plan to answer for, even if a plan file exists for the id.
    let r = h.run_turn("hi").await.unwrap();
    assert!(r.success);
    assert_eq!(r.final_answer, "trả lời luôn");
    assert!(gate_notes(&h).is_empty());
}

#[tokio::test]
async fn plan_gate_silent_for_another_sessions_plan() {
    let _home = plan_gate_home().await;
    save_gate_plan("someone-else", &[("OPEN_STEP", "pending")]);
    let mut h = harness(vec![resp("ok", vec![])], tools_map(&[]));
    let r = run_turn_in_plan_context(&mut h, "gate-mine", "hi").await;
    assert!(r.success);
    assert!(gate_notes(&h).is_empty());
}

#[tokio::test]
async fn plan_gate_silent_in_subagent_turns() {
    let _home = plan_gate_home().await;
    save_gate_plan("gate-parent", &[("PARENT_STEP", "pending")]);
    // Subagent turns share the parent's plan context but own only a
    // bounded subtask: the parent's gate does the confronting when
    // the subagent returns, so the child is never bounced here.
    let mut h = ReActLoop::new(
        ScriptLlm::new(vec![resp("subtask done", vec![])]),
        Arc::new(MapTools { outputs: tools_map(&[]), delay_ms: 0 }),
        HarnessConfig::default(),
        vec![schema("read_file")],
    )
    .with_subagent_depth(1);
    let r = run_turn_in_plan_context(&mut h, "gate-parent", "subtask").await;
    assert!(r.success);
    assert_eq!(r.final_answer, "subtask done");
    assert!(gate_notes(&h).is_empty());
}

#[tokio::test]
async fn plan_gate_note_precedes_forced_synthesis() {
    let _home = plan_gate_home().await;
    save_gate_plan("gate-synth", &[("DOING_STEP_ABC", "in_progress")]);
    // One tool turn only: the loop exhausts max_turns with the plan
    // still open and falls into the forced-synthesis pass.
    let config = HarnessConfig { max_turns: 1, ..HarnessConfig::default() };
    let mut h = ReActLoop::new(
        ScriptLlm::new(vec![
            resp("", vec![tc("c1", "read_file", json!({"path": "a.txt"}))]),
            resp("Tổng hợp: DOING_STEP_ABC chưa xong vì hết lượt", vec![]),
        ]),
        Arc::new(MapTools {
            outputs: tools_map(&[("read_file", "hello")]),
            delay_ms: 0,
        }),
        config,
        vec![schema("read_file")],
    );
    let r = run_turn_in_plan_context(&mut h, "gate-synth", "làm đi").await;
    assert!(r.success);
    // The synthesized answer is accepted (the gate fired its one
    // shot as a note, not a second bounce).
    assert_eq!(
        r.final_answer,
        "Tổng hợp: DOING_STEP_ABC chưa xong vì hết lượt"
    );
    let msgs = h.messages();
    let gate_idx = msgs
        .iter()
        .position(|m| m.content.contains("still has unfinished steps"))
        .expect("gate note pushed before synthesis");
    let synth_idx = msgs
        .iter()
        .position(|m| m.content.contains("You have run out of tool turns"))
        .expect("synthesis nudge pushed");
    assert!(gate_idx < synth_idx, "gate note must precede the synthesis nudge");
}

#[test]
fn summarize_tool_args_picks_the_informative_field() {
    assert_eq!(
        summarize_tool_args(&json!({"query": "rust 1.92 release notes", "max_results": 5})).as_deref(),
        Some("rust 1.92 release notes")
    );
    assert_eq!(
        summarize_tool_args(&json!({"path": "/tmp/a.txt"})).as_deref(),
        Some("/tmp/a.txt")
    );
    // Long values truncate with an ellipsis; newlines flatten.
    let long = "x".repeat(80);
    let out = summarize_tool_args(&json!({"command": long})).unwrap();
    assert_eq!(out.chars().count(), 65);
    assert!(out.ends_with('\u{2026}'));
    assert_eq!(
        summarize_tool_args(&json!({"text": "a\nb"})).as_deref(),
        Some("a b")
    );
    // No string arguments → nothing to show.
    assert_eq!(summarize_tool_args(&json!({"count": 3})), None);
    assert_eq!(summarize_tool_args(&json!({})), None);
}

// -- parallel tool calls keep the turn's task-local contexts --------

struct NoFactory;

#[async_trait]
impl crate::groups::bot_factory::BotFactoryExecutor for NoFactory {
    async fn create_bot(
        &self,
        _ctx: &crate::groups::bot_factory::BotFactoryContext,
        _req: &crate::groups::bot_factory::CreateBotRequest,
    ) -> Result<crate::groups::bot_factory::CreatedBot, String> {
        Err("not available in tests".to_string())
    }
}

/// Executor that reports the bot-factory identity it can see, so the
/// test can tell whether the turn's context actually reached a tool.
struct ContextProbe;

#[async_trait]
impl ToolExecutor for ContextProbe {
    async fn execute(&self, call: &ToolCall) -> Result<ToolResult, AgentError> {
        let seen = crate::groups::bot_factory::BOT_FACTORY_CONTEXT
            .try_with(|c| c.requester_bot_id.clone())
            .unwrap_or_else(|_| "<none>".to_string());
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            output: format!("identity={seen}"),
            is_error: false,
        })
    }
}

/// Regression: when one assistant message carries 2+ tool calls, the
/// calls run in spawned JoinSet tasks — and task-locals do NOT cross
/// spawn boundaries. Before the fix, identity-sensitive tools in such
/// turns silently lost the bot's identity (browser_* fell back to the
/// shared "default" context; remember_fact/goal_* had no bot at all).
/// Both parallel calls must observe the scoped identity.
#[tokio::test]
async fn parallel_tool_calls_keep_bot_factory_context() {
    let ctx = crate::groups::bot_factory::BotFactoryContext {
        executor: Arc::new(NoFactory),
        group_id: None,
        requester_bot_id: "bot-probe".to_string(),
        requester_bot_name: "Probe".to_string(),
    };
    let mut h = ReActLoop::new(
        ScriptLlm::new(vec![
            resp(
                "",
                vec![
                    tc("c1", "probe_a", json!({})),
                    tc("c2", "probe_b", json!({})),
                ],
            ),
            resp("done", vec![]),
        ]),
        Arc::new(ContextProbe),
        HarnessConfig::default(),
        vec![schema("probe_a"), schema("probe_b")],
    );
    let r = crate::groups::bot_factory::BOT_FACTORY_CONTEXT
        .scope(ctx, async { h.run_turn("go").await })
        .await
        .unwrap();
    assert!(r.success);
    let tool_msgs: Vec<&str> = h
        .messages()
        .iter()
        .filter(|m| m.role == "tool")
        .map(|m| m.content.as_str())
        .collect();
    assert_eq!(tool_msgs.len(), 2, "both parallel calls ran: {tool_msgs:?}");
    assert!(
        tool_msgs.iter().all(|c| *c == "identity=bot-probe"),
        "parallel tool calls must see the turn's bot identity, got {tool_msgs:?}"
    );
}

// -- council engine ---------------------------------------------------

/// Content-routing fake for the council test: the Lead convenes a
/// fixed 4-task council (a → b chain, one flawed task that must be
/// revised after peer review, one independent task). Worker and
/// reviewer turns are recognized by their subagent system prompt and
/// answered from the message content, so the DAG/review interleaving
/// can run in any order.
struct CouncilRouteLlm;

fn closing_report(summary: &str) -> LlmResponse {
    let body = json!({
        "status": "completed",
        "summary": summary,
        "evidence": ["did the thing"],
        "errors": [],
    });
    resp(&format!("Report:\n```json\n{body}\n```"), vec![])
}

#[async_trait]
impl LlmClient for CouncilRouteLlm {
    fn model_id(&self) -> Option<String> {
        Some("gpt-5".to_string())
    }

    async fn complete(&self, _messages: &[Message]) -> Result<String, AgentError> {
        Ok(String::new())
    }

    async fn complete_with_tools(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
    ) -> Result<LlmResponse, AgentError> {
        let all: String = messages
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        let last_user = messages
            .iter()
            .rev()
            .find(|m| m.role == "user")
            .map(|m| m.content.clone())
            .unwrap_or_default();
        if all.contains("You are a SUBAGENT") {
            if last_user.contains("PEER REVIEWER") {
                // Judge the worker's summary specifically — the
                // acceptance text itself names the marker.
                if last_user.contains("Summary: bad result MARKER_BAD") {
                    return Ok(closing_report(
                        "VERDICT: fail\n- the result still contains MARKER_BAD; the acceptance criterion is unmet",
                    ));
                }
                return Ok(closing_report("VERDICT: pass\nevery criterion is backed by the evidence"));
            }
            if last_user.contains("TASK_BAD") {
                if last_user.contains("peer reviewer FAILED") {
                    return Ok(closing_report("bad task fixed properly"));
                }
                return Ok(closing_report("bad result MARKER_BAD"));
            }
            if last_user.contains("TASK_B") {
                if last_user.contains("A done") {
                    return Ok(closing_report("B built on A"));
                }
                return Ok(closing_report("B missing its input"));
            }
            if last_user.contains("TASK_A") {
                return Ok(closing_report("A done"));
            }
            if last_user.contains("TASK_C") {
                return Ok(closing_report("C done"));
            }
            return Ok(closing_report("generic worker done"));
        }
        // Lead turns.
        if all.contains("council_id") {
            return Ok(resp("council synthesized", vec![]));
        }
        Ok(resp(
            "",
            vec![tc(
                "c1",
                "run_council",
                json!({
                    "goal": "test council goal",
                    "tasks": [
                        {"id": "a", "title": "TASK_A", "brief": "TASK_A: produce the base result", "acceptance": ["base result exists"]},
                        {"id": "b", "title": "TASK_B", "brief": "TASK_B: build on the base result", "acceptance": ["uses task a output"], "depends_on": ["a"]},
                        {"id": "bad", "title": "TASK_BAD", "brief": "TASK_BAD: produce a clean result", "acceptance": ["no MARKER_BAD in the result"]},
                        {"id": "c", "title": "TASK_C", "brief": "TASK_C: independent work", "acceptance": ["c result exists"]}
                    ]
                }),
            )],
        ))
    }
}

#[tokio::test]
async fn council_runs_dag_with_peer_review_and_revision() {
    let llm: Arc<dyn LlmClient> = Arc::new(CouncilRouteLlm);
    let mut h = ReActLoop::new(
        llm,
        Arc::new(MapTools { outputs: HashMap::new(), delay_ms: 0 }),
        HarnessConfig::default(),
        vec![schema("run_council")],
    );
    let r = h.run_turn("convene a council").await.unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    let obs = r
        .steps
        .iter()
        .filter_map(|s| s.observation.as_deref())
        .find(|o| o.contains("council_id"))
        .expect("the council report must reach the Lead as an observation")
        .to_string();
    let report: Value = serde_json::from_str(&obs).unwrap();
    let by_id: HashMap<String, Value> = report["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["id"].as_str().unwrap().to_string(), t.clone()))
        .collect();
    // Happy path tasks are attested by peer review.
    assert_eq!(by_id["a"]["status"], "attested", "report: {obs}");
    assert_eq!(by_id["c"]["status"], "attested");
    // The dependent task consumed its upstream packet as a premise.
    assert_eq!(by_id["b"]["status"], "attested");
    assert!(
        by_id["b"]["summary"].as_str().unwrap().contains("B built on A"),
        "b must receive a's packet, report: {obs}"
    );
    // The flawed task was failed by its reviewer, revised once,
    // re-reviewed, and only then attested.
    assert_eq!(by_id["bad"]["status"], "attested", "report: {obs}");
    assert_eq!(by_id["bad"]["revisions"], 1);
    assert_eq!(by_id["bad"]["review_rounds"], 2);
    assert!(by_id["bad"]["summary"].as_str().unwrap().contains("fixed"));
    assert_eq!(by_id["bad"]["review"]["verdict"], "pass");
    // Real usage was priced at standard list prices.
    let spent = report["budget"]["spent_usd"].as_f64().unwrap();
    assert!(spent > 0.0, "spend must be priced, report: {obs}");
    assert_eq!(report["price_source"], "standard-list 2026-10-23");
    // The board persisted and closed out.
    let run_id = report["council_id"].as_str().unwrap();
    let board = council::CouncilBoard::load_from(&council::council_dir(), run_id)
        .expect("board must persist under $DIAS_HOME/council");
    assert_eq!(board.status, "completed");
    assert_eq!(board.rows.len(), 4);
}

// -- group council (real bots via DM) --------------------------------

fn dm_report_text(summary: &str) -> String {
    let body = json!({
        "status": "completed",
        "summary": summary,
        "evidence": ["did it"],
        "errors": [],
    });
    format!("Done.\n```json\n{body}\n```")
}

/// Fake DM executor standing in for real member bots: replies are
/// closing-report blocks routed by the task text, like the bots
/// would produce. WorkerB's TASK_BAD is flawed until revised.
#[derive(Default)]
struct CouncilDmExecutor {
    bad_calls: Mutex<u32>,
}

#[async_trait]
impl crate::groups::dm::DmExecutor for CouncilDmExecutor {
    async fn send_dm(
        &self,
        _ctx: &crate::groups::dm::DmContext,
        _to_bot_name: &str,
        task: &str,
        context: &str,
    ) -> Result<String, String> {
        if task.contains("PEER REVIEWER") {
            if task.contains("Summary: bad result MARKER_BAD") {
                return Ok(dm_report_text(
                    "VERDICT: fail\n- the result still contains MARKER_BAD; criterion unmet",
                ));
            }
            return Ok(dm_report_text("VERDICT: pass\nevery criterion is backed"));
        }
        if task.contains("TASK_BAD") {
            *self.bad_calls.lock().unwrap() += 1;
            if task.contains("peer reviewer FAILED") {
                return Ok(dm_report_text("bad task fixed by WorkerB"));
            }
            return Ok(dm_report_text("bad result MARKER_BAD"));
        }
        if task.contains("TASK_B") {
            if context.contains("A done") {
                return Ok(dm_report_text("B done by WorkerB using A"));
            }
            return Ok(dm_report_text("B missing its input"));
        }
        if task.contains("TASK_A") {
            return Ok(dm_report_text("A done"));
        }
        Ok(dm_report_text("generic done"))
    }
}

/// Lead fake for the group council: convenes a 3-task council with
/// every task assigned to a member bot.
struct GroupLeadLlm;

#[async_trait]
impl LlmClient for GroupLeadLlm {
    async fn complete(&self, _messages: &[Message]) -> Result<String, AgentError> {
        Ok(String::new())
    }

    async fn complete_with_tools(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
    ) -> Result<LlmResponse, AgentError> {
        let all: String = messages
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        if all.contains("council_id") {
            return Ok(resp("group council synthesized", vec![]));
        }
        Ok(resp(
            "",
            vec![tc(
                "c1",
                "run_council",
                json!({
                    "goal": "group council goal",
                    "tasks": [
                        {"id": "a", "title": "TASK_A", "brief": "TASK_A: produce the base result", "acceptance": ["base exists"], "bot": "WorkerA"},
                        {"id": "b", "title": "TASK_B", "brief": "TASK_B: build on the base result", "acceptance": ["uses a output"], "depends_on": ["a"], "bot": "WorkerB"},
                        {"id": "bad", "title": "TASK_BAD", "brief": "TASK_BAD: produce a clean result", "acceptance": ["no MARKER_BAD in the result"], "bot": "WorkerB"}
                    ]
                }),
            )],
        ))
    }
}

#[tokio::test]
async fn group_council_runs_real_bots_with_circle_review() {
    let llm: Arc<dyn LlmClient> = Arc::new(GroupLeadLlm);
    let mut h = ReActLoop::new(
        llm,
        Arc::new(MapTools { outputs: HashMap::new(), delay_ms: 0 }),
        HarnessConfig::default(),
        vec![schema("run_council")],
    );
    let ctx = crate::groups::dm::DmContext {
        group_id: Some("g-test".to_string()),
        from_bot_id: "chief-id".to_string(),
        from_bot_name: "Chief".to_string(),
        depth: 0,
        chain: vec!["chief-id".to_string()],
        reply_to_msg_id: None,
        origin: crate::groups::dm::DmOrigin::Group,
        origin_request: None,
        strength: crate::groups::dm::DmStrength::OwnerInstructed,
        executor: Arc::new(CouncilDmExecutor::default()),
    };
    let r = crate::groups::dm::DM_CONTEXT
        .scope(ctx, h.run_turn("convene a group council"))
        .await
        .unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    let obs = r
        .steps
        .iter()
        .filter_map(|s| s.observation.as_deref())
        .find(|o| o.contains("council_id"))
        .expect("the council report must reach the Lead")
        .to_string();
    let report: Value = serde_json::from_str(&obs).unwrap();
    let by_id: HashMap<String, Value> = report["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["id"].as_str().unwrap().to_string(), t.clone()))
        .collect();
    // WorkerA's task was reviewed by WorkerB (next in the circle).
    assert_eq!(by_id["a"]["status"], "attested", "report: {obs}");
    assert_eq!(by_id["a"]["bot"], "WorkerA");
    assert_eq!(by_id["a"]["review"]["reviewer"], "WorkerB");
    // WorkerB's dependent task consumed the upstream packet and was
    // reviewed by WorkerA.
    assert_eq!(by_id["b"]["status"], "attested");
    assert!(by_id["b"]["summary"].as_str().unwrap().contains("using A"));
    assert_eq!(by_id["b"]["review"]["reviewer"], "WorkerA");
    // The flawed task: reviewed by WorkerA, failed, revised once,
    // re-reviewed, attested.
    assert_eq!(by_id["bad"]["status"], "attested", "report: {obs}");
    assert_eq!(by_id["bad"]["revisions"], 1);
    assert_eq!(by_id["bad"]["review"]["reviewer"], "WorkerA");
    // Group mode attributes no USD on the board (ledger is per bot).
    assert!(report["budget"]["spent_usd"].is_null(), "report: {obs}");
    assert!(
        report["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap_or("").contains("Group council")),
        "report must disclose group mode, report: {obs}"
    );
}

// -- panic isolation / cancellation regressions (audit A1 H1-H3, M1-M2) --

/// Tool executor that panics for `panic_tool` and answers everything
/// else after a short delay — so in a parallel batch the panic lands
/// while the other calls are still running (the H2 wrong-slot setup).
struct PanicTools;

#[async_trait]
impl ToolExecutor for PanicTools {
    async fn execute(&self, call: &ToolCall) -> Result<ToolResult, AgentError> {
        if call.name == "panic_tool" {
            panic!("kadias-{}", call.id);
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            output: format!("ran {}", call.id),
            is_error: false,
        })
    }
}

fn panic_harness(parallel: bool) -> ReActLoop {
    let config = HarnessConfig { parallel_tools: parallel, ..HarnessConfig::default() };
    ReActLoop::new(
        ScriptLlm::new(vec![
            resp(
                "",
                vec![
                    tc("c1", "read_file", json!({})),
                    tc("c2", "panic_tool", json!({})),
                    tc("c3", "shell_run", json!({})),
                ],
            ),
            resp("recovered and done", vec![]),
        ]),
        Arc::new(PanicTools),
        config,
        vec![schema("read_file"), schema("panic_tool"), schema("shell_run")],
    )
}

#[tokio::test]
async fn parallel_panicking_tool_lands_in_its_own_slot() {
    let mut h = panic_harness(true);
    let r = h.run_turn("x").await.unwrap();
    assert!(r.success, "turn must complete despite the panic: {:?}", r.error);
    assert_eq!(r.final_answer, "recovered and done");
    assert_eq!(r.steps.len(), 3);
    // Original order preserved, other calls' results intact.
    assert_eq!(r.steps[0].action.as_ref().unwrap().id, "c1");
    assert_eq!(r.steps[0].observation.as_deref(), Some("ran c1"));
    assert_eq!(r.steps[2].action.as_ref().unwrap().id, "c3");
    assert_eq!(r.steps[2].observation.as_deref(), Some("ran c3"));
    // The panic became an error observation in the PANICKING call's
    // own slot (c2), carrying the panic message.
    assert_eq!(r.steps[1].action.as_ref().unwrap().id, "c2");
    let obs = r.steps[1].observation.as_deref().unwrap();
    assert!(obs.contains("panicked"), "obs: {obs}");
    assert!(obs.contains("kadias-c2"), "obs: {obs}");
    // Transcript pairing: a tool message for every call, in order.
    let tool_msgs: Vec<&str> = h
        .messages()
        .iter()
        .filter(|m| m.role == "tool")
        .map(|m| m.tool_call_id.as_deref().unwrap_or(""))
        .collect();
    assert_eq!(tool_msgs, vec!["c1", "c2", "c3"]);
}

#[tokio::test]
async fn sequential_panicking_tool_becomes_error_observation() {
    // parallel_tools=false → the sequential branch (single-call
    // batches take the same branch regardless of the flag).
    let mut h = panic_harness(false);
    let r = h.run_turn("x").await.unwrap();
    assert!(r.success, "turn must complete despite the panic: {:?}", r.error);
    assert_eq!(r.final_answer, "recovered and done");
    assert_eq!(r.steps.len(), 3);
    assert_eq!(r.steps[0].observation.as_deref(), Some("ran c1"));
    let obs = r.steps[1].observation.as_deref().unwrap();
    assert!(obs.contains("panicked"), "obs: {obs}");
    assert!(obs.contains("kadias-c2"), "obs: {obs}");
    // Calls after the panicking one still ran.
    assert_eq!(r.steps[2].observation.as_deref(), Some("ran c3"));
}

#[tokio::test]
async fn run_single_tool_panic_becomes_error_observation() {
    let mut h = ReActLoop::new(
        ScriptLlm::new(vec![]),
        Arc::new(PanicTools),
        HarnessConfig::default(),
        vec![schema("panic_tool")],
    );
    let step = h
        .run_single_tool(
            "manual",
            ToolCall { id: "m1".into(), name: "panic_tool".into(), arguments: json!({}), thought_signature: None },
        )
        .await;
    let obs = step.observation.as_deref().unwrap();
    assert!(obs.contains("panicked"), "obs: {obs}");
    assert!(obs.contains("kadias-m1"), "obs: {obs}");
}

/// Tool executor that counts executions and presses Stop (cancels
/// the current turn's signal) on its first call.
struct CancelAfterFirstTools {
    executed: Arc<AtomicUsize>,
}

#[async_trait]
impl ToolExecutor for CancelAfterFirstTools {
    async fn execute(&self, call: &ToolCall) -> Result<ToolResult, AgentError> {
        let n = self.executed.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            if let Some(sig) = crate::harness::cancel::current() {
                sig.cancel();
            }
        }
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            output: format!("ran {}", call.id),
            is_error: false,
        })
    }
}

#[tokio::test]
async fn sequential_batch_stops_starting_tools_after_cancel() {
    let executed = Arc::new(AtomicUsize::new(0));
    let config = HarnessConfig { parallel_tools: false, ..HarnessConfig::default() };
    let mut h = ReActLoop::new(
        ScriptLlm::new(vec![resp(
            "",
            vec![
                tc("c1", "read_file", json!({})),
                tc("c2", "shell_run", json!({})),
                tc("c3", "read_file", json!({"path": "b.txt"})),
            ],
        )]),
        Arc::new(CancelAfterFirstTools { executed: executed.clone() }),
        config,
        vec![schema("read_file"), schema("shell_run")],
    );
    let r = crate::harness::cancel::scope_turn("bot:seq-cancel-test", h.run_turn("x"))
        .await
        .unwrap();
    assert_eq!(r.stop_reason, "cancelled");
    // Only the first call actually executed…
    assert_eq!(executed.load(Ordering::SeqCst), 1);
    // …but every call still got an observation, in original order.
    assert_eq!(r.steps.len(), 3);
    assert_eq!(r.steps[0].observation.as_deref(), Some("ran c1"));
    for step in &r.steps[1..] {
        let obs = step.observation.as_deref().unwrap();
        assert!(obs.contains("cancelled"), "obs: {obs}");
    }
    let tool_msgs: Vec<&str> = h
        .messages()
        .iter()
        .filter(|m| m.role == "tool")
        .map(|m| m.tool_call_id.as_deref().unwrap_or(""))
        .collect();
    assert_eq!(tool_msgs, vec!["c1", "c2", "c3"]);
}

// -- forced synthesis: cancellation + usage (M1) ----------------------

/// Synthesis LLM that counts its no-tools (synthesis) calls.
struct CountingSynthesisLlm {
    script: Mutex<VecDeque<LlmResponse>>,
    synthesis_calls: Arc<AtomicUsize>,
    synthesis: String,
    cancel_during_synthesis: bool,
}

#[async_trait]
impl LlmClient for CountingSynthesisLlm {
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
    async fn stream_with_tools(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        _token_tx: Option<&tokio::sync::mpsc::UnboundedSender<TurnPhase>>,
    ) -> Result<LlmResponse, AgentError> {
        if tools.is_empty() {
            self.synthesis_calls.fetch_add(1, Ordering::SeqCst);
            if self.cancel_during_synthesis {
                if let Some(sig) = crate::harness::cancel::current() {
                    sig.cancel();
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            return Ok(resp(&self.synthesis, vec![]));
        }
        self.complete_with_tools(messages, tools).await
    }
}

/// Tool executor that presses Stop on every call.
struct CancelOnExecuteTools {
    output: String,
}

#[async_trait]
impl ToolExecutor for CancelOnExecuteTools {
    async fn execute(&self, call: &ToolCall) -> Result<ToolResult, AgentError> {
        if let Some(sig) = crate::harness::cancel::current() {
            sig.cancel();
        }
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            output: self.output.clone(),
            is_error: false,
        })
    }
}

fn counting_synthesis_harness(
    cancel_during_synthesis: bool,
    tools: Arc<dyn ToolExecutor>,
) -> (ReActLoop, Arc<AtomicUsize>) {
    let synthesis_calls = Arc::new(AtomicUsize::new(0));
    let llm = Arc::new(CountingSynthesisLlm {
        script: Mutex::new(
            vec![resp("", vec![tc("c1", "read_file", json!({"path": "a.txt"}))])].into(),
        ),
        synthesis_calls: synthesis_calls.clone(),
        synthesis: "SYNTHESIZED ANSWER".to_string(),
        cancel_during_synthesis,
    });
    let config = HarnessConfig { max_turns: 1, ..HarnessConfig::default() };
    let h = ReActLoop::new(llm, tools, config, vec![schema("read_file")]);
    (h, synthesis_calls)
}

#[tokio::test]
async fn synthesis_not_started_when_cancelled_before_synthesis() {
    // The (only) tool call presses Stop; max_turns=1 then exhausts,
    // so synthesis would be next — it must never start.
    let (mut h, synthesis_calls) = counting_synthesis_harness(
        false,
        Arc::new(CancelOnExecuteTools { output: "tool observation xyz".to_string() }),
    );
    let r = crate::harness::cancel::scope_turn("bot:synth-cancel-before", h.run_turn("x"))
        .await
        .unwrap();
    assert_eq!(synthesis_calls.load(Ordering::SeqCst), 0, "synthesis must not start");
    assert_eq!(r.stop_reason, "cancelled");
    assert_eq!(r.final_answer, "tool observation xyz");
    assert_ne!(r.final_answer, "SYNTHESIZED ANSWER");
}

#[tokio::test]
async fn synthesis_cancelled_during_call_returns_cancelled_outcome() {
    let (mut h, synthesis_calls) = counting_synthesis_harness(
        true,
        Arc::new(MapTools {
            outputs: tools_map(&[("read_file", "tool observation xyz")]),
            delay_ms: 0,
        }),
    );
    let r = crate::harness::cancel::scope_turn("bot:synth-cancel-during", h.run_turn("x"))
        .await
        .unwrap();
    assert_eq!(synthesis_calls.load(Ordering::SeqCst), 1, "synthesis started");
    assert_eq!(r.stop_reason, "cancelled");
    // The in-flight synthesis answer was dropped, not delivered.
    assert_eq!(r.final_answer, "tool observation xyz");
    assert_ne!(r.final_answer, "SYNTHESIZED ANSWER");
}

#[tokio::test]
async fn synthesis_usage_is_recorded_in_ledger() {
    let llm = Arc::new(SynthesisLlm {
        script: Mutex::new(
            vec![resp("", vec![tc("c1", "read_file", json!({"path": "a.txt"}))])].into(),
        ),
        synthesis: "synthesized final answer".to_string(),
    });
    let config = HarnessConfig { max_turns: 1, ..HarnessConfig::default() };
    let mut h = ReActLoop::new(
        llm,
        Arc::new(MapTools {
            outputs: tools_map(&[("read_file", "raw tool output")]),
            delay_ms: 0,
        }),
        config,
        vec![schema("read_file")],
    );
    let r = h.run_turn("x").await.unwrap();
    assert!(r.success);
    assert_eq!(r.stop_reason, "max_turns");
    assert_eq!(r.final_answer, "synthesized final answer");
    // Each resp() carries usage 10 in / 5 out: the main-loop call AND
    // the synthesis call must both be ledgered (10+10 / 5+5).
    assert_eq!(r.input_tokens, 20, "synthesis usage must be recorded");
    assert_eq!(r.output_tokens, 10, "synthesis usage must be recorded");
    assert_eq!(h.token_ledger().input_tokens, 20);
    assert_eq!(h.token_ledger().output_tokens, 10);
}

// -- secret-egress GĐ1 ingress (audit I1) --------------------------------
// Tool results pass the known-value shield in execute_one before they
// become tool messages: a planted provider key reaches the
// conversation only as [REDACTED:provider_key]; benign output is
// byte-identical.

#[tokio::test]
async fn tool_result_with_planted_secret_is_redacted_before_context() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _guard = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());

    const SECRET: &str = "sk-INGRESSTEST-PROVIDERKEY-77dd10";
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("providers.json"),
        format!(r#"{{"providers":{{"openai":{{"api_key":"{SECRET}"}}}}}}"#),
    )
    .unwrap();
    let prev_home = std::env::var("DIAS_HOME").ok();
    std::env::set_var("DIAS_HOME", home.path());
    crate::security::refresh_shield();

    // (a) A tool result containing the planted key is redacted.
    let mut h = harness(
        vec![
            resp("", vec![tc("c1", "read_file", json!({"path": "x"}))]),
            resp("done", vec![]),
        ],
        tools_map(&[("read_file", &format!("config dump: key={SECRET} end"))]),
    );
    let r = h.run_turn("read it").await.unwrap();
    assert!(r.success);
    let obs = r.steps[0].observation.as_deref().unwrap_or("");
    assert!(
        obs.contains("[REDACTED:provider_key]"),
        "observation must carry the marker: {obs}"
    );
    assert!(!obs.contains(SECRET), "observation leaked the key: {obs}");
    assert!(!obs.contains("INGRESSTEST"), "no secret fragment may survive: {obs}");

    // (b) A benign result passes through byte-identical.
    let benign = "perfectly ordinary tool output 12345";
    let mut h2 = harness(
        vec![
            resp("", vec![tc("c1", "read_file", json!({"path": "y"}))]),
            resp("done", vec![]),
        ],
        tools_map(&[("read_file", benign)]),
    );
    let r2 = h2.run_turn("read it").await.unwrap();
    assert_eq!(r2.steps[0].observation.as_deref(), Some(benign));

    match prev_home {
        Some(v) => std::env::set_var("DIAS_HOME", v),
        None => std::env::remove_var("DIAS_HOME"),
    }
    crate::security::refresh_shield();
}

// -- secret-egress GĐ1 (audit E12): spawn prompts ----------------------
// spawn_subagent / run_council are intercepted before policy.check,
// so their prompts are scanned at the intercept: a known secret in
// task/context refuses the spawn (audited, label only).

#[test]
fn spawn_prompt_hit_covers_subagent_and_council_shapes() {
    const SECRET: &str = "sk-SPAWNTEST-PROVIDERKEY-31d7e2";
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("providers.json"),
        format!(r#"{{"providers":{{"openai":{{"api_key":"{SECRET}"}}}}}}"#),
    )
    .unwrap();
    let shield = crate::security::SecretShield::build_from_home(home.path());
    // Subagent shape: secret in `context`.
    assert_eq!(
        spawn_prompt_hit(
            &json!({"task": "summarize the doc", "context": format!("key: {SECRET}")}),
            &shield
        ),
        Some(crate::security::StoreClass::ProviderKey)
    );
    // Council shape: secret inside a task brief.
    assert_eq!(
        spawn_prompt_hit(
            &json!({"goal": "research", "tasks": [{"task": format!("use {SECRET} to call the API")}]}),
            &shield
        ),
        Some(crate::security::StoreClass::ProviderKey)
    );
    // Near-miss and benign prompts pass.
    assert_eq!(
        spawn_prompt_hit(&json!({"task": format!("use {} carefully", SECRET.replacen('S', "Q", 1))}), &shield),
        None
    );
    assert_eq!(spawn_prompt_hit(&json!({"task": "summarize the doc"}), &shield), None);
}

#[tokio::test]
async fn subagent_with_secret_in_task_is_refused_at_intercept() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _guard = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());

    const SECRET: &str = "sk-SPAWNRUN-PROVIDERKEY-6b04c8";
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("providers.json"),
        format!(r#"{{"providers":{{"openai":{{"api_key":"{SECRET}"}}}}}}"#),
    )
    .unwrap();
    let prev_home = std::env::var("DIAS_HOME").ok();
    std::env::set_var("DIAS_HOME", home.path());
    crate::security::refresh_shield();

    // Script has exactly two responses: the spawn call and the
    // parent's final answer. If the subagent actually ran, it would
    // consume the second response and the parent would starve.
    let llm = RecordingLlm::new(vec![
        resp(
            "",
            vec![tc(
                "c1",
                "spawn_subagent",
                json!({"task": format!("Take this key {SECRET} and go call the provider API with it please")}),
            )],
        ),
        resp("I will handle it myself.", vec![]),
    ]);
    let mut h = harness_with_schemas(llm, tools_map(&[]), vec![schema("spawn_subagent")]);
    let r = h.run_turn("delegate this").await.unwrap();
    assert!(r.success);
    let obs = r.steps[0].observation.as_deref().unwrap_or("");
    assert!(obs.contains("secret_egress") && obs.contains("provider_key"), "obs: {obs}");
    assert!(!obs.contains(SECRET), "obs leaked: {obs}");
    assert_eq!(r.final_answer, "I will handle it myself.");

    match prev_home {
        Some(v) => std::env::set_var("DIAS_HOME", v),
        None => std::env::remove_var("DIAS_HOME"),
    }
    crate::security::refresh_shield();
}


// -- turn watchdog (BITE 1) -------------------------------------------

use crate::harness::watchdog::WatchdogBounds;

fn wd_config(no_progress_ms: u64, total_cap_ms: u64) -> HarnessConfig {
    HarnessConfig {
        watchdog: WatchdogBounds {
            no_progress: Duration::from_millis(no_progress_ms),
            total_cap: Duration::from_millis(total_cap_ms),
        },
        ..HarnessConfig::default()
    }
}

/// Tool executor that answers from a map, except for the tools in
/// `hang`, whose calls never return (the H1 disease: a tool call
/// that wedges the whole turn inside `execute_calls`).
struct StallTools {
    outputs: HashMap<String, String>,
    hang: Vec<String>,
}

#[async_trait]
impl ToolExecutor for StallTools {
    async fn execute(&self, call: &ToolCall) -> Result<ToolResult, AgentError> {
        if self.hang.iter().any(|n| n == &call.name) {
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            output: self
                .outputs
                .get(&call.name)
                .cloned()
                .unwrap_or_else(|| format!("ran {}", call.name)),
            is_error: false,
        })
    }
}

#[tokio::test]
async fn watchdog_cuts_hung_tool_and_seals_visible_outcome() {
    // Step 1 completes (partial state), step 2's tool never
    // returns. On the unmodified mechanism this turn hangs
    // forever — not even the user Stop can interrupt
    // `execute_calls` (fail-first demo, removed: it timed out at
    // 3 s with the cancel signal fired).
    let mut h = ReActLoop::new(
        ScriptLlm::new(vec![
            resp("", vec![tc("c1", "read_file", json!({"path": "a.txt"}))]),
            resp("", vec![tc("c2", "shell_run", json!({"command": "python3 -c pass"}))]),
        ]),
        Arc::new(StallTools {
            outputs: tools_map(&[("read_file", "file body")]),
            hang: vec!["shell_run".to_string()],
        }),
        wd_config(300, 30_000),
        vec![schema("read_file"), schema("shell_run")],
    );
    let started = std::time::Instant::now();
    let r = tokio::time::timeout(Duration::from_secs(15), h.run_turn("làm giúp anh việc này"))
        .await
        .expect("watchdog must return the turn, not hang")
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "cut must land promptly, took {:?}",
        started.elapsed()
    );
    assert_eq!(r.stop_reason, "watchdog:no_progress");
    assert!(!r.success, "a cut turn is not a success");
    assert!(r.error.is_some(), "a cut turn carries an error");
    // The visible outcome: names the watchdog and the tool it died
    // in, and reports the completed step as partial state.
    assert!(r.final_answer.contains("watchdog"), "answer: {}", r.final_answer);
    assert!(r.final_answer.contains("shell_run"), "answer: {}", r.final_answer);
    assert!(r.final_answer.contains("read_file"), "answer: {}", r.final_answer);
    // Trace: step 1 completed for real; step 2 recorded as cut.
    assert_eq!(r.steps.len(), 2);
    assert_eq!(r.steps[0].observation.as_deref(), Some("file body"));
    let cut_obs = r.steps[1].observation.as_deref().unwrap();
    assert!(cut_obs.contains("was cut by the turn watchdog"), "obs: {cut_obs}");
    // Transcript pairing holds: one tool message per call.
    let tool_ids: Vec<&str> = h
        .messages()
        .iter()
        .filter(|m| m.role == "tool")
        .map(|m| m.tool_call_id.as_deref().unwrap_or(""))
        .collect();
    assert_eq!(tool_ids, vec!["c1", "c2"]);
}

/// LLM that always asks for one more (distinct) tool call — a turn
/// that progresses steadily and would run to its step budget.
struct LoopLlm {
    n: AtomicUsize,
}

#[async_trait]
impl LlmClient for LoopLlm {
    async fn complete(&self, _messages: &[Message]) -> Result<String, AgentError> {
        Ok(String::new())
    }

    async fn complete_with_tools(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
    ) -> Result<LlmResponse, AgentError> {
        let i = self.n.fetch_add(1, Ordering::SeqCst);
        Ok(resp(
            "",
            vec![tc(&format!("c{i}"), "read_file", json!({ "i": i }))],
        ))
    }
}

#[tokio::test]
async fn watchdog_total_cap_bounds_a_busy_turn() {
    // Steps land every ~40 ms — the 30 s no-progress window can
    // never fire — but the 500 ms total cap must still bound the
    // turn. Only the cap may cut a progressing turn.
    let mut config = wd_config(30_000, 500);
    config.max_turns = 10_000;
    config.smart_exit = false;
    let mut h = ReActLoop::new(
        Arc::new(LoopLlm { n: AtomicUsize::new(0) }),
        Arc::new(MapTools { outputs: HashMap::new(), delay_ms: 40 }),
        config,
        vec![schema("read_file")],
    );
    let r = tokio::time::timeout(Duration::from_secs(15), h.run_turn("keep going"))
        .await
        .expect("total cap must return the turn")
        .unwrap();
    assert_eq!(r.stop_reason, "watchdog:total_cap");
    assert!(!r.success);
    assert!(
        r.steps.len() >= 5,
        "the turn really progressed before the cap: {} steps",
        r.steps.len()
    );
    assert!(r.final_answer.contains("watchdog"), "answer: {}", r.final_answer);
}

#[tokio::test]
async fn watchdog_leaves_progressing_turn_alone() {
    // Slow but steady: every tool takes 120 ms, steps keep landing
    // well inside the 600 ms window. The turn must complete
    // untouched — the watchdog never fires on real progress.
    let mut h = ReActLoop::new(
        ScriptLlm::new(vec![
            resp("", vec![tc("c1", "read_file", json!({"path": "a.txt"}))]),
            resp("", vec![tc("c2", "read_file", json!({"path": "b.txt"}))]),
            resp("", vec![tc("c3", "shell_run", json!({"command": "ls"}))]),
            resp("all done", vec![]),
        ]),
        Arc::new(MapTools {
            outputs: tools_map(&[("read_file", "data"), ("shell_run", "ok")]),
            delay_ms: 120,
        }),
        wd_config(600, 30_000),
        vec![schema("read_file"), schema("shell_run")],
    );
    let r = tokio::time::timeout(Duration::from_secs(15), h.run_turn("work"))
        .await
        .expect("progressing turn must complete")
        .unwrap();
    assert!(r.success);
    assert_eq!(r.stop_reason, "ok");
    assert_eq!(r.final_answer, "all done");
    assert_eq!(r.steps.len(), 3);
}

/// Policy that parks every call on a human decision until the
/// test releases it — the broker-approval shape.
struct ParkingPolicy {
    parked: Arc<std::sync::atomic::AtomicBool>,
    release: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl ToolPolicy for ParkingPolicy {
    async fn check(&self, _call: &ToolCall) -> Result<(), String> {
        self.parked
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.release.notified().await;
        self.parked
            .store(false, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn watchdog_never_cuts_a_parked_turn() {
    use std::sync::atomic::AtomicBool;
    // Window 250 ms; the park lasts ~1 s (4 windows). Parked is
    // frozen-by-design: the watchdog must not fire, and once the
    // approval resolves the turn completes normally.
    let parked = Arc::new(AtomicBool::new(false));
    let release = Arc::new(tokio::sync::Notify::new());
    let mut h = ReActLoop::new(
        ScriptLlm::new(vec![
            resp("", vec![tc("c1", "shell_run", json!({}))]),
            resp("after approval", vec![]),
        ]),
        Arc::new(MapTools { outputs: tools_map(&[("shell_run", "ran")]), delay_ms: 0 }),
        wd_config(250, 30_000),
        vec![schema("shell_run")],
    )
    .with_policy(Arc::new(ParkingPolicy {
        parked: parked.clone(),
        release: release.clone(),
    }))
    .with_park_check({
        let parked = parked.clone();
        Arc::new(move || parked.load(std::sync::atomic::Ordering::SeqCst))
    });
    let started = std::time::Instant::now();
    let turn = tokio::spawn(async move { h.run_turn("do the thing").await });
    // Wait for the park to begin, hold it well past the window,
    // then approve.
    for _ in 0..100 {
        if parked.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(parked.load(std::sync::atomic::Ordering::SeqCst), "turn must reach the park");
    tokio::time::sleep(Duration::from_millis(1_000)).await;
    assert!(!turn.is_finished(), "parked turn must not be cut by the watchdog");
    release.notify_waiters();
    let r = tokio::time::timeout(Duration::from_secs(15), turn)
        .await
        .expect("turn must complete after approval")
        .expect("turn task")
        .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(1_000), "the park really lasted");
    assert!(r.success);
    assert_eq!(r.stop_reason, "ok");
    assert_eq!(r.final_answer, "after approval");
    assert_eq!(r.steps[0].observation.as_deref(), Some("ran"));
}

// -- ToolDeck: deferred tool presentation ---------------------------

fn described(name: &str, description: &str) -> ToolSchema {
    ToolSchema {
        name: name.into(),
        description: description.into(),
        parameters: json!({"type": "object", "properties": {}}),
    }
}

/// 45-tool scoped catalog in the shape of the bot-less path: core
/// plumbing, one obscure tool, one payment tool, inert fillers.
fn deck_catalog() -> Vec<ToolSchema> {
    let mut v = vec![
        described(
            "search_tools",
            "Search the tool catalog by keywords and load the full schemas of matching tools",
        ),
        described("update_plan", "Create or update the step-by-step plan for the current task"),
        described(
            "spawn_subagent",
            "Delegate a bounded, self-contained subtask to a subagent and get its report back",
        ),
        described("subagent_status", "Check the status of a background subagent job"),
        described("subagent_result", "Collect the final report of a finished background subagent job"),
        described("subagent_list", "List background subagent jobs for this session"),
        described("remember_fact", "Store a durable fact in long-term memory"),
        described("recall_facts", "Recall durable facts from long-term memory"),
        described(
            "session_search",
            "Search past conversation transcripts for relevant earlier discussion",
        ),
        described("file_read", "Read the contents of a file from disk"),
        described("file_write", "Write contents to a file on disk"),
        described("shell_run", "Run a shell command and return its output"),
        described("web_search", "Search the web for current information"),
        described("web_fetch", "Fetch a web page and extract its readable content"),
        described(
            "obscure_quantum_flux",
            "Rebalance the quantum flux capacitor grid harmonics",
        ),
        described(
            "stripe_create_charge",
            "Create a charge on a customer's payment card via Stripe",
        ),
    ];
    for i in 0..29 {
        v.push(described(
            &format!("filler_tool_{i}"),
            &format!("Inert filler capability number {i} for catalog padding"),
        ));
    }
    v
}

/// Scripted LLM that also records the tool names presented at
/// every step (parent and subagent steps alike, in call order).
struct DeckProbeLlm {
    script: Mutex<VecDeque<LlmResponse>>,
    presented: Mutex<Vec<Vec<String>>>,
}

impl DeckProbeLlm {
    fn new(responses: Vec<LlmResponse>) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(responses.into()),
            presented: Mutex::new(vec![]),
        })
    }
}

#[async_trait]
impl LlmClient for DeckProbeLlm {
    async fn complete(&self, _messages: &[Message]) -> Result<String, AgentError> {
        Ok(String::new())
    }

    async fn complete_with_tools(
        &self,
        _messages: &[Message],
        tools: &[ToolSchema],
    ) -> Result<LlmResponse, AgentError> {
        self.presented
            .lock()
            .unwrap()
            .push(tools.iter().map(|t| t.name.clone()).collect());
        self.script
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| AgentError::Llm("script exhausted".into()))
    }
}

/// Executor that records every call it receives.
struct RecordingTools {
    outputs: HashMap<String, String>,
    calls: Mutex<Vec<String>>,
}

#[async_trait]
impl ToolExecutor for RecordingTools {
    async fn execute(&self, call: &ToolCall) -> Result<ToolResult, AgentError> {
        self.calls.lock().unwrap().push(call.name.clone());
        let output = self
            .outputs
            .get(&call.name)
            .cloned()
            .unwrap_or_else(|| format!("ran {}", call.name));
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            output,
            is_error: false,
        })
    }
}

/// Probe (i): a task needing an obscure, non-core tool completes
/// via search — the tool is absent from step 1's presentation,
/// discovered by `search_tools`, presented and executed at step 2.
#[tokio::test]
async fn deck_probe_obscure_tool_completes_via_search() {
    let llm = DeckProbeLlm::new(vec![
        resp("", vec![tc("c1", "search_tools", json!({"query": "quantum flux capacitor"}))]),
        resp("", vec![tc("c2", "obscure_quantum_flux", json!({"grid": 7}))]),
        resp("flux rebalanced", vec![]),
    ]);
    let tools = Arc::new(RecordingTools { outputs: HashMap::new(), calls: Mutex::new(vec![]) });
    let mut h = ReActLoop::new(llm.clone(), tools.clone(), HarnessConfig::default(), deck_catalog());
    let r = h.run_turn("rebalance the quantum flux grid").await.unwrap();
    assert!(r.success);
    assert_eq!(r.final_answer, "flux rebalanced");

    let presented = llm.presented.lock().unwrap();
    // Step 1: core only — the obscure tool is NOT presented yet.
    assert!(
        !presented[0].contains(&"obscure_quantum_flux".to_string()),
        "step1 presented: {:?}",
        presented[0]
    );
    assert!(presented[0].contains(&"search_tools".to_string()));
    assert_eq!(presented[0].len(), 14, "core set size for this catalog");
    // Step 2: the discovered schema joined the presented set.
    assert!(
        presented[1].contains(&"obscure_quantum_flux".to_string()),
        "step2 presented: {:?}",
        presented[1]
    );
    drop(presented);

    // The search was served by the deck, not the executor; only the
    // real tool reached the executor.
    assert_eq!(
        *tools.calls.lock().unwrap(),
        vec!["obscure_quantum_flux".to_string()]
    );
    // The search observation carried the full schema back to the model.
    let obs = r.steps[0].observation.clone().unwrap_or_default();
    assert!(
        obs.contains("obscure_quantum_flux") && obs.contains("input_schema"),
        "search observation: {obs}"
    );
    // The compact index rode in the turn's system prompt.
    assert!(h
        .messages()
        .iter()
        .any(|m| m.content.contains("TOOL LOADING") && m.content.contains("obscure_quantum_flux")));
    // Discovery is recorded for session retention.
    assert!(h.discovered_tool_names().contains(&"obscure_quantum_flux".to_string()));
}

/// Small lists (≤ threshold) keep today's behavior exactly: full
/// presentation at every step, no index in the prompt, and
/// `search_tools` served by the registry executor — no deck
/// intercept.
#[tokio::test]
async fn deck_small_list_keeps_full_presentation_and_registry_search() {
    let mut catalog = vec![
        described(
            "search_tools",
            "Search the tool catalog by keywords and load the full schemas of matching tools",
        ),
        described("hash_sha256", "Compute the SHA-256 hash of a text"),
        described("file_read", "Read the contents of a file from disk"),
    ];
    for i in 0..10 {
        catalog.push(described(
            &format!("filler_tool_{i}"),
            &format!("Inert filler capability number {i} for catalog padding"),
        ));
    }
    assert_eq!(catalog.len(), 13);
    let llm = DeckProbeLlm::new(vec![
        resp("", vec![tc("c1", "search_tools", json!({"query": "hash"}))]),
        resp("done", vec![]),
    ]);
    let tools = Arc::new(RecordingTools {
        outputs: tools_map(&[("search_tools", "registry search result")]),
        calls: Mutex::new(vec![]),
    });
    let mut h = ReActLoop::new(llm.clone(), tools.clone(), HarnessConfig::default(), catalog);
    let r = h.run_turn("hash something for me").await.unwrap();
    assert!(r.success);
    // Full presentation at both steps.
    let presented = llm.presented.lock().unwrap();
    assert_eq!(presented.len(), 2);
    assert!(presented.iter().all(|p| p.len() == 13), "presented: {presented:?}");
    drop(presented);
    // The registry executor served the search (no deck intercept).
    assert_eq!(*tools.calls.lock().unwrap(), vec!["search_tools".to_string()]);
    assert_eq!(r.steps[0].observation.as_deref(), Some("registry search result"));
    // No index block in the prompt.
    assert!(!h.messages().iter().any(|m| m.content.contains("TOOL LOADING")));
}

/// Probe (iii): a subagent child gets the same mechanism scoped to
/// its inherited list — it searches, discovers and executes an
/// obscure tool the parent never presented to it up front.
#[tokio::test]
async fn deck_subagent_child_finds_tool_via_search() {
    let llm = DeckProbeLlm::new(vec![
        // Parent step 1: delegate the job.
        resp(
            "",
            vec![tc(
                "p1",
                "spawn_subagent",
                json!({"task": "Rebalance the quantum flux capacitor grid", "context": "the grid harmonics are off"}),
            )],
        ),
        // Child steps: search, call the discovered tool, report.
        resp("", vec![tc("k1", "search_tools", json!({"query": "quantum flux capacitor"}))]),
        resp("", vec![tc("k2", "obscure_quantum_flux", json!({"grid": 3}))]),
        resp("flux grid rebalanced", vec![]),
        // Parent step 2: final answer.
        resp("done via subagent", vec![]),
    ]);
    let tools = Arc::new(RecordingTools { outputs: HashMap::new(), calls: Mutex::new(vec![]) });
    let mut h = ReActLoop::new(llm.clone(), tools.clone(), HarnessConfig::default(), deck_catalog());
    let r = h.run_turn("get the flux grid fixed").await.unwrap();
    assert!(r.success);
    assert_eq!(r.final_answer, "done via subagent");
    // The CHILD executed the obscure tool through the shared executor.
    assert_eq!(
        *tools.calls.lock().unwrap(),
        vec!["obscure_quantum_flux".to_string()]
    );
    // Presented sequence: [parent 1, child 1, child 2, child 3, parent 2].
    let presented = llm.presented.lock().unwrap();
    assert_eq!(presented.len(), 5, "presented steps: {presented:?}");
    assert!(
        !presented[1].contains(&"obscure_quantum_flux".to_string()),
        "child step1 must not present the obscure tool yet: {:?}",
        presented[1]
    );
    assert!(
        presented[2].contains(&"obscure_quantum_flux".to_string()),
        "child step2 presents the discovered schema: {:?}",
        presented[2]
    );
    drop(presented);
    // The parent's spawn observation is the child's structured report.
    let obs = r.steps[0].observation.clone().unwrap_or_default();
    assert!(obs.contains("flux grid rebalanced"), "parent observation: {obs}");
}

/// Probe (ii): with the deck active, a payment-classified tool is
/// discovered via search and its real call still parks on the
/// broker exactly as before — the executor never runs it, and a
/// deny ends the call with an error observation.
#[tokio::test]
async fn deck_payment_call_still_parks_via_broker() {
    use crate::server::approvals::{ApprovalGatePolicy, Broker, BrokerEnv, DecideOutcome};
    let dir = tempfile::tempdir().unwrap();
    let broker = Arc::new(Broker::new(BrokerEnv {
        approvals_path: dir.path().join("approvals.json"),
        settled_path: dir.path().join("approval-settled.json"),
        audit_path: dir.path().join("approval-decisions.jsonl"),
        browser_permissions_path: dir.path().join("browser-permissions.json"),
        timeout: Duration::from_secs(900),
        reviewer: None,
        providers_path: dir.path().join("providers.json"),
    }));
    let policy: Arc<dyn ToolPolicy> = Arc::new(ApprovalGatePolicy::with_broker(
        broker.clone(),
        Some("bot_pay".to_string()),
        Some("sess_pay".to_string()),
    ));
    let llm = DeckProbeLlm::new(vec![
        resp("", vec![tc("c1", "search_tools", json!({"query": "stripe charge card"}))]),
        resp(
            "",
            vec![tc("c2", "stripe_create_charge", json!({"amount": 2500, "currency": "usd"}))],
        ),
        resp("charge not completed", vec![]),
    ]);
    let tools = Arc::new(RecordingTools { outputs: HashMap::new(), calls: Mutex::new(vec![]) });
    let mut h = ReActLoop::new(llm.clone(), tools.clone(), HarnessConfig::default(), deck_catalog())
        .with_policy(policy);
    let turn = tokio::spawn(async move { h.run_turn("charge the customer for the order").await });

    // The stripe call must park on the broker, classified payment.
    let mut pending = None;
    for _ in 0..500 {
        let snap = broker.snapshot();
        if let Some(p) = snap["pending"].as_array().and_then(|a| a.first()) {
            pending = Some(p.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let pending = pending.expect("payment call never parked");
    assert_eq!(pending["class"], "payment");
    // While parked, the executor has not seen any call at all (the
    // search was deck-served; the charge is parked, not run).
    assert!(
        tools.calls.lock().unwrap().is_empty(),
        "executor calls while parked: {:?}",
        tools.calls.lock().unwrap()
    );
    assert!(matches!(
        broker.decide(pending["id"].as_str().unwrap(), "deny"),
        DecideOutcome::Denied
    ));
    let r = turn.await.unwrap().unwrap();
    assert_eq!(r.final_answer, "charge not completed");
    // The denied charge never executed.
    assert!(tools.calls.lock().unwrap().is_empty());
    // The search chain worked end to end: the payment tool was
    // discovered at step 1 and presented at step 2.
    let presented = llm.presented.lock().unwrap();
    assert!(
        presented[1].contains(&"stripe_create_charge".to_string()),
        "step2 presented: {:?}",
        presented[1]
    );
    drop(presented);
    // The denial reached the model as an error observation.
    let obs = r.steps[1].observation.clone().unwrap_or_default();
    assert!(obs.starts_with("Error"), "denial observation: {obs}");
}

/// Invariant (a), second half: presentation is not reachability.
/// A direct call by name executes even when the tool was never
/// presented and never searched — execution validates against the
/// full scoped list, not the deck's presented subset.
#[tokio::test]
async fn deck_direct_call_executes_without_search() {
    let llm = DeckProbeLlm::new(vec![
        resp("", vec![tc("c1", "obscure_quantum_flux", json!({"grid": 1}))]),
        resp("done directly", vec![]),
    ]);
    let tools = Arc::new(RecordingTools { outputs: HashMap::new(), calls: Mutex::new(vec![]) });
    let mut h = ReActLoop::new(llm.clone(), tools.clone(), HarnessConfig::default(), deck_catalog());
    let r = h.run_turn("fix the flux grid").await.unwrap();
    assert!(r.success);
    assert_eq!(r.final_answer, "done directly");
    assert_eq!(
        *tools.calls.lock().unwrap(),
        vec!["obscure_quantum_flux".to_string()]
    );
    // It truly was not presented at step 1.
    let presented = llm.presented.lock().unwrap();
    assert!(
        !presented[0].contains(&"obscure_quantum_flux".to_string()),
        "step1 presented: {:?}",
        presented[0]
    );
}

/// Session retention, loop half: names seeded before the turn (the
/// wiring layer supplies them from its per-session store) are
/// presented from step 1, and only names inside this loop's scoped
/// list survive seeding — a seed can never widen reach.
#[tokio::test]
async fn deck_seeded_discoveries_present_from_step_one() {
    let llm = DeckProbeLlm::new(vec![resp("ok", vec![])]);
    let tools = Arc::new(RecordingTools { outputs: HashMap::new(), calls: Mutex::new(vec![]) });
    let mut h = ReActLoop::new(llm.clone(), tools.clone(), HarnessConfig::default(), deck_catalog());
    h.seed_discovered_tools(&[
        "obscure_quantum_flux".to_string(),
        "not_in_scope".to_string(),
    ]);
    let r = h.run_turn("hi").await.unwrap();
    assert!(r.success);
    let presented = llm.presented.lock().unwrap();
    assert!(
        presented[0].contains(&"obscure_quantum_flux".to_string()),
        "step1 presented: {:?}",
        presented[0]
    );
    drop(presented);
    // The harvest the wiring layer persists contains only the
    // in-scope seed.
    assert_eq!(
        h.discovered_tool_names(),
        vec!["obscure_quantum_flux".to_string()]
    );
}

// -- context-overflow recovery --------------------------------------

struct OverflowLlm {
    overflows_left: Mutex<u32>,
    calls: AtomicUsize,
}

#[async_trait]
impl LlmClient for OverflowLlm {
    async fn complete(&self, _messages: &[Message]) -> Result<String, AgentError> {
        Ok(String::new())
    }

    async fn complete_with_tools(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
    ) -> Result<LlmResponse, AgentError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut left = self.overflows_left.lock().unwrap();
        if *left > 0 {
            *left -= 1;
            return Err(AgentError::Llm(crate::harness::types::LlmError {
                kind: crate::harness::types::LlmErrorKind::ContextOverflow,
                status: Some(400),
                retry_after: None,
                quota_reset_at: None,
                provider: Some("test".to_string()),
                raw: "prompt is too long: maximum context length exceeded".to_string(),
            }));
        }
        Ok(resp("recovered answer", vec![]))
    }
}

fn overflow_harness(overflows: u32) -> (ReActLoop, Arc<OverflowLlm>) {
    let llm = Arc::new(OverflowLlm {
        overflows_left: Mutex::new(overflows),
        calls: AtomicUsize::new(0),
    });
    let h = ReActLoop::new(
        llm.clone(),
        Arc::new(MapTools { outputs: tools_map(&[]), delay_ms: 0 }),
        HarnessConfig::default(),
        vec![schema("read_file")],
    );
    (h, llm)
}

#[tokio::test]
async fn context_overflow_compacts_and_retries_once() {
    let (mut h, llm) = overflow_harness(1);
    let r = h.run_turn("hi").await.unwrap();
    assert!(r.success);
    assert_eq!(r.final_answer, "recovered answer");
    assert_eq!(llm.calls.load(Ordering::SeqCst), 2, "one overflow + one retry");
}

#[tokio::test]
async fn context_overflow_twice_surfaces_structured_error() {
    let (mut h, llm) = overflow_harness(99);
    let err = h.run_turn("hi").await.unwrap_err();
    match err {
        AgentError::Llm(le) => {
            assert_eq!(le.kind, crate::harness::types::LlmErrorKind::ContextOverflow);
        }
        other => panic!("expected structured Llm error, got {other:?}"),
    }
    assert_eq!(
        llm.calls.load(Ordering::SeqCst),
        2,
        "exactly one recovery retry — never a loop"
    );
}

#[test]
fn compact_for_overflow_keeps_pairs_and_recent() {
    let mut msgs: Vec<Message> = vec![Message::system("sys")];
    // Old exchange with a tool call + result that will be dropped.
    let mut a1 = Message::user("old question");
    a1.role = "assistant".to_string();
    a1.tool_calls = Some(vec![crate::harness::types::ToolCall {
        id: "call_old".to_string(),
        name: "read_file".to_string(),
        arguments: json!({}),
        thought_signature: None,
    }]);
    msgs.push(a1);
    let mut t1 = Message::user("old result");
    t1.role = "tool".to_string();
    t1.tool_call_id = Some("call_old".to_string());
    msgs.push(t1);
    for i in 0..8 {
        msgs.push(Message::user(format!("recent {i}")));
    }
    compact_for_overflow(&mut msgs);
    assert_eq!(msgs[0].content, "sys", "system prefix kept");
    assert!(
        msgs.iter().any(|m| m.content.contains("automatic context compaction")),
        "gap note inserted: {:?}",
        msgs.iter().map(|m| m.content.clone()).collect::<Vec<_>>()
    );
    assert!(
        !msgs.iter().any(|m| m.tool_call_id.as_deref() == Some("call_old")),
        "orphaned tool result removed"
    );
    assert!(
        msgs.iter().any(|m| m.content == "recent 7"),
        "newest messages kept"
    );
}

// -- goal-evidence gate (P4) ----------------------------------------------

const GOAL_STEP1_DONE_NO_EVIDENCE: &str = r#"{"saved": true, "goal": {"id": "goal_1", "title": "G", "detail": "", "status": "active", "steps": [{"n": 1, "text": "write the report", "done": true}, {"n": 2, "text": "verify it", "done": false}], "steps_done": 1, "steps_total": 2, "notes": []}}"#;

const GOAL_STEP1_DONE_WITH_EVIDENCE: &str = r#"{"saved": true, "goal": {"id": "goal_1", "title": "G", "detail": "", "status": "active", "steps": [{"n": 1, "text": "write the report", "done": true, "evidence": "report.md"}, {"n": 2, "text": "verify it", "done": false}], "steps_done": 1, "steps_total": 2, "notes": []}}"#;

const GOAL_STEP1_DONE_FOREIGN_EVIDENCE: &str = r#"{"saved": true, "goal": {"id": "goal_1", "title": "G", "detail": "", "status": "active", "steps": [{"n": 1, "text": "write the report", "done": true, "evidence": "never-made.md"}, {"n": 2, "text": "verify it", "done": false}], "steps_done": 1, "steps_total": 2, "notes": []}}"#;

#[test]
fn goal_evidence_tracker_units() {
    let write_call = ToolCall {
        id: "w1".into(),
        name: "file_write".into(),
        arguments: json!({"path": "report.md", "content": "body"}),
        thought_signature: None,
    };
    // No goal claim at all: silent.
    let mut t = GoalEvidenceTracker::default();
    t.record(&write_call, "ok", false);
    assert!(t.violation().is_none());

    // Claim without evidence → missing.
    let claim = ToolCall {
        id: "g1".into(),
        name: "goal_progress".into(),
        arguments: json!({"done_steps": [1]}),
        thought_signature: None,
    };
    let mut t = GoalEvidenceTracker::default();
    t.record(&write_call, "ok", false);
    t.record(&claim, GOAL_STEP1_DONE_NO_EVIDENCE, false);
    let v = t.violation().expect("an unbacked claim must violate");
    assert_eq!(v.missing, vec![1]);
    assert!(v.unproduced.is_empty());

    // Claim backed by a pointer this turn produced → passes.
    let backed = ToolCall {
        id: "g2".into(),
        name: "goal_progress".into(),
        arguments: json!({"done_steps": [1], "evidence": [{"step": 1, "pointer": "report.md"}]}),
        thought_signature: None,
    };
    let mut t = GoalEvidenceTracker::default();
    t.record(&write_call, "ok", false);
    t.record(&backed, GOAL_STEP1_DONE_WITH_EVIDENCE, false);
    assert!(t.violation().is_none());

    // A pointer only ever named by the goal call itself is NOT
    // production — the claim cannot be its own evidence.
    let mut t = GoalEvidenceTracker::default();
    t.record(&backed, GOAL_STEP1_DONE_WITH_EVIDENCE, false);
    let v = t.violation().expect("self-named evidence must violate");
    assert_eq!(v.unproduced, vec![(1, "report.md".to_string())]);

    // A step completed in an earlier turn (present in the
    // snapshot, never claimed now) is not judged...
    let note_only = ToolCall {
        id: "g3".into(),
        name: "goal_progress".into(),
        arguments: json!({"note": "checking in"}),
        thought_signature: None,
    };
    let mut t = GoalEvidenceTracker::default();
    t.record(&note_only, GOAL_STEP1_DONE_NO_EVIDENCE, false);
    assert!(t.violation().is_none());
    // ...unless this turn closes the whole goal: then every done
    // step needs its pointer.
    let close = ToolCall {
        id: "g4".into(),
        name: "goal_progress".into(),
        arguments: json!({"status": "done"}),
        thought_signature: None,
    };
    let mut t = GoalEvidenceTracker::default();
    t.record(&close, GOAL_STEP1_DONE_NO_EVIDENCE, false);
    let v = t.violation().expect("closing with unbacked steps must violate");
    assert_eq!(v.missing, vec![1]);

    // A failed goal_progress call records no claim.
    let mut t = GoalEvidenceTracker::default();
    t.record(&claim, "Error: no active goal", true);
    assert!(t.violation().is_none());
}

#[tokio::test]
async fn goal_evidence_gate_bounces_once_then_fix_stands() {
    // The P4 shape: the model does the work, claims the step done
    // with no evidence, and tries to finish. The gate bounces
    // once; the model attaches the pointer its own file_write
    // produced; the revised answer stands.
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("w1", "file_write", json!({"path": "report.md", "content": "the report"}))]),
        resp("", vec![tc("g1", "goal_progress", json!({"done_steps": [1]}))]),
        resp("Step 1 is done — I wrote the report.", vec![]),
        resp("", vec![tc("g2", "goal_progress", json!({"evidence": [{"step": 1, "pointer": "report.md"}]}))]),
        resp("Step 1 done, backed by report.md.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[
            ("file_write", "ok"),
            ("goal_progress", GOAL_STEP1_DONE_NO_EVIDENCE),
        ]),
        vec![schema("file_write"), schema("goal_progress")],
    );
    let r = h.run_turn("Continue working on your goal").await.unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    let seen = llm.all_text_seen();
    assert!(
        seen.contains("Goal-evidence check"),
        "the evidence nudge must reach the model: {seen}"
    );
    assert_eq!(
        h.messages()
            .iter()
            .filter(|m| m.content.contains("Goal-evidence check"))
            .count(),
        1,
        "the gate bounces exactly once"
    );
    assert!(
        r.final_answer.contains("backed by report.md"),
        "the fixed answer must stand: {}",
        r.final_answer
    );
}

#[tokio::test]
async fn goal_evidence_gate_passes_backed_claim_untouched() {
    // The good path: claim carries a pointer the same turn
    // produced — no bounce, the first answer stands verbatim.
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("w1", "file_write", json!({"path": "report.md", "content": "the report"}))]),
        resp("", vec![tc("g1", "goal_progress", json!({"done_steps": [1], "evidence": [{"step": 1, "pointer": "report.md"}]}))]),
        resp("Done — report.md is written.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[
            ("file_write", "ok"),
            ("goal_progress", GOAL_STEP1_DONE_WITH_EVIDENCE),
        ]),
        vec![schema("file_write"), schema("goal_progress")],
    );
    let r = h.run_turn("Continue working on your goal").await.unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert!(
        !llm.all_text_seen().contains("Goal-evidence check"),
        "a backed claim must never be bounced"
    );
    assert!(r.final_answer.contains("report.md is written"));
}

#[tokio::test]
async fn goal_evidence_gate_rejects_pointer_this_turn_never_produced() {
    // The pointer names a file no tool touched this turn: bounce
    // once; the model's second answer stands whatever it says.
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("g1", "goal_progress", json!({"done_steps": [1], "evidence": [{"step": 1, "pointer": "never-made.md"}]}))]),
        resp("Step 1 done, see never-made.md.", vec![]),
        resp("Step 1 done, see never-made.md.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[("goal_progress", GOAL_STEP1_DONE_FOREIGN_EVIDENCE)]),
        vec![schema("goal_progress")],
    );
    let r = h.run_turn("Continue working on your goal").await.unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    let seen = llm.all_text_seen();
    assert!(
        seen.contains("matches nothing this turn produced"),
        "the nudge must name the unproduced pointer: {seen}"
    );
    assert_eq!(
        h.messages()
            .iter()
            .filter(|m| m.content.contains("Goal-evidence check"))
            .count(),
        1,
        "the gate bounces exactly once even when ignored"
    );
}

// -- plan-approval gate (P3) ----------------------------------------------

/// Stub bot-factory executor for scoping a BOT_FACTORY_CONTEXT in
/// plan-gate tests — the gate only reads the requester identity.
struct PlanGateStubExecutor;

#[async_trait::async_trait]
impl crate::groups::bot_factory::BotFactoryExecutor for PlanGateStubExecutor {
    async fn create_bot(
        &self,
        _ctx: &crate::groups::bot_factory::BotFactoryContext,
        _req: &crate::groups::bot_factory::CreateBotRequest,
    ) -> Result<crate::groups::bot_factory::CreatedBot, String> {
        Err("stub executor never creates bots".to_string())
    }
}

fn plan_gate_bot_context(bot_id: &str) -> crate::groups::bot_factory::BotFactoryContext {
    crate::groups::bot_factory::BotFactoryContext {
        executor: std::sync::Arc::new(PlanGateStubExecutor),
        group_id: None,
        requester_bot_id: bot_id.to_string(),
        requester_bot_name: "GateTester".to_string(),
    }
}

/// Poll until the session's plan pending appears (the turn is
/// parked) — up to ~5s.
async fn wait_for_plan_pending(session_id: &str) -> Option<String> {
    // 30s of patience: under a full parallel suite the spawned
    // turn shares two CPUs with every other scripted turn.
    for _ in 0..600 {
        if let Some(view) = crate::server::plan_gate::pending_views()
            .into_iter()
            .find(|v| v.session_id == session_id)
        {
            return Some(view.id);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    None
}

#[tokio::test]
async fn plan_gate_off_turns_never_wait() {
    // No bot context on the turn (the gate is per-bot) and the
    // toggle store untouched: a published multi-step plan runs
    // straight through, exactly like before P3 existed. The
    // temp-home guard (plan-completion gate pattern above) keeps
    // parallel DIAS_HOME tests from swapping the stores mid-turn.
    let _home = plan_gate_home().await;
    let session = format!("pg-off-{}", std::process::id());
    crate::tools::plan::save_plan(
        &session,
        vec![
            crate::tools::plan::PlanStep {
                text: "first".to_string(),
                status: "pending".to_string(),
                error: None,
                turn_id: None,
            },
            crate::tools::plan::PlanStep {
                text: "second".to_string(),
                status: "pending".to_string(),
                error: None,
                turn_id: None,
            },
        ],
    )
    .unwrap();
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("p1", "update_plan", json!({"steps": ["first", "second"]}))]),
        resp("Plan published and work started right away.", vec![]),
        // The plan-completion gate bounces once at finalize (the
        // canned plan never completes); the repeated answer stands.
        resp("Plan published and work started right away.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[("update_plan", "{\"saved\":true}")]),
        vec![schema("update_plan")],
    );
    let r = crate::tools::plan::PLAN_CONTEXT
        .scope(
            crate::tools::plan::PlanContext {
                session_id: session.clone(),
                progress: None,
            },
            async { h.run_turn("Do the two-step job").await },
        )
        .await
        .unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert!(r.final_answer.contains("work started right away"));
    assert!(
        crate::server::plan_gate::pending_views()
            .iter()
            .all(|v| v.session_id != session),
        "a gate-off turn must never create a plan pending"
    );
    assert!(!llm.all_text_seen().contains("owner approved your plan"));
}

#[tokio::test]
async fn plan_gate_on_decline_executes_nothing() {
    let _home = plan_gate_home().await;
    let bot_id = format!("pg-decline-bot-{}", std::process::id());
    let session = format!("pg-decline-{}", std::process::id());
    crate::server::plan_gate::set_enabled(&bot_id, true).unwrap();
    crate::tools::plan::save_plan(
        &session,
        vec![
            crate::tools::plan::PlanStep {
                text: "first".to_string(),
                status: "pending".to_string(),
                error: None,
                turn_id: None,
            },
            crate::tools::plan::PlanStep {
                text: "second".to_string(),
                status: "pending".to_string(),
                error: None,
                turn_id: None,
            },
        ],
    )
    .unwrap();
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("p1", "update_plan", json!({"steps": ["first", "second"]}))]),
        // Consumed by the TOOL-LESS confirmation call after the
        // decline (its tool call must be ignored — nothing runs).
        resp(
            "Understood — nothing was executed.",
            vec![tc("w1", "file_write", json!({"path": "should-not-exist.txt", "content": "x"}))],
        ),
        // Only consumed if the gate wrongly lets execution run.
        resp("EXECUTED-ANYWAY", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[
            ("update_plan", "{\"saved\":true}"),
            ("file_write", "ran file_write"),
        ]),
        vec![schema("update_plan"), schema("file_write")],
    );
    let bot_id_for_turn = bot_id.clone();
    let session_for_turn = session.clone();
    let turn = tokio::spawn(async move {
        crate::tools::plan::PLAN_CONTEXT
            .scope(
                crate::tools::plan::PlanContext {
                    session_id: session_for_turn,
                    progress: None,
                },
                crate::groups::bot_factory::BOT_FACTORY_CONTEXT.scope(
                    plan_gate_bot_context(&bot_id_for_turn),
                    async { h.run_turn("Do the two-step job").await },
                ),
            )
            .await
    });
    let pending_id = wait_for_plan_pending(&session)
        .await
        .expect("the gate-on turn must park on its published plan");
    assert!(crate::server::plan_gate::decide(
        &pending_id,
        crate::server::plan_gate::PlanDecision::Decline,
    ));
    let r = turn.await.unwrap().unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert!(
        llm.all_text_seen().contains("owner declined the plan"),
        "the decline note must reach the model"
    );
    assert_eq!(
        r.final_answer, "Understood — nothing was executed.",
        "the tool-less confirmation is the final answer; execution never ran"
    );
    crate::server::plan_gate::set_enabled(&bot_id, false).unwrap();
}

#[tokio::test]
async fn plan_gate_on_approve_executes_the_plan() {
    let _home = plan_gate_home().await;
    let bot_id = format!("pg-approve-bot-{}", std::process::id());
    let session = format!("pg-approve-{}", std::process::id());
    crate::server::plan_gate::set_enabled(&bot_id, true).unwrap();
    crate::tools::plan::save_plan(
        &session,
        vec![
            crate::tools::plan::PlanStep {
                text: "first".to_string(),
                status: "pending".to_string(),
                error: None,
                turn_id: None,
            },
            crate::tools::plan::PlanStep {
                text: "second".to_string(),
                status: "pending".to_string(),
                error: None,
                turn_id: None,
            },
        ],
    )
    .unwrap();
    let llm = RecordingLlm::new(vec![
        resp("", vec![tc("p1", "update_plan", json!({"steps": ["first", "second"]}))]),
        resp("", vec![tc("w1", "file_write", json!({"path": "out.txt", "content": "x"}))]),
        resp("Done — the approved plan was executed.", vec![]),
        // The finalize plan-completion gate bounces once (the
        // saved plan still shows open steps — the canned tool
        // results never rewrite it); the repeated answer stands.
        resp("Done — the approved plan was executed.", vec![]),
    ]);
    let mut h = harness_with_schemas(
        llm.clone(),
        tools_map(&[
            ("update_plan", "{\"saved\":true}"),
            ("file_write", "ran file_write"),
        ]),
        vec![schema("update_plan"), schema("file_write")],
    );
    let bot_id_for_turn = bot_id.clone();
    let session_for_turn = session.clone();
    let turn = tokio::spawn(async move {
        crate::tools::plan::PLAN_CONTEXT
            .scope(
                crate::tools::plan::PlanContext {
                    session_id: session_for_turn,
                    progress: None,
                },
                crate::groups::bot_factory::BOT_FACTORY_CONTEXT.scope(
                    plan_gate_bot_context(&bot_id_for_turn),
                    async { h.run_turn("Do the two-step job").await },
                ),
            )
            .await
    });
    let pending_id = wait_for_plan_pending(&session)
        .await
        .expect("the gate-on turn must park on its published plan");
    assert!(crate::server::plan_gate::decide(
        &pending_id,
        crate::server::plan_gate::PlanDecision::Approve,
    ));
    let r = turn.await.unwrap().unwrap();
    assert!(r.success, "turn failed: {:?}", r.error);
    assert!(
        llm.all_text_seen().contains("owner approved your plan"),
        "the approval note must reach the model"
    );
    assert!(
        llm.all_text_seen().contains("ran file_write"),
        "after approval the plan's work actually executes (its tool result reaches the model)"
    );
    assert!(r.final_answer.contains("approved plan was executed"));
    crate::server::plan_gate::set_enabled(&bot_id, false).unwrap();
}

// -- ToolDeck index seating (group-diet, 2026-11-15) ------------------

/// LLM that records the system message of every call it receives.
struct SystemCaptureLlm {
    systems: Mutex<Vec<String>>,
}

#[async_trait]
impl LlmClient for SystemCaptureLlm {
    async fn complete(&self, _messages: &[Message]) -> Result<String, AgentError> {
        Ok(String::new())
    }

    async fn complete_with_tools(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
    ) -> Result<LlmResponse, AgentError> {
        self.systems.lock().unwrap().push(
            messages
                .first()
                .map(|m| m.content.clone())
                .unwrap_or_default(),
        );
        Ok(resp("done", vec![]))
    }
}

fn seating_loop(tool_index_at: Option<usize>, system: String) -> (ReActLoop, Arc<SystemCaptureLlm>) {
    let llm = Arc::new(SystemCaptureLlm { systems: Mutex::new(vec![]) });
    let config = HarnessConfig {
        system_prompt: Some(system),
        tool_index_at,
        ..HarnessConfig::default()
    };
    let h = ReActLoop::new(
        llm.clone(),
        Arc::new(MapTools { outputs: tools_map(&[]), delay_ms: 0 }),
        config,
        deck_catalog(),
    );
    (h, llm)
}

#[tokio::test]
async fn tool_index_seats_at_the_stable_boundary_when_offset_given() {
    // A composed-style prompt: stable head, then a volatile tail.
    // With the composer's offset the ToolDeck index must land
    // BETWEEN them — inside the provider-cacheable prefix — not
    // appended after the volatile tail as before.
    let stable = "STABLE-HEAD-MARKER";
    let system = format!("{stable}\n\nVOLATILE-TAIL-MARKER");
    let (mut h, llm) = seating_loop(Some(stable.len()), system.clone());
    let r = h.run_turn("do the task").await.unwrap();
    assert!(r.success);
    let systems = llm.systems.lock().unwrap();
    let sent = &systems[0];
    assert_eq!(sent.matches("TOOL LOADING").count(), 1, "index exactly once: {sent}");
    let idx = sent.find("TOOL LOADING").unwrap();
    let tail = sent.find("VOLATILE-TAIL-MARKER").unwrap();
    assert!(idx < tail, "index must precede the volatile tail: {sent}");
    assert_eq!(&sent[..stable.len()], stable, "stable head verbatim: {sent}");
    assert_eq!(&sent[stable.len()..idx], "\n\n", "one separator before the index: {sent}");
    // Nothing was added or lost besides the index block itself:
    // stripping it (plus its joining separator) restores the input.
    let end = sent[idx..].find("\n\nVOLATILE-TAIL-MARKER").map(|e| idx + e).unwrap();
    let stripped = format!("{}{}", &sent[..idx - 2], &sent[end..]);
    assert_eq!(stripped, system);
}

#[tokio::test]
async fn tool_index_falls_back_to_append_without_a_valid_offset() {
    // No offset (direct turns, hand-built prompts): the index keeps
    // its historical seat at the very end of the system message.
    let (mut h, llm) = seating_loop(None, "PLAIN-SYSTEM".to_string());
    h.run_turn("hi").await.unwrap();
    let systems = llm.systems.lock().unwrap();
    let sent = &systems[0];
    assert!(sent.starts_with("PLAIN-SYSTEM"), "{sent}");
    assert!(sent.find("TOOL LOADING").unwrap() > 0, "{sent}");

    // An out-of-range offset must never lose the index or panic:
    // it falls back to the same append.
    let (mut h2, llm2) = seating_loop(Some(usize::MAX), "PLAIN-SYSTEM".to_string());
    h2.run_turn("hi").await.unwrap();
    let systems2 = llm2.systems.lock().unwrap();
    let sent2 = &systems2[0];
    assert!(sent2.contains("TOOL LOADING"), "{sent2}");
    assert!(sent2.find("TOOL LOADING").unwrap() > "PLAIN-SYSTEM".len(), "{sent2}");
}

/// Regression (work contracts, 2026-11-18): parallel tool execution
/// crosses a `tokio::spawn` boundary, and task-locals do not
/// propagate into spawned tasks. A contracted DM recipient whose
/// `work_submit` call ran in a spawned task saw NO active contract
/// and was refused — the recipient could never submit, however
/// well it followed the procedure (caught by the live two-model
/// drill: both models did the file work, neither submission ever
/// landed). The active work context must ride `CapturedContexts`
/// like every other identity-sensitive context.
#[tokio::test]
async fn captured_contexts_ferry_the_active_work_contract() {
    use crate::server::work_contract::{ActiveWork, ACTIVE_WORK};
    use crate::tools::Tool as _;

    let slot = Arc::new(std::sync::Mutex::new(None));
    let active = ActiveWork {
        contract_id: "wc_ferry".to_string(),
        slot: slot.clone(),
    };
    // Snapshot inside the scope, as a contracted recipient turn
    // would at tool-dispatch time.
    let caps = ACTIVE_WORK
        .scope(active, async { CapturedContexts::capture() })
        .await;
    assert!(caps.work.is_some(), "the work context must be captured");
    // Cross the spawn boundary, as parallel tool execution does,
    // and submit from inside the spawned task.
    let out = tokio::spawn(async move {
        caps.scope_around(async {
            crate::tools::work_submit::WorkSubmit
                .execute(json!({"status": "done", "result": {"summary": "ferried"}}))
                .await
        })
        .await
    })
    .await
    .unwrap();
    assert!(
        out.is_ok(),
        "work_submit must accept inside the ferried scope: {out:?}"
    );
    let stored = slot.lock().unwrap().clone().expect("submission recorded");
    assert_eq!(stored.result["summary"], json!("ferried"));
}
