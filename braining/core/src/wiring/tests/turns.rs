use super::*;

// -- 4b. Clock-question probes (owner's defect, 2026-11-07) ---------
//
// The owner's bot answered "hôm nay là thứ mấy" by running a
// PowerShell Get-Date through shell_run, which the permission
// broker parked behind an approval card. The fix is context +
// steering (the turn context now states the local date/time, and
// SHARED_TURN_POLICY answers clock questions from it), so these
// probes script a steering-COMPLIANT model — one that reads the
// context line and answers — and assert the machinery around it:
// exactly one LLM call per question (a tool round-trip would add
// more; a broker park would never return), and a reply that is one
// short line carrying the correct weekday. They cannot prove a
// real model obeys the guidance — that is what the guidance text
// (pinned in routes::chat tests) is for.
//
// Routing shapes covered, both real: a bare clock question in a
// fresh session takes the chitchat fast path (no tools offered at
// all), while in a lived-in session the assembled prompt carries
// the history block, and `needs_live_data` (TIME ∧ SEEK markers
// over the whole prompt) escalates the same question into the
// ReAct loop — the shape the owner's turn took. The context line
// rides the system prompt on both paths.

/// One recorded LLM invocation from the clock probes.
#[derive(Debug)]
struct ProbeHit {
    tools_offered: Vec<String>,
}

/// (weekday, date) parsed out of the CURRENT LOCAL DATE AND TIME
/// line — the same facts a compliant model reads from its context.
fn clock_facts_from_context(sys: &str) -> Option<(String, String)> {
    let line = sys
        .lines()
        .find(|l| l.contains("CURRENT LOCAL DATE AND TIME"))?;
    let after = line.split("): ").nth(1)?;
    let mut parts = after.split(", ");
    let weekday = parts.next()?.trim().to_string();
    let date = parts.next()?.trim().to_string();
    Some((weekday, date))
}

/// A model that answers clock questions straight from its turn
/// context (the behaviour the steering prescribes), on both turn
/// paths: `complete` for the ReAct loop, `stream` for the chitchat
/// fast path.
struct ContextClockProvider {
    hits: Arc<std::sync::Mutex<Vec<ProbeHit>>>,
}

impl ContextClockProvider {
    fn answer_for(&self, req: &providers::ChatRequest, _streamed: bool) -> String {
        let sys = req
            .messages
            .iter()
            .find(|m| m.role == providers::Role::System)
            .map(|m| m.content.clone())
            .unwrap_or_default();
        let tools_offered = req
            .tools
            .as_ref()
            .map(|ts| ts.iter().map(|t| t.name.clone()).collect())
            .unwrap_or_default();
        self.hits.lock().unwrap().push(ProbeHit { tools_offered });
        match clock_facts_from_context(&sys) {
            Some((weekday, date)) => format!("Hôm nay là {weekday}, {date}."),
            None => "CONTEXT LINE MISSING".to_string(),
        }
    }
}

#[async_trait]
impl providers::LlmClient for ContextClockProvider {
    async fn complete(
        &self,
        req: &providers::ChatRequest,
    ) -> Result<providers::ChatResponse, providers::ProviderError> {
        Ok(providers::ChatResponse {
            content: self.answer_for(req, false),
            thought: None,
            tool_calls: vec![],
            usage: None,
            finish_reason: Some("stop".into()),
        })
    }

    async fn stream(
        &self,
        req: &providers::ChatRequest,
    ) -> Result<providers::EventStream, providers::ProviderError> {
        let text = self.answer_for(req, true);
        let events: Vec<Result<String, providers::ProviderError>> = vec![
            Ok(serde_json::json!({"type": "token", "text": text}).to_string()),
            Ok(r#"{"type":"done","thought":null}"#.to_string()),
        ];
        Ok(Box::pin(stream::iter(events)))
    }

    fn provider_id(&self) -> &'static str {
        "test"
    }

    fn default_model(&self) -> &str {
        "test-model"
    }
}

fn clock_probe_system_prompt() -> String {
    // The real building blocks, composed the way resolve_bot_context
    // composes them (context line immediately before the policy).
    format!(
        "{}\n\n{}",
        crate::server::routes::chat::now_context_line(),
        crate::server::routes::chat::SHARED_TURN_POLICY
    )
}

#[tokio::test]
async fn clock_questions_answer_from_context_with_zero_tool_calls() {
    let hits = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hits_factory = hits.clone();
    let factory: Arc<
        dyn Fn() -> Result<ActiveClient, providers::ProviderError> + Send + Sync,
    > = Arc::new(move || {
        Ok(ActiveClient {
            client: Box::new(ContextClockProvider {
                hits: hits_factory.clone(),
            }) as Box<dyn providers::LlmClient>,
            provider_id: "test".to_string(),
            model: String::new(),
            effort: None,
        })
    });
    let harness = WiredHarness::new(
        factory,
        "test-model",
        Arc::new(tools::ToolRegistry::with_builtins()),
    );
    // Bare questions, fresh-session shape: all four take the
    // chitchat fast path, which offers no tools at all — the
    // context line is the only clock they need.
    let questions = [
        "hôm nay là thứ mấy",
        "mấy giờ rồi",
        "ngày mai là ngày bao nhiêu",
        "hôm nay ngày mấy",
    ];
    for (i, q) in questions.iter().enumerate() {
        let before = chrono::Local::now();
        let mut req = turn_request();
        req.prompt = q.to_string();
        req.session_id = format!("clock-probe-{i}");
        req.system_prompt = Some(clock_probe_system_prompt());
        let result = harness.run_turn(req).await.unwrap();
        let after = chrono::Local::now();
        let weekday_ok = [before, after]
            .iter()
            .any(|dt| result.reply.contains(&dt.format("%A").to_string()));
        assert!(
            weekday_ok,
            "q={q}: reply must state the rig clock's weekday from context, got: {}",
            result.reply
        );
        assert!(
            result.reply.chars().count() <= 60,
            "q={q}: reply must stay one short line, got: {}",
            result.reply
        );
    }
    // The owner's shape: the same question inside a lived-in
    // session. The history block rides in the assembled prompt, its
    // SEEK marker ("tìm") meets the question's TIME marker
    // ("hôm nay") in needs_live_data, and the turn escalates to the
    // ReAct loop with the full tool catalog on offer — where the
    // compliant model still answers from context, untouched tools.
    let before = chrono::Local::now();
    let mut req = turn_request();
    req.prompt = "User: tìm giúp anh tài liệu về docker hôm trước\n\
                  Assistant: Đây là tài liệu anh cần.\n\n\
                  hôm nay là thứ mấy"
        .to_string();
    req.session_id = "clock-probe-history".to_string();
    req.system_prompt = Some(clock_probe_system_prompt());
    let result = harness.run_turn(req).await.unwrap();
    let after = chrono::Local::now();
    let weekday_ok = [before, after]
        .iter()
        .any(|dt| result.reply.contains(&dt.format("%A").to_string()));
    assert!(
        weekday_ok,
        "history-shaped probe: reply must state the weekday from context, got: {}",
        result.reply
    );
    assert!(
        result.reply.chars().count() <= 60,
        "history-shaped probe: reply must stay one short line, got: {}",
        result.reply
    );

    let hits = hits.lock().unwrap();
    assert_eq!(
        hits.len(),
        5,
        "exactly one LLM call per question — no tool round-trips, no parks: {hits:?}"
    );
    // Both paths reach the provider through its stream method (the
    // ReAct adapter collects the stream into a completion), so the
    // discriminator is the tool catalog: the fast path offers NO
    // tools, the agent loop offers the full catalog.
    let (fast, agent): (Vec<&ProbeHit>, Vec<&ProbeHit>) =
        hits.iter().partition(|h| h.tools_offered.is_empty());
    assert_eq!(fast.len(), 4, "bare questions take the fast path: {hits:?}");
    assert_eq!(agent.len(), 1, "the history-shaped probe takes the agent loop: {hits:?}");
    assert!(
        agent[0].tools_offered.iter().any(|t| t == "shell_run")
            && agent[0].tools_offered.iter().any(|t| t == "date_now"),
        "the agent-loop probe must have had shell_run and date_now on offer (and used neither): {hits:?}"
    );
}

#[tokio::test]
async fn clock_question_date_now_fallback_executes_ungated() {
    // The sanctioned fallback, end to end: a model that chooses to
    // verify calls date_now ONCE and answers from its observation.
    // This harness installs the REAL broker policy (global broker)
    // per turn, so the turn completing at all — with the weekday
    // from the tool's new named field — proves the call executed
    // without parking.
    struct VerifyClockProvider {
        step: Arc<std::sync::Mutex<u32>>,
    }
    #[async_trait]
    impl providers::LlmClient for VerifyClockProvider {
        async fn complete(
            &self,
            req: &providers::ChatRequest,
        ) -> Result<providers::ChatResponse, providers::ProviderError> {
            let mut step = self.step.lock().unwrap();
            *step += 1;
            if *step == 1 {
                return Ok(providers::ChatResponse {
                    content: String::new(),
                    thought: None,
                    tool_calls: vec![providers::ToolCall {
                        id: "call_1".into(),
                        name: "date_now".into(),
                        arguments: serde_json::json!({}),
                        args_error: None,
                        thought_signature: None,
                    }],
                    usage: None,
                    finish_reason: Some("tool_calls".into()),
                });
            }
            let observation = req
                .messages
                .iter()
                .rev()
                .find(|m| m.role == providers::Role::Tool)
                .map(|m| m.content.clone())
                .unwrap_or_default();
            let weekday = observation
                .split("\"weekday\"")
                .nth(1)
                .and_then(|rest| rest.split('"').nth(1))
                .unwrap_or("MISSING")
                .to_string();
            Ok(providers::ChatResponse {
                content: format!("Hôm nay là {weekday}."),
                thought: None,
                tool_calls: vec![],
                usage: None,
                finish_reason: Some("stop".into()),
            })
        }

        async fn stream(
            &self,
            _req: &providers::ChatRequest,
        ) -> Result<providers::EventStream, providers::ProviderError> {
            Ok(Box::pin(stream::empty()))
        }

        fn provider_id(&self) -> &'static str {
            "test"
        }

        fn default_model(&self) -> &str {
            "test-model"
        }
    }
    let step = Arc::new(std::sync::Mutex::new(0u32));
    let step_factory = step.clone();
    let factory: Arc<
        dyn Fn() -> Result<ActiveClient, providers::ProviderError> + Send + Sync,
    > = Arc::new(move || {
        Ok(ActiveClient {
            client: Box::new(VerifyClockProvider {
                step: step_factory.clone(),
            }) as Box<dyn providers::LlmClient>,
            provider_id: "test".to_string(),
            model: String::new(),
            effort: None,
        })
    });
    let harness = WiredHarness::new(
        factory,
        "test-model",
        Arc::new(tools::ToolRegistry::with_builtins()),
    );
    let mut req = turn_request();
    // History-shaped prompt (SEEK marker in the history block), so
    // the turn takes the ReAct loop — the shape where a tool call
    // can happen at all (see the probe above).
    req.prompt = "User: tìm giúp anh tài liệu về docker hôm trước\n\
                  Assistant: Đây là tài liệu anh cần.\n\n\
                  hôm nay là thứ mấy"
        .into();
    req.session_id = "clock-probe-fallback".into();
    req.system_prompt = Some(clock_probe_system_prompt());
    let before = chrono::Local::now();
    let result = harness.run_turn(req).await.unwrap();
    let after = chrono::Local::now();
    assert_eq!(
        *step.lock().unwrap(),
        2,
        "one date_now call, then the answer — no more, no less"
    );
    let weekday_ok = [before, after]
        .iter()
        .any(|dt| result.reply.contains(&dt.format("%A").to_string()));
    assert!(
        weekday_ok,
        "reply must carry the weekday date_now reported, got: {}",
        result.reply
    );
}
// -- 5. Chitchat fast path ------------------------------------------------

/// Provider whose stream emits `{"token": ...}` events, the dialect
/// `stream_complete` consumes (ScriptProvider's stream is empty, which
/// is why the chitchat deadlock below was never caught by a test).
struct TokenStreamProvider;

#[async_trait]
impl providers::LlmClient for TokenStreamProvider {
    async fn complete(
        &self,
        _req: &providers::ChatRequest,
    ) -> Result<providers::ChatResponse, providers::ProviderError> {
        Ok(providers::ChatResponse {
            content: "unused".into(),
            ..Default::default()
        })
    }

    async fn stream(
        &self,
        _req: &providers::ChatRequest,
    ) -> Result<providers::EventStream, providers::ProviderError> {
        let events: Vec<Result<String, providers::ProviderError>> = vec![
            Ok("{\"token\":\"Chào \"}".to_string()),
            Ok("{\"token\":\"anh!\"}".to_string()),
            Ok("{\"done\":true}".to_string()),
        ];
        Ok(Box::pin(stream::iter(events)))
    }

    fn provider_id(&self) -> &'static str {
        "test-stream"
    }

    fn default_model(&self) -> &str {
        "test-model"
    }
}

#[tokio::test]
async fn chitchat_turn_streams_and_completes() {
    // Regression: run_chitchat_turn awaited its token forwarder while
    // still holding the channel sender, deadlocking every streamed
    // chitchat turn forever. The timeout turns that hang into a failure.
    let factory: Arc<
        dyn Fn() -> Result<ActiveClient, providers::ProviderError> + Send + Sync,
    > = Arc::new(|| {
        Ok(ActiveClient {
            client: Box::new(TokenStreamProvider) as Box<dyn providers::LlmClient>,
            provider_id: "test".to_string(),
            model: String::new(),
            effort: None,
        })
    });
    let harness = WiredHarness::new(
        factory,
        "test-model",
        Arc::new(tools::ToolRegistry::with_builtins()),
    );
    let mut req = turn_request();
    req.prompt = "chào em nha".into();
    req.mode = Some("chat".into());
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        harness.run_turn(req),
    )
    .await
    .expect("chitchat turn must complete, not hang")
    .unwrap();
    assert_eq!(result.strategy, "chitchat");
    assert_eq!(result.reply, "Chào anh!");
}

// -- 6. Usage ledger parity: fast path records like the agent path -------

/// Points `DIAS_HOME` at a fresh temp dir for one test so usage-ledger
/// writes land in isolation; restores the old value on drop. Serialized
/// via the crate-wide env lock (env vars are process-global and tests
/// run in parallel). Mirrors the connectors' TestHome idiom.
struct UsageTestHome {
    _lock: tokio::sync::MutexGuard<'static, ()>,
    dir: tempfile::TempDir,
    old: Option<String>,
}

impl UsageTestHome {
    async fn new() -> Self {
        let lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let old = std::env::var("DIAS_HOME").ok();
        std::env::set_var("DIAS_HOME", dir.path());
        Self {
            _lock: lock,
            dir,
            old,
        }
    }

    /// Raw ledger lines (parsed JSON) attributed to `bot_id`. Other
    /// tests running in parallel may append records of their own to
    /// the same file while the env var points here, so assertions
    /// always filter by a unique bot id.
    fn usage_lines_for_bot(&self, bot_id: &str) -> Vec<serde_json::Value> {
        let Ok(content) = std::fs::read_to_string(self.dir.path().join("usage.jsonl")) else {
            return Vec::new();
        };
        content
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|v| v.get("bot_id").and_then(|b| b.as_str()) == Some(bot_id))
            .collect()
    }
}

impl Drop for UsageTestHome {
    fn drop(&mut self) {
        match self.old.take() {
            Some(v) => std::env::set_var("DIAS_HOME", v),
            None => std::env::remove_var("DIAS_HOME"),
        }
    }
}

/// Provider whose stream speaks the tagged dialect and reports usage
/// in its final `done` event — the shape a real provider's fast-path
/// stream takes (usage arrives only in the final event).
struct UsageStreamProvider;

#[async_trait]
impl providers::LlmClient for UsageStreamProvider {
    async fn complete(
        &self,
        _req: &providers::ChatRequest,
    ) -> Result<providers::ChatResponse, providers::ProviderError> {
        Ok(providers::ChatResponse {
            content: "unused".into(),
            ..Default::default()
        })
    }

    async fn stream(
        &self,
        _req: &providers::ChatRequest,
    ) -> Result<providers::EventStream, providers::ProviderError> {
        let events: Vec<Result<String, providers::ProviderError>> = vec![
            Ok(r#"{"type":"token","text":"Chào anh!"}"#.to_string()),
            Ok(r#"{"type":"done","usage":{"input_tokens":11,"output_tokens":6},"thought":null}"#
                .to_string()),
        ];
        Ok(Box::pin(stream::iter(events)))
    }

    fn provider_id(&self) -> &'static str {
        "test-stream"
    }

    fn default_model(&self) -> &str {
        "test-model"
    }
}

fn usage_stream_factory() -> Arc<
    dyn Fn() -> Result<ActiveClient, providers::ProviderError> + Send + Sync,
> {
    Arc::new(|| {
        Ok(ActiveClient {
            client: Box::new(UsageStreamProvider) as Box<dyn providers::LlmClient>,
            provider_id: "test".to_string(),
            model: String::new(),
            effort: None,
        })
    })
}

#[tokio::test]
async fn chitchat_turn_records_usage_with_agent_turn_shape() {
    let home = UsageTestHome::new().await;

    // Fast path: streamed chitchat; the provider's usage arrives only
    // in the stream's final `done` event.
    let harness = WiredHarness::new(
        usage_stream_factory(),
        "test-model",
        Arc::new(tools::ToolRegistry::with_builtins()),
    );
    let mut req = turn_request();
    req.prompt = "chào em nha".into();
    req.mode = Some("chat".into());
    req.bot_id = Some("bot_usage_parity".into());
    let result = harness.run_turn(req).await.unwrap();
    assert_eq!(result.strategy, "chitchat");
    assert_eq!(result.reply, "Chào anh!");

    // Agent path: a task prompt through the ReAct loop (ScriptProvider
    // reports usage 3/7 on its completion).
    let harness = WiredHarness::new(
        script_factory("agent answer"),
        "test-model",
        Arc::new(tools::ToolRegistry::with_builtins()),
    );
    let mut req = turn_request();
    req.bot_id = Some("bot_usage_parity".into());
    let result = harness.run_turn(req).await.unwrap();
    assert_eq!(result.strategy, "react");

    // Both turns land in the same ledger, indistinguishable in shape:
    // same JSON keys, same provider/model attribution, same bot_id.
    let lines = home.usage_lines_for_bot("bot_usage_parity");
    assert_eq!(lines.len(), 2, "ledger lines: {lines:?}");
    let key_set = |v: &serde_json::Value| -> std::collections::BTreeSet<String> {
        v.as_object().unwrap().keys().cloned().collect()
    };
    let expected_keys: std::collections::BTreeSet<String> = [
        "bot_id",
        "input_tokens",
        "model",
        "output_tokens",
        "provider",
        "session_id",
        "ts",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(key_set(&lines[0]), expected_keys);
    assert_eq!(key_set(&lines[1]), expected_keys);
    // Both paths record the turn's own session ("s1" in
    // turn_request) — the ledger's origin attribution.
    assert_eq!(lines[0]["session_id"], "s1");
    assert_eq!(lines[1]["session_id"], "s1");
    let by_tokens = |want: (u64, u64)| {
        lines.iter().find(|v| {
            v["input_tokens"].as_u64() == Some(want.0)
                && v["output_tokens"].as_u64() == Some(want.1)
        })
    };
    let fast = by_tokens((11, 6)).expect("fast-path record (11 in / 6 out) missing");
    assert_eq!(fast["provider"], "test");
    assert_eq!(fast["model"], "test-model");
    assert!(by_tokens((3, 7)).is_some(), "agent record (3 in / 7 out) missing");
}

#[tokio::test]
async fn chitchat_turn_without_reported_usage_records_nothing() {
    let home = UsageTestHome::new().await;
    // TokenStreamProvider ends its stream with the legacy
    // `{"done":true}` event, which carries no usage at all.
    let factory: Arc<
        dyn Fn() -> Result<ActiveClient, providers::ProviderError> + Send + Sync,
    > = Arc::new(|| {
        Ok(ActiveClient {
            client: Box::new(TokenStreamProvider) as Box<dyn providers::LlmClient>,
            provider_id: "test".to_string(),
            model: String::new(),
            effort: None,
        })
    });
    let harness = WiredHarness::new(
        factory,
        "test-model",
        Arc::new(tools::ToolRegistry::with_builtins()),
    );
    let mut req = turn_request();
    req.prompt = "chào em nha".into();
    req.mode = Some("chat".into());
    req.bot_id = Some("bot_usage_none".into());
    let result = harness.run_turn(req).await.unwrap();
    assert_eq!(result.strategy, "chitchat");
    assert_eq!(result.reply, "Chào anh!");
    // No record for this turn: missing usage is recorded as nothing,
    // never as a fabricated 0/0 line (record_usage guards 0/0 too, so
    // the whole ledger stays free of zero-token records).
    assert!(home.usage_lines_for_bot("bot_usage_none").is_empty());
    let all = crate::server::usage::read_records();
    assert!(
        all.iter()
            .all(|r| !(r.input_tokens == 0 && r.output_tokens == 0)),
        "usage ledger must never contain a fabricated 0/0 record: {all:?}"
    );
}
