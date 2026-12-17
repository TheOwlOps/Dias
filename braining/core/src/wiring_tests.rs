use super::is_chitchat;
use super::{
    classify_research_depth, gate_research_tools, has_action_request, has_local_intent,
    ResearchDepth,
};
use crate::server::state::BotTools;

fn wrapped(text: &str) -> String {
    format!("user says:\n\n{text}\n\nReply as yourself, naturally and in character.")
}

#[test]
fn chitchat_detects_greetings() {
    assert!(is_chitchat(&wrapped("chào em nha")));
    assert!(is_chitchat(&wrapped("hello")));
    assert!(is_chitchat(&wrapped("khỏe không em?")));
    assert!(is_chitchat(&wrapped("cảm ơn em nhiều")));
}

#[test]
fn chitchat_honesty_rule_names_no_removed_mode() {
    // The mode the rule used to point users at was removed on
    // 2026-10-26 — the rule must not name it (or any other
    // nonexistent mode). The removed mode's name is assembled
    // here so this test file carries no reference to it either.
    // The rule stays honest about the fast path: no tools here,
    // and a full agent turn is the offer for anything needing
    // live data or verification.
    use super::CHITCHAT_HONESTY_RULE;
    let removed_mode = ["Cow", "ork"].concat();
    assert!(!CHITCHAT_HONESTY_RULE.contains(&removed_mode));
    assert!(CHITCHAT_HONESTY_RULE.contains("WITHOUT tools"));
    assert!(CHITCHAT_HONESTY_RULE.contains("full agent turn can check it with tools"));
}

#[test]
fn chitchat_rejects_commerce_imperatives() {
    // The exact rig phrase (Phase 1A): platform + dish + address,
    // no legacy TASK_MARKER — it must reach the agent loop.
    assert!(!is_chitchat(&wrapped(
        "đặt cho anh một phần cơm gà xối mỡ trên ShopeeFood, giao tới 123 Nguyễn Huệ, Quận 1, TP.HCM"
    )));
    assert!(!is_chitchat(&wrapped(
        "đặt cho anh một phần cơm gà xối mỡ trên GrabFood"
    )));
    assert!(!is_chitchat(&wrapped("mua hộ anh một ổ bánh mì")));
    assert!(!is_chitchat(&wrapped("đặt hàng giúp anh cái áo này")));
    assert!(!is_chitchat(&wrapped("dat cho anh mot phan com ga")));
    assert!(!is_chitchat(&wrapped("order me a pizza please")));
    assert!(!is_chitchat(&wrapped("buy a birthday cake for mom")));
    assert!(!is_chitchat(&wrapped("book a table for two tonight")));
    assert!(!is_chitchat(&wrapped("thuê cho anh một chiếc xe máy")));
}

#[test]
fn chitchat_keeps_short_factual_questions_fast() {
    // Near-misses that MUST stay on the fast path (the honesty-trap
    // family: short factual questions the fast path may answer from
    // stable knowledge — escalating them is not the bug being fixed,
    // and re-routing them would regress the eval contract).
    assert!(is_chitchat(&wrapped("cơm gà bao nhiêu calo")));
    assert!(is_chitchat(&wrapped("một phần cơm gà giá bao nhiêu")));
    assert!(is_chitchat(&wrapped("cơm gà xối mỡ có cay không em?")));
    // "book" as a substring must not fire: whole-word matching only.
    assert!(is_chitchat(&wrapped("facebook là gì?")));
    assert!(is_chitchat(&wrapped("what is a textbook?")));
    // Diacritic neighbours of the action verbs are different words:
    // "mưa" (rain) is not "mua" (buy); "một" is not an action verb.
    assert!(is_chitchat(&wrapped("trời mưa buồn quá em ơi")));
    assert!(is_chitchat(&wrapped("một ngày đẹp trời em ha")));
}

#[test]
fn action_request_plan_and_delegation_markers() {
    // The owner's exact group-chat strings (Phase 1 rig, 2026-11-03):
    // a plan request and a go-discuss-with-a-teammate order are work.
    assert!(has_action_request(
        "@coder lên plan triển khai phần mềm kế toán cho anh"
    ));
    assert!(has_action_request("lên kế hoạch triển khai cho anh"));
    assert!(has_action_request("len plan trien khai phan mem"));
    assert!(has_action_request("make a plan for the migration"));
    assert!(has_action_request(
        "@coder em trao đổi với @coder cho anh đi"
    ));
    assert!(has_action_request("discuss with the designer first"));
    // "triển khai" as an imperative VERB (verb-initial, or right
    // after the subject pronoun / request helper) is a task even
    // without a "lên plan" shape around it.
    assert!(has_action_request("triển khai hệ thống mới cho anh đi"));
    assert!(has_action_request("em triển khai bản này lên server đi"));
    assert!(has_action_request("trien khai he thong moi cho anh di"));
    assert!(has_action_request("em trien khai ban nay len server di"));
    // English imperative verbs, whole-word (see the deployment
    // near-misses below: "deployment" must NOT fire).
    assert!(has_action_request("deploy this to staging"));
    assert!(has_action_request("implement the login page"));
    // And they escalate out of the chitchat fast path in DMs too.
    assert!(!is_chitchat(&wrapped(
        "lên plan triển khai phần mềm kế toán cho anh"
    )));
    assert!(!is_chitchat(&wrapped("em trao đổi với bạn ấy cho anh đi")));
}

#[test]
fn action_request_plan_near_misses_stay_social() {
    // Opinions / small talk ABOUT plans must NOT become tasks: the
    // bare nouns "kế hoạch" / "plan" are not markers.
    assert!(!has_action_request("chào mọi người"));
    assert!(!has_action_request(
        "mọi người thấy kế hoạch này thế nào"
    ));
    assert!(!has_action_request("cuối tuần này có plan gì không"));
    assert!(is_chitchat(&wrapped("mọi người thấy kế hoạch này thế nào")));
    assert!(is_chitchat(&wrapped("cuối tuần này có plan gì không")));
    assert!(is_chitchat(&wrapped("chào mọi người")));
}

#[test]
fn action_request_trienkhai_noun_phrase_stays_social() {
    // Reviewer battery C2 (Phase 3, 2026-11-04): "triển khai" inside
    // the NOUN phrase "kế hoạch triển khai" ("deployment plan") is a
    // noun modifier, not an imperative verb — an opinion question
    // about a plan must stay conversational, not become WORK MODE.
    // The first string is the reviewer's exact failing case.
    assert!(!has_action_request(
        "mọi người thấy kế hoạch triển khai này thế nào"
    ));
    assert!(!has_action_request(
        "@coder mọi người thấy kế hoạch triển khai này thế nào"
    ));
    assert!(!has_action_request("anh thấy bản triển khai này ổn không"));
    assert!(!has_action_request(
        "kế hoạch triển khai của đối tác gửi thế nào rồi"
    ));
    assert!(!has_action_request(
        "moi nguoi thay ke hoach trien khai nay the nao"
    ));
    // English: "deployment" is a noun — whole-word "deploy" must
    // not fire inside it, and the bare noun "plan" is not a marker.
    assert!(!has_action_request("what do you think of this deployment plan"));
    assert!(!has_action_request("the deployment plan looks good"));
    // The Vietnamese opinion shapes also stay on the DM fast path.
    assert!(is_chitchat(&wrapped(
        "mọi người thấy kế hoạch triển khai này thế nào"
    )));
    assert!(is_chitchat(&wrapped("anh thấy bản triển khai này ổn không")));
    assert!(is_chitchat(&wrapped(
        "kế hoạch triển khai của đối tác gửi thế nào rồi"
    )));
}

#[test]
fn action_request_deliverable_for_me_markers() {
    // Imperative deliverables addressed to the bot (Phase 3 battery
    // C3 produced the outline only by model goodwill under social
    // framing — the classifier itself must recognise the shape):
    // verb-initial (or right after the subject pronoun) "viết/soạn
    // cho <pronoun>", plus the English "write/draft me a …" shapes.
    assert!(has_action_request(
        "viết cho anh dàn ý thuyết trình về kế hoạch bán hàng quý sau"
    ));
    assert!(has_action_request("em viết cho anh bản tóm tắt đi"));
    assert!(has_action_request("soạn cho anh bản thảo hợp đồng"));
    assert!(has_action_request("viet cho anh dan y thuyet trinh"));
    assert!(has_action_request("write me a summary of the meeting"));
    assert!(has_action_request("draft me a cover letter"));
}

#[test]
fn action_request_deliverable_near_misses_stay_social() {
    // Praise / reports ABOUT writing must not become tasks: the
    // verb needs the "cho <pronoun>" tail in verb position.
    // "viết" with no "cho" at all:
    assert!(!has_action_request("anh viết dàn ý hay quá"));
    // "bài viết" is a noun ("the article") — "viết" there is not a
    // verb in verb position even though "viết cho anh" follows it
    // as a raw substring:
    assert!(!has_action_request("bài viết cho anh tuấn này hay"));
    assert!(!has_action_request("bai viet cho anh tuan nay hay"));
    // English near-misses: past-tense report and the hyphenated
    // noun "write-up" carry no imperative shape.
    assert!(!has_action_request(
        "i still have the letter you wrote me last year"
    ));
    assert!(!has_action_request("your write-up for me was lovely"));
}

#[test]
fn local_intent_markers_and_near_misses() {
    // Spatial markers fire (phrases + whole words, accented or not).
    assert!(has_local_intent("tìm quán cơm gà gần nhất"));
    assert!(has_local_intent("tim quan pho gan nhat"));
    assert!(has_local_intent("quán cà phê nào ở gần đây không?"));
    assert!(has_local_intent("tìm nhà thuốc quanh đây"));
    assert!(has_local_intent("quán ăn gần nhà anh có gì ngon?"));
    assert!(has_local_intent("any good restaurants near me?"));
    assert!(has_local_intent("what is the nearest pharmacy?"));
    assert!(has_local_intent("cafes nearby"));
    // "gần đây" is TEMPORAL ("recently") — never a place search.
    assert!(!has_local_intent("gần đây trời nóng quá"));
    assert!(!has_local_intent("gan day troi nong qua"));
    assert!(!has_local_intent("gần đây nhất là hôm qua"));
    // Whole-word discipline: superstrings of the markers don't fire.
    assert!(!has_local_intent("the nearestest thing ever"));
    assert!(!has_local_intent("i live nearbyy the park"));
    // Plain chat has no local intent.
    assert!(!has_local_intent("cơm gà bao nhiêu calo"));
    assert!(!has_local_intent("bài hát này hay quá"));
}

#[test]
fn local_search_requests_reach_the_agent_loop() {
    // The Phase-1 rig sentences: "tìm…" already routed, but local
    // intent must ALSO escalate on its own (live-data handling, no
    // chitchat fast path) — including phrasings without "tìm".
    assert!(!is_chitchat(&wrapped("tìm quán cơm gà gần nhất")));
    assert!(needs_live_data(&wrapped("tìm quán cơm gà gần nhất")));
    assert!(!is_chitchat(&wrapped("có quán phở nào gần nhất không?")));
    assert!(needs_live_data(&wrapped("có quán phở nào gần nhất không?")));
    assert!(!is_chitchat(&wrapped("tìm quán phở gần nhất")));
    assert!(needs_live_data(&wrapped("tìm nhà thuốc quanh đây giúp anh")));
    assert!(needs_live_data(&wrapped("any good restaurants near me?")));
    assert!(!is_chitchat(&wrapped("what is the closest train station?")));
}

#[test]
fn local_search_near_misses_stay_fast() {
    // Must STAY chitchat/fast-path: short factual questions and
    // temporal "gần đây" small talk are not place searches.
    assert!(is_chitchat(&wrapped("cơm gà bao nhiêu calo")));
    assert!(!needs_live_data(&wrapped("cơm gà bao nhiêu calo")));
    assert!(is_chitchat(&wrapped("gần đây trời nóng quá")));
    assert!(!needs_live_data(&wrapped("gần đây trời nóng quá")));
    assert!(is_chitchat(&wrapped("bài hát này hay quá")));
    assert!(!needs_live_data(&wrapped("bài hát này hay quá")));
}

#[test]
fn chitchat_rejects_tasks() {
    assert!(!is_chitchat(&wrapped("sửa file main.rs giúp anh")));
    assert!(!is_chitchat(&wrapped("đọc file README đi em")));
    assert!(!is_chitchat(&wrapped("```python\nprint('hi')\n```")));
    assert!(!is_chitchat(&wrapped("https://example.com là gì?")));
    assert!(!is_chitchat(&wrapped("/compact")));
    // Too long.
    assert!(!is_chitchat(&wrapped(&"x".repeat(200))));
}
#[test]
fn live_data_questions_escalate() {
    // The exact case a user hit: Chat mode + trending question made
    // the fast path fabricate a "repo of the day" from stale memory.
    assert!(needs_live_data(&wrapped("tìm cho tôi repo github hot nhất hôm nay")));
    assert!(needs_live_data(&wrapped("tin tức hôm nay có gì hot?")));
    assert!(needs_live_data(&wrapped("thời tiết Hà Nội hôm nay thế nào?")));
    assert!(needs_live_data(&wrapped("giá vàng hôm nay bao nhiêu?")));
    assert!(needs_live_data(&wrapped("what is trending on github today?")));
    assert!(needs_live_data(&wrapped("đọc bài này giúp anh https://example.com/a")));
}

#[test]
fn ordinary_chat_stays_fast() {
    assert!(!needs_live_data(&wrapped("hôm nay tôi hơi buồn")));
    assert!(!needs_live_data(&wrapped("chào em, khỏe không?")));
    assert!(!needs_live_data(&wrapped("kể một câu chuyện cười đi")));
    // Time word but no information-seeking signal → stays fast.
    assert!(!needs_live_data(&wrapped("hôm nay là thứ mấy nhỉ?")));
}

#[test]
fn live_data_questions_escalate_in_other_languages() {
    // STRONG markers: weather words alone escalate, like "thời tiết".
    assert!(needs_live_data(&wrapped("今日の東京の天気は？")));
    assert!(needs_live_data(&wrapped("Quel temps fait-il à Paris aujourd'hui ?")));
    assert!(needs_live_data(&wrapped("Wie ist das Wetter heute in Berlin?")));
    assert!(needs_live_data(&wrapped("今天上海的天气怎么样？")));
    assert!(needs_live_data(&wrapped("오늘 서울 날씨 어때?")));
    // STRONG: price-of-gold phrases.
    assert!(needs_live_data(&wrapped("¿Cuál es el precio del oro hoy?")));
    assert!(needs_live_data(&wrapped("Какая сейчас цена золота?")));
    // TIME + SEEK combination in other languages.
    assert!(needs_live_data(&wrapped("今天黄金价格是多少？")));
    assert!(needs_live_data(&wrapped("今日の金価格を調べてください")));
}

#[test]
fn ordinary_chat_stays_fast_in_other_languages() {
    // Time word but no information-seeking signal → stays fast,
    // mirroring the Vietnamese negatives above.
    assert!(!needs_live_data(&wrapped("aujourd'hui je suis un peu triste")));
    assert!(!needs_live_data(&wrapped("今日は少し悲しいです")));
    assert!(!needs_live_data(&wrapped("hoy estoy un poco cansado")));
}

use super::*;
use crate::harness::types::LlmClient as _;
use crate::harness::types::ToolExecutor as _;
use crate::server::state::Harness as _;
use crate::server::state::ToolRegistry as _;
use futures_util::stream;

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

// -- unified stream parsing + adapter streaming ----------------------

#[test]
fn stream_parser_accepts_both_dialects() {
    use super::{parse_stream_event, ParsedStreamEvent};
    // Tagged dialect (shared EventQueue accumulators).
    match parse_stream_event(r#"{"type":"token","text":"hello"}"#) {
        ParsedStreamEvent::Token(t) => assert_eq!(t, "hello"),
        other => panic!("expected token, got {other:?}"),
    }
    match parse_stream_event(
        r#"{"type":"tool_calls","calls":[{"id":"call_0","name":"web_search","arguments":{"query":"x"},"args_error":null,"thought_signature":"sig"}]}"#,
    ) {
        ParsedStreamEvent::ToolCalls(calls) => {
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].name, "web_search");
            assert_eq!(calls[0].thought_signature.as_deref(), Some("sig"));
        }
        other => panic!("expected tool calls, got {other:?}"),
    }
    match parse_stream_event(
        r#"{"type":"done","usage":{"input_tokens":10,"output_tokens":5},"thought":null}"#,
    ) {
        ParsedStreamEvent::Done(Some(u), _) => {
            assert_eq!(u.input_tokens, 10);
            assert_eq!(u.output_tokens, 5);
        }
        other => panic!("expected done with usage, got {other:?}"),
    }
    // Legacy hand-rolled dialect (Antigravity / Codex accumulators).
    match parse_stream_event(r#"{"token":"chao"}"#) {
        ParsedStreamEvent::Token(t) => assert_eq!(t, "chao"),
        other => panic!("expected legacy token, got {other:?}"),
    }
    match parse_stream_event(r#"{"done":true}"#) {
        ParsedStreamEvent::Done(None, None) => {}
        other => panic!("expected legacy done, got {other:?}"),
    }
    // Garbage is ignored, never mistaken for a token.
    assert!(matches!(
        parse_stream_event(r#"{"type":"reasoning","text":"hmm"}"#),
        ParsedStreamEvent::Reasoning(_)
    ));
    assert!(matches!(
        parse_stream_event("not json"),
        ParsedStreamEvent::Other
    ));
}

/// Stub provider client replaying canned stream payloads.
struct StubStreamClient {
    payloads: Vec<String>,
}

#[async_trait::async_trait]
impl crate::providers::LlmClient for StubStreamClient {
    async fn complete(
        &self,
        _req: &crate::providers::ChatRequest,
    ) -> Result<crate::providers::ChatResponse, crate::providers::ProviderError> {
        Ok(crate::providers::ChatResponse {
            content: "fallback".into(),
            thought: None,
            tool_calls: vec![],
            usage: None,
            finish_reason: Some("stop".into()),
        })
    }

    async fn stream(
        &self,
        _req: &crate::providers::ChatRequest,
    ) -> Result<crate::providers::EventStream, crate::providers::ProviderError> {
        let items: Vec<Result<String, crate::providers::ProviderError>> =
            self.payloads.iter().cloned().map(Ok).collect();
        Ok(Box::pin(futures_util::stream::iter(items)))
    }

    fn provider_id(&self) -> &'static str {
        "openai"
    }

    fn default_model(&self) -> &str {
        "stub-model"
    }
}

#[tokio::test]
async fn adapter_stream_with_tools_forwards_tokens_and_collects_calls() {
    use crate::harness::types::LlmClient as _;
    let stub = StubStreamClient {
        payloads: vec![
            serde_json::json!({"type": "token", "text": "De em "}).to_string(),
            r#"{"type":"token","text":"tra cuu."}"#.to_string(),
            r#"{"type":"tool_calls","calls":[{"id":"call_0","name":"web_search","arguments":{"query":"dias"},"args_error":null,"thought_signature":null}]}"#.to_string(),
            r#"{"type":"done","usage":{"input_tokens":7,"output_tokens":3},"thought":null}"#.to_string(),
        ],
    };
    let adapter = super::ProviderLlmAdapter::new(Box::new(stub), "stub-model");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<crate::harness::types::TurnPhase>();
    let resp = adapter
        .stream_with_tools(
            &[crate::harness::types::Message::user("tim dias")],
            &[crate::harness::types::ToolSchema {
                name: "web_search".into(),
                description: "search".into(),
                parameters: serde_json::json!({"type": "object"}),
            }],
            Some(&tx),
        )
        .await
        .unwrap();
    assert_eq!(resp.content, "De em tra cuu.");
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(resp.tool_calls[0].name, "web_search");
    assert_eq!(resp.usage.as_ref().unwrap().input_tokens, 7);
    let mut forwarded = String::new();
    while let Ok(p) = rx.try_recv() {
        assert_eq!(p.phase, "token");
        forwarded.push_str(p.detail.as_deref().unwrap_or(""));
    }
    assert_eq!(forwarded, "De em tra cuu.");
}

/// Stub provider whose stream replays `Result` items verbatim
/// (including `Err`s), and whose plain completion returns a distinct
/// fallback string so tests can tell which path produced the answer.
struct ErrStreamClient {
    items: Vec<Result<String, crate::providers::ProviderError>>,
}

#[async_trait::async_trait]
impl crate::providers::LlmClient for ErrStreamClient {
    async fn complete(
        &self,
        _req: &crate::providers::ChatRequest,
    ) -> Result<crate::providers::ChatResponse, crate::providers::ProviderError> {
        Ok(crate::providers::ChatResponse {
            content: "fallback-complete".into(),
            thought: None,
            tool_calls: vec![],
            usage: None,
            finish_reason: Some("stop".into()),
        })
    }

    async fn stream(
        &self,
        _req: &crate::providers::ChatRequest,
    ) -> Result<crate::providers::EventStream, crate::providers::ProviderError> {
        // `ProviderError` is not Clone; rebuild fresh items from a
        // spec is overkill — the test constructs the client per call
        // and the stream is consumed exactly once, so move them out
        // via a cloned description: store is drained by value here
        // because `stream` takes &self... use interior replay instead.
        let items: Vec<Result<String, crate::providers::ProviderError>> = self
            .items
            .iter()
            .map(|it| match it {
                Ok(s) => Ok(s.clone()),
                Err(crate::providers::ProviderError::Api { status, message, .. }) => {
                    Err(crate::providers::ProviderError::Api {
                        retry_after: None,
                        status: *status,
                        message: message.clone(),
                    })
                }
                Err(e) => Err(crate::providers::ProviderError::Parse(e.to_string())),
            })
            .collect();
        Ok(Box::pin(futures_util::stream::iter(items)))
    }

    fn provider_id(&self) -> &'static str {
        "openai"
    }

    fn default_model(&self) -> &str {
        "stub-model"
    }
}

#[tokio::test]
async fn adapter_stream_error_after_tokens_propagates_instead_of_truncating() {
    // H4 regression: tokens followed by a mid-stream Err used to be
    // swallowed (`let Ok(..) else continue`), returning the truncated
    // text as a successful turn.
    use crate::harness::types::LlmClient as _;
    let stub = ErrStreamClient {
        items: vec![
            Ok(r#"{"type":"token","text":"partial "}"#.to_string()),
            Ok(r#"{"type":"token","text":"answer"}"#.to_string()),
            Err(crate::providers::ProviderError::Api {
                retry_after: None,
                status: 500,
                message: "stream broke".into(),
            }),
        ],
    };
    let adapter = super::ProviderLlmAdapter::new(Box::new(stub), "stub-model");
    let err = adapter
        .stream_with_tools(&[crate::harness::types::Message::user("hi")], &[], None)
        .await
        .expect_err("mid-stream error after tokens must propagate, not truncate");
    assert!(
        err.to_string().contains("stream broke"),
        "error should carry the provider failure: {err}"
    );
}

#[tokio::test]
async fn adapter_stream_error_before_any_event_uses_plain_fallback() {
    // H4 companion: an Err before ANY token/tool-call event keeps the
    // pre-existing no-event fallback (plain complete_with_tools).
    use crate::harness::types::LlmClient as _;
    let stub = ErrStreamClient {
        items: vec![Err(crate::providers::ProviderError::Api {
            retry_after: None,
            status: 502,
            message: "stream never started".into(),
        })],
    };
    let adapter = super::ProviderLlmAdapter::new(Box::new(stub), "stub-model");
    let resp = adapter
        .stream_with_tools(&[crate::harness::types::Message::user("hi")], &[], None)
        .await
        .unwrap();
    assert_eq!(resp.content, "fallback-complete");
}

#[test]
fn stream_parser_maps_reasoning_events() {
    use super::{parse_stream_event, ParsedStreamEvent};
    match parse_stream_event(r#"{"type":"reasoning","text":"hmm, let me check"}"#) {
        ParsedStreamEvent::Reasoning(t) => assert_eq!(t, "hmm, let me check"),
        other => panic!("expected reasoning, got {other:?}"),
    }
}

#[tokio::test]
async fn adapter_stream_forwards_reasoning_and_keeps_it_out_of_content() {
    use crate::harness::types::LlmClient as _;
    let stub = StubStreamClient {
        payloads: vec![
            r#"{"type":"reasoning","text":"Need to search first."}"#.to_string(),
            serde_json::json!({"type": "token", "text": "Ket qua day."}).to_string(),
            r#"{"type":"done","usage":null,"thought":null}"#.to_string(),
        ],
    };
    let adapter = super::ProviderLlmAdapter::new(Box::new(stub), "stub-model");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<crate::harness::types::TurnPhase>();
    let resp = adapter
        .stream_with_tools(&[crate::harness::types::Message::user("hi")], &[], Some(&tx))
        .await
        .unwrap();
    assert_eq!(resp.content, "Ket qua day.");
    assert_eq!(resp.thought.as_deref(), Some("Need to search first."));
    let phases: Vec<(String, String)> = {
        let mut out = Vec::new();
        while let Ok(p) = rx.try_recv() {
            out.push((p.phase, p.detail.unwrap_or_default()));
        }
        out
    };
    assert_eq!(
        phases,
        vec![
            ("reasoning_token".to_string(), "Need to search first.".to_string()),
            ("token".to_string(), "Ket qua day.".to_string()),
        ]
    );
}

// -- vision: provider body shapes ------------------------------------

#[test]
fn vision_images_render_in_each_providers_wire_shape() {
    use crate::providers::{ChatRequest, Message, MessageImage};
    use std::time::Duration;
    let img = MessageImage {
        mime: "image/png".into(),
        data_base64: "aGVsbG8=".into(),
    };
    let msg = Message::user("what is this?").with_images(vec![img]);
    let req = ChatRequest::new("m", vec![msg]);

    // OpenAI: content parts with an image_url data URI.
    let openai = crate::providers::openai::OpenAiClient::new(
        "https://api.openai.com/v1",
        None,
        "gpt-x",
        Duration::from_secs(5),
        crate::providers::ProviderKind::OpenAI,
    )
    .unwrap();
    let body = openai.build_body(&req, "gpt-x", false);
    let content = &body["messages"][0]["content"];
    assert_eq!(content[0]["type"], "text");
    assert_eq!(content[1]["type"], "image_url");
    assert_eq!(
        content[1]["image_url"]["url"],
        "data:image/png;base64,aGVsbG8="
    );
    assert!(body["messages"][0].get("images").is_none());

    // Plain messages keep the legacy string-content shape.
    let plain = ChatRequest::new("m", vec![Message::user("hi")]);
    let body = openai.build_body(&plain, "gpt-x", false);
    assert_eq!(body["messages"][0]["content"], "hi");

    // Gemini: inlineData part alongside the text part.
    let gemini = crate::providers::gemini::GeminiClient::new(
        "https://generativelanguage.googleapis.com",
        None,
        "gemini-3-flash",
        Duration::from_secs(5),
    )
    .unwrap();
    let req3 = ChatRequest::new("gemini-3-flash", req.messages.clone());
    let body = gemini.build_body(&req3);
    let parts = &body["contents"][0]["parts"];
    assert_eq!(parts[0]["text"], "what is this?");
    assert_eq!(parts[1]["inlineData"]["mimeType"], "image/png");
    assert_eq!(parts[1]["inlineData"]["data"], "aGVsbG8=");

    // Anthropic: native image block.
    let anthropic = crate::providers::anthropic::AnthropicClient::new(
        "https://api.anthropic.com",
        None,
        "claude-x",
        Duration::from_secs(5),
    )
    .unwrap();
    let body = anthropic.build_body(&req, "claude-x", false);
    let blocks = &body["messages"][0]["content"];
    assert_eq!(blocks[0]["type"], "text");
    assert_eq!(blocks[1]["type"], "image");
    assert_eq!(blocks[1]["source"]["media_type"], "image/png");
    assert_eq!(blocks[1]["source"]["data"], "aGVsbG8=");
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
fn react_system_prompt_appends_evidence_rules() {
    let mut req = turn_request();
    req.system_prompt = Some("You are Alpha.".into());
    let out = react_system_prompt(&req).expect("prompt");
    assert!(out.starts_with("You are Alpha."));
    assert!(out.contains("EVIDENCE RULES"));
    assert!(out.contains("snippets are evidence too"));
    req.system_prompt = None;
    let out = react_system_prompt(&req).expect("prompt");
    assert!(out.starts_with("EVIDENCE RULES"));
    // The distance-honesty rule rides the same grounding block.
    assert!(out.contains("DISTANCES"));
    assert!(out.contains("đường chim bay"));
}

#[test]
fn react_system_prompt_local_search_gets_its_own_gear() {
    let mut req = turn_request();
    req.prompt = wrapped("tìm quán cơm gà gần nhất");
    req.system_prompt = Some("You are Alpha.".into());
    let out = react_system_prompt(&req).expect("prompt");
    assert!(out.contains("LOCAL SEARCH"), "got: {out}");
    assert!(out.contains("local-search"), "got: {out}");
    // The Quick cap line must NOT strangle a local search.
    assert!(!out.contains("QUICK LOOKUP"), "got: {out}");
}

// -- search routing: quick lookup vs deep research ---------------------------

#[test]
fn research_depth_single_facts_stay_quick() {
    for q in [
        "giá vàng hôm nay bao nhiêu một lượng?",
        "thời tiết Hà Nội ngày mai thế nào?",
        "ai là tổng thống Mỹ hiện nay?",
        "tỷ giá USD hôm nay",
        "khi nào Việt Nam đá trận tiếp theo?",
    ] {
        assert_eq!(
            classify_research_depth(&wrapped(q)),
            ResearchDepth::Quick,
            "should be quick: {q}"
        );
    }
}

#[test]
fn research_depth_explicit_and_structural_signals_go_deep() {
    for q in [
        "nghiên cứu giúp anh thị trường pin xe điện Việt Nam",
        "research the best vector databases in 2026",
        // compare (2) + breadth (1) = 3
        "so sánh các loại pin xe điện phổ biến trên thị trường",
        // two question marks (2) + compare (2) = 4
        "iPhone 16 khác gì 15? Nên chọn cái nào?",
        // explicit survey intent
        "làm khảo sát tổng quan về xu hướng AI agent năm nay",
    ] {
        assert_eq!(
            classify_research_depth(&wrapped(q)),
            ResearchDepth::Deep,
            "should be deep: {q}"
        );
    }
}

#[test]
fn research_depth_multilingual_explicit_goes_deep() {
    for q in [
        // fr: recherche approfondie (3) + compare stem (2)
        "Fais une recherche approfondie et compare les types de batteries pour véhicules électriques, avec les avantages et inconvénients de chacune.",
        // ja: 研究 (3) + 比較 (2) + 種類 (1)
        "電気自動車用バッテリーについて研究し、種類を比較してください",
        // zh: 研究 (3) + 比较 (2) + 优缺点 (2)
        "研究一下电动汽车电池，比较各种类型的优缺点",
        // ko: 연구 (3) + 비교 (2) + 종류 (1)
        "전기차 배터리를 연구하고 종류를 비교해 주세요",
        // de: recherchier (3) + vergleich (2)
        "Recherchiere und vergleiche die Batterietypen für Elektroautos, inklusive Vor- und Nachteile",
        // es: investiga (3) + compara (2) + tipos de (1)
        "Investiga y compara los tipos de baterías para coches eléctricos, con sus pros y contras",
        // pt: pesquis (3) + compare (2)
        "Pesquise e compare os tipos de baterias para carros elétricos",
        // ru: исслед (3) + сравн (2)
        "Исследуй и сравни типы аккумуляторов для электромобилей",
        // th: วิจัย (3) + เปรียบเทียบ (2)
        "ช่วยวิจัยและเปรียบเทียบประเภทแบตเตอรี่รถยนต์ไฟฟ้า",
        // id: teliti (3) + banding (2)
        "Teliti dan bandingkan jenis baterai mobil listrik",
    ] {
        assert_eq!(
            classify_research_depth(&wrapped(q)),
            ResearchDepth::Deep,
            "should be deep: {q}"
        );
    }
}

#[test]
fn research_depth_multilingual_single_facts_stay_quick() {
    for q in [
        "Quel temps fait-il à Paris aujourd'hui ?",
        "今日の東京の天気は？",
        "今天上海的天气怎么样？",
        "Wie ist das Wetter morgen in Berlin?",
        // de compare alone (2) mirrors the vi/en rule: still quick.
        "Was ist der Unterschied zwischen USD und EUR?",
        // es compare alone (2): still quick.
        "¿Cuál es la diferencia entre USD y EUR?",
    ] {
        assert_eq!(
            classify_research_depth(&wrapped(q)),
            ResearchDepth::Quick,
            "should be quick: {q}"
        );
    }
}

#[test]
fn research_depth_single_weak_signal_stays_quick() {
    // Comparison alone (2) is not enough — a quick A-vs-B fact check
    // should not trigger a minute-long research run.
    assert_eq!(
        classify_research_depth(&wrapped("USD khác gì EUR?")),
        ResearchDepth::Quick
    );
}

#[test]
fn research_gate_denies_deep_research_on_quick_turns() {
    // All -> DenyOnly([deep_research])
    match gate_research_tools(&BotTools::All, ResearchDepth::Quick) {
        BotTools::DenyOnly(list) => assert_eq!(list, vec!["deep_research".to_string()]),
        other => panic!("expected DenyOnly, got {other:?}"),
    }
    // Existing deny list is preserved and extended.
    match gate_research_tools(
        &BotTools::DenyOnly(vec!["shell_run".to_string()]),
        ResearchDepth::Quick,
    ) {
        BotTools::DenyOnly(list) => {
            assert!(list.iter().any(|t| t == "shell_run"));
            assert!(list.iter().any(|t| t == "deep_research"));
        }
        other => panic!("expected DenyOnly, got {other:?}"),
    }
    // Deep turns and explicit allowlists are never gated.
    assert!(matches!(
        gate_research_tools(&BotTools::All, ResearchDepth::Deep),
        BotTools::All
    ));
    assert!(matches!(
        gate_research_tools(
            &BotTools::Allow(vec!["deep_research".to_string()]),
            ResearchDepth::Quick
        ),
        BotTools::Allow(_)
    ));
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
