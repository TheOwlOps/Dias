use super::*;
use crate::harness::types::LlmClient as _;
use crate::harness::types::ToolExecutor as _;
use crate::server::state::Harness as _;
use crate::server::state::ToolRegistry as _;
use futures_util::stream;
use super::provider::{parse_stream_event, to_provider_message, ParsedStreamEvent};
use super::registry::is_valid_tool_schema;

mod routing;
mod streaming;
mod turns;

fn wrapped(text: &str) -> String {
    format!("user says:\n\n{text}\n\nReply as yourself, naturally and in character.")
}

#[test]
fn invalid_tool_schemas_are_rejected() {
    // Valid schema passes.
    assert!(is_valid_tool_schema(&serde_json::json!({
        "type": "object",
        "properties": {
            "q": {"type": "string", "description": "query"},
            "n": {"type": "integer", "description": "count"},
        },
        "required": ["q"],
        "additionalProperties": false,
    })));
    // Rust-flavored types like "u64" are NOT valid JSON Schema.
    assert!(!is_valid_tool_schema(&serde_json::json!({
        "type": "object",
        "properties": {
            "limit": {"type": "u64", "description": "max"},
        },
        "required": [],
    })));
    // Missing type.
    assert!(!is_valid_tool_schema(&serde_json::json!({
        "properties": {"a": {"type": "string"}},
    })));
    // Properties not an object.
    assert!(!is_valid_tool_schema(&serde_json::json!({
        "type": "object",
        "properties": [],
    })));
    // Not an object at all.
    assert!(!is_valid_tool_schema(&serde_json::json!([])));
}

#[test]
fn all_registered_tool_schemas_are_valid() {
    // Regression test: every tool in the real registry (builtins +
    // connectors) must produce a schema that LLM providers accept.
    // Previously `shared_read` used `"type": "u64"` which caused
    // HTTP 400 "Invalid value at 'request.tools[66].parameters'".
    let mut reg = tools::ToolRegistry::with_builtins();
    crate::connectors::ConnectorRegistry::new().register_all_tools(&mut reg);
    let mut bad = Vec::new();
    for name in reg.tool_names() {
        let schema = reg.get(&name).unwrap().schema();
        if !is_valid_tool_schema(&schema) {
            bad.push(name);
        }
    }
    assert!(
        bad.is_empty(),
        "tools with invalid schemas: {bad:?}"
    );
}

// -- Fake provider client (providers::LlmClient) -----------------------

struct ScriptProvider {
    content: String,
    tool_calls: Vec<providers::ToolCall>,
    fail: Option<String>,
}

#[async_trait]
impl providers::LlmClient for ScriptProvider {
    async fn complete(
        &self,
        _req: &providers::ChatRequest,
    ) -> Result<providers::ChatResponse, providers::ProviderError> {
        if let Some(msg) = &self.fail {
            return Err(providers::ProviderError::Api {
                retry_after: None,
                status: 500,
                message: msg.clone(),
            });
        }
        Ok(providers::ChatResponse {
            content: self.content.clone(),
            thought: None,
            tool_calls: self.tool_calls.clone(),
            usage: Some(providers::Usage {
                input_tokens: 3,
                output_tokens: 7,
                ..providers::Usage::default()
            }),
            finish_reason: None,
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

fn harness_messages() -> Vec<htypes::Message> {
    vec![
        htypes::Message::system("be helpful"),
        htypes::Message::user("hi"),
        htypes::Message::tool("call_1", "{\"ok\":true}"),
    ]
}

// -- 1. ProviderLlmAdapter --------------------------------------------

#[tokio::test]
async fn adapter_complete_returns_text() {
    let adapter = ProviderLlmAdapter::new(
        Box::new(ScriptProvider {
            content: "hello there".into(),
            tool_calls: vec![],
            fail: None,
        }),
        "test-model",
    );
    let out = adapter.complete(&harness_messages()).await.unwrap();
    assert_eq!(out, "hello there");
}

#[tokio::test]
async fn adapter_complete_with_tools_uses_native_calls() {
    let adapter = ProviderLlmAdapter::new(
        Box::new(ScriptProvider {
            content: "running tool".into(),
            tool_calls: vec![providers::ToolCall {
                id: "call_9".into(),
                name: "date_now".into(),
                arguments: serde_json::json!({}),
                args_error: None,
                thought_signature: None,
            }],
            fail: None,
        }),
        "test-model",
    );
    let schemas = vec![htypes::ToolSchema {
        name: "date_now".into(),
        description: "current time".into(),
        parameters: serde_json::json!({"type": "object"}),
    }];
    let resp = adapter
        .complete_with_tools(&harness_messages(), &schemas)
        .await
        .unwrap();
    assert_eq!(resp.content, "running tool");
    assert_eq!(resp.finish_reason, "tool_calls");
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(resp.tool_calls[0].id, "call_9");
    assert_eq!(resp.tool_calls[0].name, "date_now");
    assert!(resp.tool_calls[0].args_error.is_none());
    let usage = resp.usage.unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens), (3, 7));
}

#[tokio::test]
async fn adapter_maps_provider_errors_to_agent_error() {
    let adapter = ProviderLlmAdapter::new(
        Box::new(ScriptProvider {
            content: String::new(),
            tool_calls: vec![],
            fail: Some("dias".into()),
        }),
        "test-model",
    );
    let err = adapter.complete(&harness_messages()).await.unwrap_err();
    assert!(matches!(err, htypes::AgentError::Llm(_)));
    assert!(err.to_string().contains("dias"));
}

#[test]
fn role_mapping_covers_all_harness_roles() {
    let cases = [
        ("system", providers::Role::System),
        ("user", providers::Role::User),
        ("assistant", providers::Role::Assistant),
        ("tool", providers::Role::Tool),
        ("weird", providers::Role::User), // unknown degrades, keeps content
    ];
    for (role, expect) in cases {
        let m = htypes::Message {
            role: role.into(),
            content: "c".into(),
            tool_calls: None,
            tool_call_id: None,
            cache_boundary: None,
            images: Vec::new(),
        };
        let pm = to_provider_message(&m);
        assert_eq!(pm.role, expect, "role {role}");
        assert_eq!(pm.content, "c");
    }
}

// -- 2. RegistryToolExecutor ------------------------------------------

#[tokio::test]
async fn executor_runs_real_tool() {
    let reg = Arc::new(tools::ToolRegistry::with_builtins());
    let exec = RegistryToolExecutor::new(reg);
    let call = htypes::ToolCall {
        id: "c1".into(),
        name: "uuid_new".into(),
        arguments: serde_json::json!({}),
        thought_signature: None,
    };
    let result = exec.execute(&call).await.unwrap();
    assert_eq!(result.tool_call_id, "c1");
    assert_eq!(result.name, "uuid_new");
    assert!(!result.is_error);
    // uuid_new returns {"uuid": "<36-char v4>"} as compact JSON.
    let parsed: Value = serde_json::from_str(&result.output).unwrap();
    assert_eq!(
        parsed["uuid"].as_str().map(str::len),
        Some(36),
        "output: {}",
        result.output
    );
}

#[tokio::test]
async fn executor_unknown_tool_is_error_observation() {
    let reg = Arc::new(tools::ToolRegistry::with_builtins());
    let exec = RegistryToolExecutor::new(reg);
    let call = htypes::ToolCall {
        id: "c2".into(),
        name: "nope".into(),
        arguments: serde_json::json!({}),
        thought_signature: None,
    };
    let result = exec.execute(&call).await.unwrap();
    assert!(result.is_error);
    assert!(result.output.contains("not found"));
}

#[tokio::test]
async fn executor_tool_failure_is_error_observation() {
    let reg = Arc::new(tools::ToolRegistry::with_builtins());
    let exec = RegistryToolExecutor::new(reg);
    // file_read on a missing path -> ToolError -> error envelope.
    let call = htypes::ToolCall {
        id: "c3".into(),
        name: "file_read".into(),
        arguments: serde_json::json!({"path": "/definitely/not/here/xyz.txt"}),
        thought_signature: None,
    };
    let result = exec.execute(&call).await.unwrap();
    assert!(result.is_error);
}

// -- 3. ServerToolRegistry --------------------------------------------

#[test]
fn server_registry_lists_real_tools_with_groups() {
    let reg = Arc::new(tools::ToolRegistry::with_builtins());
    let srv = ServerToolRegistry::new(reg);
    let infos = srv.list_tools();
    assert_eq!(infos.len(), 180); // includes desktop_click_element
    let by_name: std::collections::HashMap<_, _> =
        infos.iter().map(|i| (i.name.as_str(), i)).collect();
    // Every tool registered via with_builtins() must resolve to its
    // toolset group; spot-check the known mappings.
    for i in &infos {
        assert!(!i.name.is_empty());
        assert!(!i.description.is_empty(), "description empty for {}", i.name);
        assert!(!i.group.is_empty(), "group unresolved for {}", i.name);
    }
    assert_eq!(by_name["file_read"].group, "file");
    assert_eq!(by_name["shell_run"].group, "terminal");
    assert_eq!(by_name["http_get"].group, "web");
    assert_eq!(by_name["web_search"].group, "web");
    assert_eq!(by_name["json_parse"].group, "data");
    assert_eq!(by_name["date_now"].group, "system");
    assert_eq!(by_name["search_tools"].group, "discovery");
}

#[tokio::test]
async fn server_registry_run_tool_roundtrip() {
    let reg = Arc::new(tools::ToolRegistry::with_builtins());
    let srv = ServerToolRegistry::new(reg);
    let ok = srv.run_tool("uuid_new", &Map::new()).await.unwrap();
    let parsed: Value = serde_json::from_str(&ok).unwrap();
    assert_eq!(parsed["uuid"].as_str().map(str::len), Some(36));
    let err = srv.run_tool("nope", &Map::new()).await.unwrap_err();
    assert!(err.contains("not found"));
}

// -- 4. WiredHarness ---------------------------------------------------

fn script_factory(
    content: &str,
) -> Arc<
    dyn Fn() -> Result<ActiveClient, providers::ProviderError> + Send + Sync,
> {
    let content = content.to_string();
    Arc::new(move || {
        Ok(ActiveClient {
            client: Box::new(ScriptProvider {
                content: content.clone(),
                tool_calls: vec![],
                fail: None,
            }) as Box<dyn providers::LlmClient>,
            provider_id: "test".to_string(),
            model: String::new(),
            effort: None,
        })
    })
}

fn turn_request() -> sstate::TurnRequest {
    sstate::TurnRequest {
        // A task prompt (not chitchat) so the ReAct path is exercised.
        prompt: "run the test suite and fix any failures".into(),
        strategy: "auto".into(),
        session_id: "s1".into(),
        system_prompt: None,
        tool_index_at: None,
        tools: sstate::BotTools::All,
        progress: None,
        provider_override: None,
        mode: None,
        bot_id: None,
        force_agent: false,
        images: Vec::new(),
    }
}

#[tokio::test]
async fn wired_harness_runs_react_turn() {
    let harness = WiredHarness::new(
        script_factory("final answer here"),
        "test-model",
        Arc::new(tools::ToolRegistry::with_builtins()),
    );
    assert!(harness.is_configured());
    assert_eq!(harness.model_name().as_deref(), Some("test-model"));
    let result = harness.run_turn(turn_request()).await.unwrap();
    assert_eq!(result.reply, "final answer here");
    assert_eq!(result.strategy, "react");
}

#[tokio::test]
async fn wired_harness_force_agent_skips_the_chitchat_fast_path() {
    // S4 (Primary Bot design §10.2): a greeting-shaped prompt
    // normally takes the tool-less chitchat fast path; a caller that
    // pins `force_agent` (the primary's 1:1 routes) must get the
    // full agent loop instead, so `dm_bot` stays callable.
    let harness = WiredHarness::new(
        script_factory("agent answer"),
        "test-model",
        Arc::new(tools::ToolRegistry::with_builtins()),
    );
    let mut req = turn_request();
    req.prompt = wrapped("hello");
    let fast = harness.run_turn(req.clone()).await.unwrap();
    assert_eq!(fast.strategy, "chitchat", "baseline: greeting takes the fast path");
    req.force_agent = true;
    let agent = harness.run_turn(req).await.unwrap();
    assert_eq!(agent.strategy, "react", "force_agent pins the agent loop");
    assert_eq!(agent.reply, "agent answer");
}

#[tokio::test]
async fn wired_harness_honors_bot_tool_filter() {
    // The model asks for a tool that is denied: the loop must not offer
    // it, so the turn ends without the tool ever running.
    let harness = WiredHarness::new(
        script_factory("no tools for you"),
        "test-model",
        Arc::new(tools::ToolRegistry::with_builtins()),
    )
    .with_max_turns(2);
    let mut req = turn_request();
    req.tools = sstate::BotTools::Allow(vec!["date_now".into()]);
    let schemas = schemas_for_registry(
        &tools::ToolRegistry::with_builtins(),
        &req.tools,
    );
    assert_eq!(schemas.len(), 1);
    assert_eq!(schemas[0].name, "date_now");
    let result = harness.run_turn(req).await.unwrap();
    assert_eq!(result.reply, "no tools for you");

    let mut req = turn_request();
    req.tools = sstate::BotTools::DenyOnly(vec!["date_now".into()]);
    let schemas = schemas_for_registry(
        &tools::ToolRegistry::with_builtins(),
        &req.tools,
    );
    assert_eq!(schemas.len(), 179); // 180 builtins - date_now
    assert!(!schemas.iter().any(|s| s.name == "date_now"));
}

#[tokio::test]
async fn wired_harness_factory_failure_is_turn_failed() {
    let factory: Arc<
        dyn Fn() -> Result<ActiveClient, providers::ProviderError> + Send + Sync,
    > = Arc::new(|| {
        Err(providers::ProviderError::MissingKey(
            "no key configured".into(),
        ))
    });
    let harness = WiredHarness::new(
        factory,
        "test-model",
        Arc::new(tools::ToolRegistry::with_builtins()),
    );
    let err = harness.run_turn(turn_request()).await.unwrap_err();
    assert!(matches!(err, sstate::TurnError::Failed(_)));
}

#[tokio::test]
async fn wired_harness_end_to_end_tool_loop() {
    // The fake model emits ONE tool call on the first pass and a final
    // answer on the second, driving the real tool through the loop.
    struct TwoStep {
        step: std::sync::Mutex<u32>,
    }
    #[async_trait]
    impl providers::LlmClient for TwoStep {
        async fn complete(
            &self,
            _req: &providers::ChatRequest,
        ) -> Result<providers::ChatResponse, providers::ProviderError> {
            let mut step = self.step.lock().unwrap();
            *step += 1;
            if *step == 1 {
                Ok(providers::ChatResponse {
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
                })
            } else {
                Ok(providers::ChatResponse {
                    content: "the date tool ran".into(),
                    thought: None,
                    tool_calls: vec![],
                    usage: None,
                    finish_reason: Some("stop".into()),
                })
            }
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
    let factory: Arc<
        dyn Fn() -> Result<ActiveClient, providers::ProviderError> + Send + Sync,
    > = Arc::new(|| {
        Ok(ActiveClient {
            client: Box::new(TwoStep {
                step: std::sync::Mutex::new(0),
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
    let result = harness.run_turn(turn_request()).await.unwrap();
    assert_eq!(result.reply, "the date tool ran");
}

#[test]
fn resolve_turn_model_prefers_fresh_saved_model_over_startup_snapshot() {
    // Regression (live, 2026-10-20): switching provider/model in
    // Settings had no effect until restart — turns kept sending the
    // startup model (gpt-5.5) to the new provider (Antigravity → 404).
    assert_eq!(
        resolve_turn_model(false, "gemini-3-flash", "gpt-5.5", "gemini-default"),
        "gemini-3-flash"
    );
    // No saved model: startup snapshot next, then the client default.
    assert_eq!(
        resolve_turn_model(false, "", "gpt-5.5", "gemini-default"),
        "gpt-5.5"
    );
    assert_eq!(
        resolve_turn_model(false, "", "", "gemini-default"),
        "gemini-default"
    );
    // Per-bot override: the bot provider's model, else its default.
    assert_eq!(
        resolve_turn_model(true, "bot-model", "gpt-5.5", "gemini-default"),
        "bot-model"
    );
    assert_eq!(
        resolve_turn_model(true, "  ", "gpt-5.5", "gemini-default"),
        "gemini-default"
    );
}

#[tokio::test]
async fn computer_enrichment_appends_off_addendum_for_bot_turns_only() {
    // A bot turn: the sidecar is not running in the test process
    // (and this bot has no live entry even if one were), so the
    // truthful addendum is the "off" one — appended after the base
    // prompt. The probe must not spawn anything. This bot has no
    // saved profile on disk, so the truthful off wording is the
    // first-use branch — it must NOT claim saved sign-ins / a page
    // will be restored (that is the with-profile branch,
    // COMPUTER_OFF_ADDENDUM).
    let mut req = turn_request();
    req.bot_id = Some("wiring-test-bot".into());
    req.system_prompt = Some("You are Alpha.".into());
    enrich_with_computer_state(&mut req).await;
    let out = req.system_prompt.expect("prompt");
    assert!(out.starts_with("You are Alpha.\n\n"), "got: {out}");
    assert!(
        out.contains(crate::tools::browser::COMPUTER_OFF_NO_PROFILE_ADDENDUM),
        "got: {out}"
    );
    assert!(
        !out.contains("will be restored"),
        "no-profile bot must not be promised a restore, got: {out}"
    );

    // No bot id (the user's main chat): prompt untouched.
    let mut req = turn_request();
    req.system_prompt = Some("You are Alpha.".into());
    enrich_with_computer_state(&mut req).await;
    assert_eq!(req.system_prompt.as_deref(), Some("You are Alpha."));

    // A bot denied every browser tool: prompt untouched (the gate
    // returns before any probe).
    let mut req = turn_request();
    req.bot_id = Some("wiring-test-bot".into());
    req.tools = sstate::BotTools::DenyOnly(
        crate::tools::browser::BROWSER_TOOL_NAMES
            .iter()
            .map(|s| s.to_string())
            .collect(),
    );
    req.system_prompt = Some("You are Alpha.".into());
    enrich_with_computer_state(&mut req).await;
    assert_eq!(req.system_prompt.as_deref(), Some("You are Alpha."));
}

#[tokio::test]
async fn computer_signal_follows_the_enrichment_gates() {
    // Bot turn with browser tools allowed → signal on.
    let mut req = turn_request();
    req.bot_id = Some("wiring-test-bot".into());
    assert!(enrich_with_computer_state(&mut req).await);

    // No bot id (the user's main chat) → signal off.
    let mut req = turn_request();
    assert!(!enrich_with_computer_state(&mut req).await);

    // Bot denied every browser tool → signal off.
    let mut req = turn_request();
    req.bot_id = Some("wiring-test-bot".into());
    req.tools = sstate::BotTools::DenyOnly(
        crate::tools::browser::BROWSER_TOOL_NAMES
            .iter()
            .map(|s| s.to_string())
            .collect(),
    );
    assert!(!enrich_with_computer_state(&mut req).await);
}

#[test]
fn skydive_schemas_keep_teach_prefix_and_respect_bot_scope() {
    use crate::harness::react::ToolSelector;
    use sstate::BotTools;
    let reg = tools::ToolRegistry::with_builtins();
    let panel = skydive_schemas(&reg, &BotTools::All, false);
    let teach = skydive_schemas(&reg, &BotTools::All, true);
    assert_eq!(panel.len(), 6);
    assert_eq!(teach.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
               ["desktop_ui_tree", "desktop_windows"]);
    assert_eq!(serde_json::to_vec(&panel[..2]).unwrap(), serde_json::to_vec(&teach).unwrap());
    let denied = BotTools::DenyOnly(vec!["desktop_type".into()]);
    assert!(!skydive_schemas(&reg, &denied, false).iter().any(|s| s.name == "desktop_type"));
    let restricted = BotTools::Allow(vec!["shell_run".into(), "desktop_type".into()]);
    assert!(skydive_schemas(&reg, &restricted, true).is_empty());
    eprintln!("Skydive schema estimates: panel={} teach={}",
        ToolSelector::estimate_tokens(&panel), ToolSelector::estimate_tokens(&teach));
}

#[test]
fn turn_seed_names_adds_browser_tools_only_on_signal() {
    let discovered = vec!["some_tool".to_string()];
    // No signal: the seed is exactly what the session discovered.
    assert_eq!(
        turn_seed_names(discovered.clone(), false),
        vec!["some_tool".to_string()]
    );
    // Signal: every browser tool joins the seed, discoveries kept,
    // no duplicates when a browser tool was already discovered.
    let mut discovered_with_browser = discovered.clone();
    discovered_with_browser.push("browser_open".to_string());
    let seeded = turn_seed_names(discovered_with_browser, true);
    for name in crate::tools::browser::BROWSER_TOOL_NAMES {
        assert_eq!(
            seeded.iter().filter(|n| n.as_str() == *name).count(),
            1,
            "browser tool {name} seeded exactly once"
        );
    }
    assert!(seeded.iter().any(|n| n == "some_tool"));
}

#[test]
fn effective_max_turns_scales_with_effort() {
    use super::effective_max_turns;
    use crate::providers::EffortLevel;

    // No effort configured: base cap is used unchanged.
    assert_eq!(effective_max_turns(6, None), 6);
    // Effort floors at the default base of 6.
    assert_eq!(effective_max_turns(6, Some(EffortLevel::Low)), 6);
    assert_eq!(effective_max_turns(6, Some(EffortLevel::Medium)), 10);
    assert_eq!(effective_max_turns(6, Some(EffortLevel::High)), 16);
    // An explicit builder override stays a floor, never lowered.
    assert_eq!(effective_max_turns(20, Some(EffortLevel::Medium)), 20);
    // A base below the effort floor is raised to the floor.
    assert_eq!(effective_max_turns(2, Some(EffortLevel::Low)), 6);
}

// -- ToolDeck session retention store --------------------------------

/// The per-session store behind deferred-tool retention: turns
/// seed from it and harvest back into it (see run_react_turn).
/// Rules pinned here: union merge in first-discovery order,
/// per-session isolation, empty harvests are a no-op, and the
/// per-session cap evicts the oldest discoveries first.
#[test]
fn discovered_tool_retention_merges_caps_and_isolates() {
    use super::{WiredHarness, MAX_RETAINED_TOOLS_PER_SESSION};
    use std::sync::Arc;

    let harness = WiredHarness::new(
        Arc::new(|| {
            Err(crate::providers::ProviderError::Api {
                retry_after: None,
                status: 500,
                message: "no client in this test".to_string(),
            })
        }),
        "test-model",
        Arc::new(crate::tools::ToolRegistry::with_builtins()),
    );

    // Fresh session: nothing retained.
    assert!(harness.discovered_for_session("sess_a").is_empty());

    // An empty harvest creates nothing.
    harness.record_discovered_tools("sess_a", &[]);
    assert!(harness.discovered_for_session("sess_a").is_empty());

    // Union merge, first-discovery order, no duplicates.
    harness.record_discovered_tools(
        "sess_a",
        &["gmail_send".to_string(), "stripe_charge".to_string()],
    );
    harness.record_discovered_tools(
        "sess_a",
        &["stripe_charge".to_string(), "drive_upload".to_string()],
    );
    assert_eq!(
        harness.discovered_for_session("sess_a"),
        vec![
            "gmail_send".to_string(),
            "stripe_charge".to_string(),
            "drive_upload".to_string()
        ]
    );

    // Sessions are isolated.
    assert!(harness.discovered_for_session("sess_b").is_empty());
    harness.record_discovered_tools("sess_b", &["only_b".to_string()]);
    assert_eq!(
        harness.discovered_for_session("sess_b"),
        vec!["only_b".to_string()]
    );
    assert_eq!(harness.discovered_for_session("sess_a").len(), 3);

    // The cap evicts the oldest discoveries first.
    let many: Vec<String> = (0..MAX_RETAINED_TOOLS_PER_SESSION + 5)
        .map(|i| format!("tool_{i}"))
        .collect();
    harness.record_discovered_tools("sess_c", &many);
    let kept = harness.discovered_for_session("sess_c");
    assert_eq!(kept.len(), MAX_RETAINED_TOOLS_PER_SESSION);
    assert_eq!(kept.first().map(String::as_str), Some("tool_5"));
    assert_eq!(
        kept.last().map(String::as_str),
        Some(format!("tool_{}", MAX_RETAINED_TOOLS_PER_SESSION + 4)).as_deref()
    );
}

#[test]
fn llm_error_classifier_maps_kinds() {
    use crate::harness::types::LlmErrorKind;
    use crate::providers::ProviderError;
    use crate::wiring::llm_error_from_provider;
    use std::time::Duration;

    let dead = llm_error_from_provider(
        &ProviderError::Api {
            status: 403,
            message: "This service has been disabled in this account for violation of Terms of Service".into(),
            retry_after: None,
        },
        "gemini-oauth",
    );
    assert_eq!(dead.kind, LlmErrorKind::AuthDead);
    assert_eq!(dead.status, Some(403));
    assert_eq!(dead.provider.as_deref(), Some("gemini-oauth"));

    let limited = llm_error_from_provider(
        &ProviderError::Api {
            status: 429,
            message: "rate limit exceeded".into(),
            retry_after: Some(Duration::from_secs(30)),
        },
        "openai",
    );
    assert_eq!(limited.kind, LlmErrorKind::RateLimited);
    assert_eq!(limited.retry_after, Some(Duration::from_secs(30)));

    let overflow = llm_error_from_provider(
        &ProviderError::Api {
            status: 400,
            message: "prompt is too long: exceeds maximum context length".into(),
            retry_after: None,
        },
        "openai",
    );
    assert_eq!(overflow.kind, LlmErrorKind::ContextOverflow);

    let missing = llm_error_from_provider(
        &ProviderError::Api {
            status: 404,
            message: "model does not exist".into(),
            retry_after: None,
        },
        "openai",
    );
    assert_eq!(missing.kind, LlmErrorKind::ModelNotFound);

    let timeout = llm_error_from_provider(&ProviderError::Timeout, "openai");
    assert_eq!(timeout.kind, LlmErrorKind::Timeout);

    // Display text is the raw provider message, unchanged.
    assert!(dead.raw.contains("LLM API error (HTTP 403)"));
    assert_eq!(format!("{dead}"), dead.raw);
}

// ---------------------------------------------------------------------------
// Scoped repeat guard — autonomous turns promote shadow → active
// ---------------------------------------------------------------------------

#[test]
fn scoped_loop_guard_mode_promotes_shadow_only_for_autonomous_turns() {
    use super::scoped_loop_guard_mode;
    use crate::harness::loop_guard::LoopGuardMode::{Active, Off, Shadow};
    // The promotion: unattended work enforces the ladder even
    // when the owner's setting only observes.
    assert_eq!(scoped_loop_guard_mode(Shadow, true), Active);
    // An ordinary turn keeps the resolved mode exactly.
    assert_eq!(scoped_loop_guard_mode(Shadow, false), Shadow);
    // The owner's explicit off wins over the promotion.
    assert_eq!(scoped_loop_guard_mode(Off, true), Off);
    assert_eq!(scoped_loop_guard_mode(Off, false), Off);
    // Already active stays active either way.
    assert_eq!(scoped_loop_guard_mode(Active, true), Active);
    assert_eq!(scoped_loop_guard_mode(Active, false), Active);
}

#[tokio::test]
async fn autonomous_turn_scope_is_visible_inside_and_absent_outside() {
    use super::{autonomous_turn_kind, with_autonomous_turn, AutonomousTurnKind};
    assert_eq!(autonomous_turn_kind(), None);
    let inside = with_autonomous_turn(AutonomousTurnKind::GoalRunner, async {
        autonomous_turn_kind()
    })
    .await;
    assert_eq!(inside, Some(AutonomousTurnKind::GoalRunner));
    let inside_long = with_autonomous_turn(AutonomousTurnKind::LongRun, async {
        autonomous_turn_kind()
    })
    .await;
    assert_eq!(inside_long, Some(AutonomousTurnKind::LongRun));
    assert_eq!(autonomous_turn_kind(), None);
}
