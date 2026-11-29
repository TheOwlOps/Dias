use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::extract::State;
use axum::http::StatusCode;
use serde_json::{json, Map, Value};

use super::super::bots::message_bot;
use super::*;
use crate::server::channels::FileChannelRegistry;
use crate::server::defaults::{
    EmptyToolRegistry, GithubUpdater, MemoryStorage, NoHarness, StaticProviderRegistry,
};
use crate::harness::TurnPhase;
use crate::server::state::{GroupMessageMeta, GroupPlanStep, NewBot, TurnResult};
use crate::server::{BoxFuture, Harness};

/// Test double: configured, answers every turn with a canned echo.
/// Production never fakes replies — this only exercises the route
/// plumbing (fan-out order, persistence, error mapping).
struct EchoHarness;

impl Harness for EchoHarness {
    fn is_configured(&self) -> bool {
        true
    }

    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        let reply = format!("echo from turn: {}", req.prompt.chars().take(24).collect::<String>());
        Box::pin(async move {
            Ok(TurnResult {
                reply,
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

/// Call the message handler on the plain JSON path and decode the
/// body — the handler now returns a `Response` (JSON or SSE).
async fn post_msg(
    state: &AppState,
    gid: &str,
    b: JsonBody,
) -> Result<Value, ApiError> {
    let resp = post_group_message(
        State(state.clone()),
        Path(gid.to_string()),
        axum::http::HeaderMap::new(),
        b,
    )
    .await?;
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    Ok(serde_json::from_slice(&bytes).unwrap())
}

fn test_state(harness: Arc<dyn Harness>) -> AppState {
    AppState {
        harness,
        tools: Arc::new(EmptyToolRegistry),
        providers: Arc::new(StaticProviderRegistry::default()),
        storage: Arc::new(MemoryStorage::new()),
        updater: Arc::new(GithubUpdater::new("test")),
        channels: Arc::new(FileChannelRegistry::new()),
        channel_adapters: Arc::new(crate::server::channels::adapter::AdapterRegistry::default()),
        version: "test".to_string(),
        start: Instant::now(),
        skills_dir: None,
        log: Arc::new(Mutex::new(VecDeque::new())),
        turn: Arc::new(crate::server::state::TurnLocks::new()),
        pool: Arc::new(crate::server::state::TurnPool::new()),
        daemon_wired: false,
        api_port: 18080,
        instance_id: "test-instance-id".to_string(),
        mcp: boom_mcp::McpManager::new(),
        tickets: Arc::new(crate::server::tickets::TicketStore::in_memory()),
    }
}

fn new_bot(name: &str) -> NewBot {
    NewBot {
        name: name.to_string(),
        description: String::new(),
        system_prompt: format!("You are {name}."),
        avatar_emoji: "🤖".to_string(),
        avatar_variant: None,
        avatar_color: None,
        allowed_tools: None,
        denied_tools: None,
        channel_bindings: None,
        skill_names: Vec::new(),
        provider_id: None,
        model: None,
        template_key: None,
    }
}

fn body(pairs: &[(&str, Value)]) -> JsonBody {
    let mut map = Map::new();
    for (k, v) in pairs {
        map.insert((*k).to_string(), v.clone());
    }
    JsonBody(map)
}

/// State with two bots ("One", "Two") and a group containing both.
fn state_with_group(harness: Arc<dyn Harness>) -> (AppState, String, String, String) {
    let state = test_state(harness);
    let b1 = state.storage.create_bot(new_bot("One")).unwrap();
    let b2 = state.storage.create_bot(new_bot("Two")).unwrap();
    let g = state
        .storage
        .create_bot_group("Team", vec![b1.id.clone(), b2.id.clone()])
        .unwrap();
    (state, b1.id, b2.id, g.id)
}

#[tokio::test]
async fn create_rejects_blank_name() {
    let state = test_state(Arc::new(NoHarness));
    let err = create_bot_group(State(state), body(&[("name", json!("  "))]))
        .await
        .unwrap_err();
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn create_rejects_unknown_bot_id() {
    let state = test_state(Arc::new(NoHarness));
    let err = create_bot_group(
        State(state),
        body(&[("name", json!("Team")), ("bot_ids", json!(["ghost", "ghost2"]))]),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn create_rejects_non_list_bot_ids() {
    let state = test_state(Arc::new(NoHarness));
    let err = create_bot_group(
        State(state),
        body(&[("name", json!("Team")), ("bot_ids", json!("nope"))]),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn create_ok_returns_201_with_group() {
    let state = test_state(Arc::new(NoHarness));
    let b1 = state.storage.create_bot(new_bot("One")).unwrap();
    let b2 = state.storage.create_bot(new_bot("Two")).unwrap();
    let (status, Json(resp)) = create_bot_group(
        State(state),
        body(&[("name", json!("Team")), ("bot_ids", json!([b1.id, b2.id]))]),
    )
    .await
    .unwrap();
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(resp["group"]["name"], json!("Team"));
    assert_eq!(resp["group"]["bot_ids"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn create_rejects_too_few_and_too_many_bots() {
    let state = test_state(Arc::new(NoHarness));
    let b1 = state.storage.create_bot(new_bot("One")).unwrap();
    let err = create_bot_group(
        State(state.clone()),
        body(&[("name", json!("Team")), ("bot_ids", json!([b1.id]))]),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);

    let mut ids = vec![b1.id.clone()];
    for i in 0..6 {
        let b = state.storage.create_bot(new_bot(&format!("B{i}"))).unwrap();
        ids.push(b.id);
    }
    let err = create_bot_group(
        State(state),
        body(&[("name", json!("Team")), ("bot_ids", json!(ids))]),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn add_bot_rejects_seventh_member() {
    let state = test_state(Arc::new(NoHarness));
    let mut ids = Vec::new();
    for i in 0..7 {
        let b = state.storage.create_bot(new_bot(&format!("M{i}"))).unwrap();
        ids.push(b.id);
    }
    let group = state
        .storage
        .create_bot_group("Team", ids[..6].to_vec())
        .unwrap();
    let err = add_bot_to_group(
        State(state),
        Path(group.id.clone()),
        body(&[("bot_id", json!(ids[6]))]),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn get_missing_group_is_404() {
    let state = test_state(Arc::new(NoHarness));
    let err = get_bot_group(State(state), Path("nope".to_string()))
        .await
        .unwrap_err();
    assert_eq!(err.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn get_group_returns_group_and_messages() {
    let (state, _, _, gid) = state_with_group(Arc::new(NoHarness));
    state
        .storage
        .add_bot_group_message(&gid, "", "user", "hi", &GroupMessageMeta::default())
        .unwrap();
    let Json(resp) = get_bot_group(State(state), Path(gid.clone())).await.unwrap();
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(resp["group"]["id"], json!(gid));
    assert_eq!(resp["messages"].as_array().unwrap().len(), 1);
    assert_eq!(resp["messages"][0]["text"], json!("hi"));
}

#[tokio::test]
async fn delete_missing_group_is_404() {
    let state = test_state(Arc::new(NoHarness));
    let err = delete_bot_group(State(state), Path("nope".to_string()))
        .await
        .unwrap_err();
    assert_eq!(err.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn delete_group_removes_it_and_its_messages() {
    let (state, _, _, gid) = state_with_group(Arc::new(NoHarness));
    state
        .storage
        .add_bot_group_message(&gid, "", "user", "hi", &GroupMessageMeta::default())
        .unwrap();
    let Json(resp) = delete_bot_group(State(state.clone()), Path(gid.clone()))
        .await
        .unwrap();
    assert_eq!(resp["ok"], json!(true));
    assert!(state.storage.get_bot_group(&gid).is_none());
    assert!(state.storage.list_bot_group_messages(&gid).is_empty());
}

#[tokio::test]
async fn add_bot_validations() {
    let (state, b1, _, gid) = state_with_group(Arc::new(NoHarness));
    // Missing bot_id → 400.
    let err = add_bot_to_group(State(state.clone()), Path(gid.clone()), body(&[]))
        .await
        .unwrap_err();
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    // Unknown bot → 404.
    let err = add_bot_to_group(
        State(state.clone()),
        Path(gid.clone()),
        body(&[("bot_id", json!("ghost"))]),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::NOT_FOUND);
    // Unknown group → 404.
    let err = add_bot_to_group(
        State(state.clone()),
        Path("nope".to_string()),
        body(&[("bot_id", json!(b1))]),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::NOT_FOUND);
    // Adding an existing member is a no-op success.
    let Json(resp) = add_bot_to_group(
        State(state.clone()),
        Path(gid.clone()),
        body(&[("bot_id", json!(b1))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(resp["group"]["bot_ids"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn remove_bot_validations() {
    let (state, b1, _, gid) = state_with_group(Arc::new(NoHarness));
    // Unknown group → 404.
    let err = remove_bot_from_group(
        State(state.clone()),
        Path(("nope".to_string(), b1.clone())),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::NOT_FOUND);
    // Bot not a member → 404.
    let other = state.storage.create_bot(new_bot("Other")).unwrap();
    let err = remove_bot_from_group(
        State(state.clone()),
        Path((gid.clone(), other.id.clone())),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::NOT_FOUND);
    // Happy path.
    let Json(resp) = remove_bot_from_group(State(state.clone()), Path((gid.clone(), b1.clone())))
        .await
        .unwrap();
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(resp["group"]["bot_ids"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn group_message_validations() {
    let (state, b1, _, gid) = state_with_group(Arc::new(EchoHarness));
    // Unknown group → 404.
    let err = post_msg(&state, "nope", body(&[("text", json!("hi"))]))
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::NOT_FOUND);
    // Blank text → 400.
    let err = post_msg(&state, &gid, body(&[("text", json!("  "))]))
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    // Unknown sender → 404.
    let err = post_msg(&state, &gid, body(&[("text", json!("hi")), ("from_bot_id", json!("ghost"))]))
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::NOT_FOUND);
    // Non-string sender → 400.
    let err = post_msg(&state, &gid, body(&[("text", json!("hi")), ("from_bot_id", json!(42))]))
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    // Nothing persisted on validation failures.
    assert!(state.storage.list_bot_group_messages(&gid).is_empty());
    let _ = b1;
}

#[tokio::test]
async fn group_message_503_when_harness_unconfigured() {
    let (state, _, _, gid) = state_with_group(Arc::new(NoHarness));
    let err = post_msg(&state, &gid, body(&[("text", json!("hi"))]))
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::SERVICE_UNAVAILABLE);
    // No partial state: the incoming message is only persisted once the
    // turn actually runs.
    assert!(state.storage.list_bot_group_messages(&gid).is_empty());
}

/// Harness whose turns block until the test opens the gate
/// (semaphore permits) — for proving queueing behaviour with
/// turns genuinely in flight.
struct GateHarness {
    gate: Arc<tokio::sync::Semaphore>,
}

impl Harness for GateHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        let gate = self.gate.clone();
        Box::pin(async move {
            let _permit = gate.acquire().await.expect("gate open");
            Ok(TurnResult {
                reply: format!("echo from turn: {}", req.prompt.chars().take(24).collect::<String>()),
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

/// The per-dispatch DM registry (parallel-chat §2.7): DMs are
/// attributed to exactly the dispatch whose `turn_id` was current
/// when they were created, and draining one dispatch never
/// touches a sibling's entry — the property the old `dm_before`
/// snapshot diff could not provide under parallel dispatches.
#[test]
fn dispatch_dm_registry_attributes_by_turn_id() {
    record_dispatch_dm("turn-reg-a", "dm-1");
    record_dispatch_dm("turn-reg-b", "dm-2");
    record_dispatch_dm("turn-reg-a", "dm-3");
    assert_eq!(take_dispatch_dm_ids("turn-reg-a"), vec!["dm-1", "dm-3"]);
    assert_eq!(take_dispatch_dm_ids("turn-reg-b"), vec!["dm-2"]);
    assert!(take_dispatch_dm_ids("turn-reg-a").is_empty(), "drained entries stay drained");
}

/// Parallel-chat P2 (design §2.7, Drill B/E for groups): a second
/// message to a group whose dispatch is still running is ACCEPTED
/// as an independent dispatch (no 429 — the old try-only lock is
/// gone); dispatches run at most 2 at a time per group, the rest
/// queue FIFO, and intake refuses with 429 ONLY when the group's
/// queue would exceed 10 waiting dispatches.
#[tokio::test]
async fn group_message_parallel_dispatches_queue_and_429_only_when_queue_full() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let (state, _b1, _b2, gid) = state_with_group(Arc::new(GateHarness { gate: gate.clone() }));
    let group_key = format!("group:{gid}");
    // 12 concurrent dispatches: 2 run (cap per group), 10 queue.
    let mut handles = Vec::new();
    for i in 0..12 {
        let st = state.clone();
        let g = gid.clone();
        handles.push(tokio::spawn(async move {
            post_msg(&st, &g, body(&[("text", json!(format!("msg {i}")))]))
                .await
        }));
    }
    // Wait until every intake has landed in the pool.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let n = state.pool.turns_for(&group_key).len();
        if n == 12 {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "only {n}/12 intakes landed");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(state.pool.running_count(&group_key), 2, "group dispatch cap is 2");
    // The 13th message would push the queue to 11 waiting (> 10).
    let err = post_msg(&state, &gid, body(&[("text", json!("one too many"))]))
        .await
        .unwrap_err();
    assert_eq!(err.status(), StatusCode::TOO_MANY_REQUESTS);
    // Every accepted message was persisted at intake, in arrival
    // order, before any dispatch ran; the refused one was not.
    let stored = state.storage.list_bot_group_messages(&gid);
    assert_eq!(
        stored.iter().filter(|m| m.bot_id.is_empty() || m.bot_name == "user").count(),
        12,
        "all 12 accepted owner messages persist at intake: {stored:?}"
    );
    // Open the gate: all 12 dispatches complete, none 429'd.
    gate.add_permits(1000);
    for h in handles {
        let resp = h.await.unwrap().expect("queued dispatch must not 429");
        assert_eq!(resp["ok"], json!(true));
    }
    assert!(!state.pool.has_active(&group_key), "pool drained after all dispatches");
    // Pairing (parallel-chat §2.7): every dispatch's persisted bot
    // reply carries `reply_to_id` = the id of ITS owner message,
    // and the 12 replies pair 1:1 with the 12 owner messages —
    // even though the dispatches finished out of order.
    let stored = state.storage.list_bot_group_messages(&gid);
    let owner_ids: std::collections::HashSet<&str> = stored
        .iter()
        .filter(|m| m.bot_id.is_empty())
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(owner_ids.len(), 12);
    let paired: std::collections::HashSet<&str> = stored
        .iter()
        .filter(|m| !m.bot_id.is_empty())
        .map(|m| {
            m.reply_to_id
                .as_deref()
                .expect("every dispatch reply persists with reply_to_id")
        })
        .collect();
    assert_eq!(paired, owner_ids, "replies pair 1:1 with owner messages");
}

#[tokio::test]
async fn group_message_fans_out_in_order_and_persists() {
    let (state, b1, b2, gid) = state_with_group(Arc::new(EchoHarness));
    // From b1: only b2 replies.
    let resp = post_msg(&state, &gid, body(&[("text", json!("hello")), ("from_bot_id", json!(b1))]))
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    let replies = resp["replies"].as_array().unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["bot_id"], json!(b2));
    assert_eq!(replies[0]["bot_name"], json!("Two"));
    assert!(replies[0]["reply"].as_str().unwrap().starts_with("echo from turn:"));

    // Persisted: the incoming message + the one reply, oldest first.
    let messages = state.storage.list_bot_group_messages(&gid);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].bot_id, b1);
    assert_eq!(messages[0].bot_name, "One");
    assert_eq!(messages[0].text, "hello");
    assert_eq!(messages[1].bot_id, b2);

    // No sender (user message): chief triage flow. EchoHarness emits no
    // handoffs, so the chief answers directly with no delegation.
    let resp = post_msg(&state, &gid, body(&[("text", json!("again"))]))
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(resp["delegated"], json!(false));
    // Chief is "One" (first member).
    assert_eq!(resp["chief_name"], json!("One"));
    assert!(resp["chief_reply"].as_str().unwrap().starts_with("echo from turn:"));
    let replies = resp["replies"].as_array().unwrap();
    assert!(replies.is_empty());
    // Persisted: prior 2 + user msg + chief reply = 4.
    assert_eq!(state.storage.list_bot_group_messages(&gid).len(), 4);
}

#[tokio::test]
async fn chief_delegates_via_handoff() {
    // Harness whose triage reply contains a handoff to "Two".
    struct HandoffHarness;
    impl Harness for HandoffHarness {
        fn is_configured(&self) -> bool {
            true
        }
        fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
            let reply = if req.prompt.contains("Triage this now") {
                "I'll have Two handle it.\n[HANDOFF:@Two] do the task".to_string()
            } else if req.prompt.contains("consolidated final answer") {
                "Final: done.".to_string()
            } else {
                format!("specialist did: {}", req.prompt.chars().take(20).collect::<String>())
            };
            Box::pin(async move {
                Ok(TurnResult {
                    reply,
                    strategy: "auto".to_string(),
                    errors: Map::new(),
                })
            })
        }
    }
    let (state, b1, b2, gid) = state_with_group(Arc::new(HandoffHarness));
    let resp = post_msg(&state, &gid, body(&[("text", json!("please do the thing"))]))
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(resp["delegated"], json!(true));
    assert_eq!(resp["chief_id"], json!(b1));
    // One specialist reply from Two.
    let replies = resp["replies"].as_array().unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["bot_id"], json!(b2));
    // Handoff directive stripped from the visible reply.
    assert!(!replies[0]["reply"].as_str().unwrap().contains("[HANDOFF:"));
    // Chief synthesized the final answer.
    assert_eq!(resp["chief_reply"], json!("Final: done."));
    // Persisted: user msg + specialist reply + chief final = 3.
    assert_eq!(state.storage.list_bot_group_messages(&gid).len(), 3);
}

/// Call the message handler on the SSE path (`Accept:
/// text/event-stream`) and return the raw stream text. Until this
/// test existed, every group test drove the plain JSON path
/// (`progress: None`), so the live `handoff` phase event — the one
/// the desktop UI renders as a 🤝 divider — had no coverage at all.
async fn post_msg_sse(state: &AppState, gid: &str, b: JsonBody) -> String {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::ACCEPT,
        axum::http::HeaderValue::from_static("text/event-stream"),
    );
    let resp = post_group_message(State(state.clone()), Path(gid.to_string()), headers, b)
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test]
async fn chief_handoff_event_streams_on_sse_path() {
    // Same delegation script as `chief_delegates_via_handoff`, but
    // driven over the streaming route the desktop actually uses.
    struct SseHandoffHarness;
    impl Harness for SseHandoffHarness {
        fn is_configured(&self) -> bool {
            true
        }
        fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
            let reply = if req.prompt.contains("Triage this now") {
                "I'll have Two handle it.\n[HANDOFF:@Two] do the task".to_string()
            } else if req.prompt.contains("consolidated final answer") {
                "Final: done.".to_string()
            } else {
                "specialist reply".to_string()
            };
            Box::pin(async move {
                Ok(TurnResult {
                    reply,
                    strategy: "auto".to_string(),
                    errors: Map::new(),
                })
            })
        }
    }
    let (state, _b1, _b2, gid) = state_with_group(Arc::new(SseHandoffHarness));
    let raw = post_msg_sse(&state, &gid, body(&[("text", json!("please do the thing"))])).await;
    // The handoff fires as a live `status` event — tagged with the
    // chief, detail "One -> Two" — before the final result event.
    let handoff_at = raw
        .find("\"phase\":\"handoff\"")
        .expect("SSE stream must carry a handoff phase event");
    assert!(
        raw.contains("\"detail\":\"One -> Two\""),
        "handoff event must name source -> target, got:\n{raw}"
    );
    let result_at = raw
        .find("event: result")
        .expect("SSE stream must end with a result event");
    assert!(
        handoff_at < result_at,
        "handoff must stream live, before the result:\n{raw}"
    );
}

#[tokio::test]
async fn message_bot_validations_and_503() {
    let state = test_state(Arc::new(NoHarness));
    let bot = state.storage.create_bot(new_bot("Solo")).unwrap();
    // Unknown bot → 404.
    let err = message_bot(
        State(state.clone()),
        Path("ghost".to_string()),
        body(&[("text", json!("hi"))]),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::NOT_FOUND);
    // Blank text → 400.
    let err = message_bot(
        State(state.clone()),
        Path(bot.id.clone()),
        body(&[("text", json!("  "))]),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    // Unconfigured harness → 503.
    let err = message_bot(
        State(state.clone()),
        Path(bot.id.clone()),
        body(&[("text", json!("hi"))]),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn message_bot_returns_harness_reply() {
    let state = test_state(Arc::new(EchoHarness));
    let bot = state.storage.create_bot(new_bot("Solo")).unwrap();
    let Json(resp) = message_bot(
        State(state.clone()),
        Path(bot.id.clone()),
        body(&[("text", json!("hello")), ("from_name", json!("Son"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(resp["bot_id"], json!(bot.id));
    assert!(resp["reply"].as_str().unwrap().starts_with("echo from turn:"));
}

/// Parallel-chat P2 (design §2.1, Drill E for the bot surface):
/// concurrent messages to one bot are ACCEPTED and queue under
/// the shared TurnPool per-bot budget — the old try-only
/// `bot:{id}` lock's 429 "agent busy" is gone. Intake refuses
/// with 429 ONLY when the bot's queue would exceed 10 waiting
/// turns (3 running under the per-conversation cap + 10 queued
/// are accepted; the next intake is refused).
#[tokio::test]
async fn message_bot_parallel_turns_queue_and_429_only_when_queue_full() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let state = test_state(Arc::new(GateHarness { gate: gate.clone() }));
    let bot = state.storage.create_bot(new_bot("Solo")).unwrap();
    let bot_key = format!("bot:{}", bot.id);
    let mut handles = Vec::new();
    for i in 0..13 {
        let st = state.clone();
        let bid = bot.id.clone();
        handles.push(tokio::spawn(async move {
            message_bot(
                State(st),
                Path(bid),
                body(&[("text", json!(format!("hi {i}")))]),
            )
            .await
        }));
    }
    // Wait until every intake has landed in the pool.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let n = state.pool.turns_for(&bot_key).len();
        if n == 13 {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "only {n}/13 intakes landed");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(state.pool.running_count(&bot_key), 3, "per-conversation cap is 3");
    assert_eq!(state.pool.bot_running_count(&bot.id), 3);
    // The 14th message would push the queue to 11 waiting (> 10).
    let err = message_bot(
        State(state.clone()),
        Path(bot.id.clone()),
        body(&[("text", json!("one too many"))]),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::TOO_MANY_REQUESTS);
    // Open the gate: all 13 turns complete, none 429'd.
    gate.add_permits(1000);
    for h in handles {
        let Json(resp) = h.await.unwrap().expect("queued turn must not 429");
        assert_eq!(resp["ok"], json!(true));
    }
    assert!(!state.pool.has_active(&bot_key), "pool drained after all turns");
}
// ---------------------------------------------------------------------------
// Vision input on the 1:1 bot message route
// ---------------------------------------------------------------------------

/// Harness double that records the images attached to every turn
/// (as `(mime, data_base64)` pairs).
struct ImageCaptureHarness {
    turns: Arc<Mutex<Vec<Vec<(String, String)>>>>,
}

impl Harness for ImageCaptureHarness {
    fn is_configured(&self) -> bool {
        true
    }

    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        self.turns.lock().unwrap().push(
            req.images
                .iter()
                .map(|i| (i.mime.clone(), i.data_base64.clone()))
                .collect(),
        );
        Box::pin(async move {
            Ok(TurnResult {
                reply: "saw it".to_string(),
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

#[tokio::test]
async fn message_bot_with_image_reaches_turn_and_persists_batch() {
    let turns = Arc::new(Mutex::new(Vec::new()));
    let state = test_state(Arc::new(ImageCaptureHarness {
        turns: turns.clone(),
    }));
    let bot = state.storage.create_bot(new_bot("Solo")).unwrap();
    let session_id = format!("botmsg_{}", bot.id);

    // A DM carrying an image: the bot's turn must actually see it.
    let Json(resp) = message_bot(
        State(state.clone()),
        Path(bot.id.clone()),
        body(&[
            ("text", json!("nhìn nè")),
            (
                "images",
                json!([{ "mime": "image/png", "data_base64": "aGVsbG8=" }]),
            ),
        ]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));

    // The batch is persisted under the bot session key (same
    // convention as POST /api/chat).
    let saved = crate::server::attachments::load_session_images(&session_id);
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].mime, "image/png");
    assert_eq!(saved[0].data_base64, "aGVsbG8=");

    // A text-only follow-up re-attaches the saved batch — the exact
    // behavior POST /api/chat has — so "phóng to ảnh trên" still
    // shows the bot the picture.
    let Json(resp) = message_bot(
        State(state.clone()),
        Path(bot.id.clone()),
        body(&[("text", json!("phóng to phần trên giúp anh"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));

    let turns = turns.lock().unwrap();
    assert_eq!(turns.len(), 2, "turns: {turns:?}");
    let expected = vec![("image/png".to_string(), "aGVsbG8=".to_string())];
    assert_eq!(turns[0], expected);
    assert_eq!(turns[1], expected, "follow-up must re-attach the batch");
    drop(turns);
    crate::server::attachments::delete_session_images(&session_id);
}

#[tokio::test]
async fn message_bot_text_only_carries_no_images() {
    let turns = Arc::new(Mutex::new(Vec::new()));
    let state = test_state(Arc::new(ImageCaptureHarness {
        turns: turns.clone(),
    }));
    let bot = state.storage.create_bot(new_bot("Solo")).unwrap();
    let Json(resp) = message_bot(
        State(state.clone()),
        Path(bot.id.clone()),
        body(&[("text", json!("hello"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    let turns = turns.lock().unwrap();
    assert_eq!(turns.len(), 1);
    assert!(turns[0].is_empty(), "turns: {turns:?}");
    drop(turns);
    // And nothing was persisted for the session.
    assert!(
        crate::server::attachments::load_session_images(&format!("botmsg_{}", bot.id))
            .is_empty()
    );
}

#[tokio::test]
async fn message_bot_rejects_invalid_images_but_accepts_image_only() {
    let state = test_state(Arc::new(EchoHarness));
    let bot = state.storage.create_bot(new_bot("Solo")).unwrap();
    // Bad mime → 400, same error behavior as the chat/group routes.
    let err = message_bot(
        State(state.clone()),
        Path(bot.id.clone()),
        body(&[
            ("text", json!("hi")),
            (
                "images",
                json!([{ "mime": "text/plain", "data_base64": "aGVsbG8=" }]),
            ),
        ]),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    // An image-only message (no text at all) is accepted, like the
    // group route — the bot still gets a turn.
    let Json(resp) = message_bot(
        State(state.clone()),
        Path(bot.id.clone()),
        body(&[(
            "images",
            json!([{ "mime": "image/png", "data_base64": "aGVsbG8=" }]),
        )]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    crate::server::attachments::delete_session_images(&format!("botmsg_{}", bot.id));
}

#[tokio::test]
async fn factory_creates_real_bot_and_joins_group() {
    use crate::groups::bot_factory::{
        BotFactoryContext, BotFactoryExecutor, CreateBotRequest,
    };
    use crate::server::routes::bots::StorageBotFactory;

    let (state, b1, _b2, gid) = state_with_group(Arc::new(NoHarness));
    let factory = StorageBotFactory::new(state.clone());
    let ctx = BotFactoryContext {
        executor: Arc::new(StorageBotFactory::new(state.clone())),
        group_id: Some(gid.clone()),
        requester_bot_id: b1.clone(),
        requester_bot_name: "One".to_string(),
    };
    let created = factory
        .create_bot(
            &ctx,
            &CreateBotRequest {
                name: "Scout".to_string(),
                job: "Track competitor pricing pages daily and flag changes".to_string(),
                avatar_variant: Some("star".to_string()),
                avatar_color: None,
                add_to_group: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(created.name, "Scout");
    assert!(created.added_to_group);
    let stored = state.storage.get_bot(&created.id).unwrap();
    assert_eq!(stored.avatar_variant.as_deref(), Some("star"));
    let group = state.storage.get_bot_group(&gid).unwrap();
    assert!(group.bot_ids.contains(&created.id));
}

#[tokio::test]
async fn factory_rejects_duplicate_name_and_vague_job() {
    use crate::groups::bot_factory::{
        BotFactoryContext, BotFactoryExecutor, CreateBotRequest,
    };
    use crate::server::routes::bots::StorageBotFactory;

    let (state, b1, _b2, gid) = state_with_group(Arc::new(NoHarness));
    let factory = StorageBotFactory::new(state.clone());
    let ctx = BotFactoryContext {
        executor: Arc::new(StorageBotFactory::new(state.clone())),
        group_id: Some(gid),
        requester_bot_id: b1,
        requester_bot_name: "One".to_string(),
    };
    let dup = factory
        .create_bot(
            &ctx,
            &CreateBotRequest {
                name: "one".to_string(),
                job: "A perfectly long enough job description here".to_string(),
                avatar_variant: None,
                avatar_color: None,
                add_to_group: false,
            },
        )
        .await;
    assert!(dup.unwrap_err().contains("already exists"));
    let vague = factory
        .create_bot(
            &ctx,
            &CreateBotRequest {
                name: "Fresh".to_string(),
                job: "help out".to_string(),
                avatar_variant: None,
                avatar_color: None,
                add_to_group: false,
            },
        )
        .await;
    assert!(vague.unwrap_err().contains("too vague"));
}

#[tokio::test]
async fn dm_async_wakes_recipient_in_background() {
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;

    let (state, b1, _b2, gid) = state_with_group(Arc::new(EchoHarness));
    let group = state.storage.get_bot_group(&gid).unwrap();
    let out = with_dm_scope(&state, &group, &b1, "One", None, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "Summarize the attached launch notes into three bullets",
                "context": "Launch is next Tuesday",
                "async": true,
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(true));
    assert_eq!(out["async"], json!(true));
    let dm_id = out["dm_id"].as_str().unwrap().to_string();

    // The reply lands in the DM thread once the background turn runs.
    let mut final_status = String::new();
    for _ in 0..50 {
        let dms = state.storage.list_bot_dms(&gid);
        if let Some(dm) = dms.iter().find(|d| d.id == dm_id) {
            final_status = dm.status.as_str().to_string();
            if final_status == "replied" {
                assert!(dm.reply.as_deref().unwrap_or("").contains("echo from turn"));
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(final_status, "replied");
}

#[tokio::test]
async fn group_message_images_persist_in_history_and_reattach() {
    // Attachments live on disk under BOOM_HOME; point it at a temp dir
    // for this test and restore whatever was there afterwards.
    // Serialized with the other BOOM_HOME mutator in this module (the
    // F2 shield test) via SHIELD_ENV_LOCK: two unguarded env flips
    // race — each test reads the other's home mid-flight.
    let _env_guard = crate::security::secret_shield::SHIELD_ENV_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let prev = std::env::var("BOOM_HOME").ok();
    unsafe { std::env::set_var("BOOM_HOME", dir.path()) };

    struct CaptureHarness(Arc<Mutex<Vec<usize>>>);
    impl Harness for CaptureHarness {
        fn is_configured(&self) -> bool {
            true
        }
        fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
            self.0.lock().unwrap().push(req.images.len());
            Box::pin(async move {
                Ok(TurnResult {
                    reply: "ok".to_string(),
                    strategy: "auto".to_string(),
                    errors: Map::new(),
                })
            })
        }
    }
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (state, _b1, _b2, gid) = state_with_group(Arc::new(CaptureHarness(seen.clone())));

    let img = json!([{ "mime": "image/png", "data_base64": "aGVsbG8=" }]);
    let _ = post_msg(
        &state,
        &gid,
        body(&[("text", json!("nhìn ảnh này")), ("images", img)]),
    )
    .await
    .unwrap();

    // History carries the image as a data URL on the user message.
    let detail = get_bot_group(State(state.clone()), Path(gid.clone()))
        .await
        .unwrap()
        .0;
    let msgs = detail["messages"].as_array().unwrap();
    let user_msg = msgs
        .iter()
        .find(|m| m["text"] == "nhìn ảnh này")
        .expect("user message persisted");
    let images = user_msg["images"].as_array().expect("images in history");
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].as_str().unwrap(), "data:image/png;base64,aGVsbG8=");

    // A follow-up with no images re-attaches the group's latest batch:
    // every bot turn in both posts must have carried exactly 1 image.
    let _ = post_msg(&state, &gid, body(&[("text", json!("tiếp đi"))]))
        .await
        .unwrap();
    let seen = seen.lock().unwrap();
    assert!(seen.len() >= 2, "expected turns from both posts: {seen:?}");
    assert!(
        seen.iter().all(|&n| n == 1),
        "every turn should carry the image, got {seen:?}"
    );
    drop(seen);

    match prev {
        Some(v) => unsafe { std::env::set_var("BOOM_HOME", v) },
        None => unsafe { std::env::remove_var("BOOM_HOME") },
    }
}

// ---------------------------------------------------------------------------
// Per-bot provider override + composer mode on group turns
// ---------------------------------------------------------------------------

/// One captured harness turn: which bot spoke, with which provider
/// override and which composer mode the route handed the harness.
#[derive(Clone, Debug, PartialEq)]
struct CapturedTurn {
    bot_id: Option<String>,
    provider_id: Option<String>,
    model: Option<String>,
    mode: Option<String>,
}

/// Harness double that records the routing fields of every
/// TurnRequest. When `delegate` is set, a chief triage prompt is
/// answered with a handoff to "Two" (same convention as the
/// HandoffHarness in `chief_delegates_via_handoff`).
struct TurnCaptureHarness {
    turns: Arc<Mutex<Vec<CapturedTurn>>>,
    delegate: bool,
}

impl Harness for TurnCaptureHarness {
    fn is_configured(&self) -> bool {
        true
    }

    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        self.turns.lock().unwrap().push(CapturedTurn {
            bot_id: req.bot_id.clone(),
            provider_id: req
                .provider_override
                .as_ref()
                .map(|p| p.provider_id.clone()),
            model: req
                .provider_override
                .as_ref()
                .and_then(|p| p.model.clone()),
            mode: req.mode.clone(),
        });
        let reply = if self.delegate && req.prompt.contains("Triage this now") {
            "I'll have Two handle it.\n[HANDOFF:@Two] do the task".to_string()
        } else if req.prompt.contains("consolidated final answer") {
            "Final: done.".to_string()
        } else {
            "turn reply".to_string()
        };
        Box::pin(async move {
            Ok(TurnResult {
                reply,
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

fn bot_with_provider(name: &str, provider: Option<(&str, &str)>) -> NewBot {
    let mut nb = new_bot(name);
    if let Some((pid, model)) = provider {
        nb.provider_id = Some(pid.to_string());
        nb.model = Some(model.to_string());
    }
    nb
}

/// Group of "One" (chief — first member) + "Two", each with an
/// optional own provider/model.
fn provider_group_state(
    harness: Arc<dyn Harness>,
    one_provider: Option<(&str, &str)>,
    two_provider: Option<(&str, &str)>,
) -> (AppState, String, String, String) {
    let state = test_state(harness);
    let b1 = state
        .storage
        .create_bot(bot_with_provider("One", one_provider))
        .unwrap();
    let b2 = state
        .storage
        .create_bot(bot_with_provider("Two", two_provider))
        .unwrap();
    let g = state
        .storage
        .create_bot_group("Team", vec![b1.id.clone(), b2.id.clone()])
        .unwrap();
    (state, b1.id, b2.id, g.id)
}

#[tokio::test]
async fn group_chief_turn_honors_provider_override() {
    let turns = Arc::new(Mutex::new(Vec::new()));
    let harness = Arc::new(TurnCaptureHarness {
        turns: turns.clone(),
        delegate: false,
    });
    let (state, b1, _b2, gid) =
        provider_group_state(harness, Some(("prov-one", "model-one")), None);

    // Chief flow (user message, no mentions): the chief's turn must
    // carry the chief's own provider/model — group turns used to drop
    // it and silently run on the global active provider.
    let resp = post_msg(&state, &gid, body(&[("text", json!("hello team"))]))
        .await
        .unwrap();
    assert_eq!(resp["ok"], json!(true));
    {
        let turns = turns.lock().unwrap();
        assert_eq!(turns.len(), 1, "turns: {turns:?}");
        assert_eq!(turns[0].bot_id.as_deref(), Some(b1.as_str()));
        assert_eq!(turns[0].provider_id.as_deref(), Some("prov-one"));
        assert_eq!(turns[0].model.as_deref(), Some("model-one"));
        // No mode in the body → None (auto), exactly as before.
        assert!(turns[0].mode.is_none(), "turns: {turns:?}");
    }

    // An unrecognized mode value is ignored (auto), same as the 1:1
    // route; the provider override is unaffected.
    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("again")), ("mode", json!("bogus"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    let turns = turns.lock().unwrap();
    assert_eq!(turns.len(), 2, "turns: {turns:?}");
    assert!(turns[1].mode.is_none(), "turns: {turns:?}");
    assert_eq!(turns[1].provider_id.as_deref(), Some("prov-one"));
}

#[tokio::test]
async fn group_turns_share_specialist_override_mode_ignored() {
    let turns = Arc::new(Mutex::new(Vec::new()));
    let harness = Arc::new(TurnCaptureHarness {
        turns: turns.clone(),
        delegate: true,
    });
    // Chief "One" has no provider of its own; specialist "Two" does.
    let (state, b1, b2, gid) =
        provider_group_state(harness, None, Some(("prov-two", "model-two")));

    let resp = post_msg(
        &state,
        &gid,
        body(&[
            ("text", json!("please do the thing")),
            ("mode", json!("cowork")),
        ]),
    )
    .await
    .unwrap();
    assert_eq!(resp["delegated"], json!(true));

    let turns = turns.lock().unwrap();
    assert_eq!(turns.len(), 3, "triage + specialist + synthesis: {turns:?}");
    // Triage (chief): no own provider → no override.
    assert_eq!(turns[0].bot_id.as_deref(), Some(b1.as_str()));
    assert!(turns[0].provider_id.is_none(), "turns: {turns:?}");
    // Specialist: the delegated bot's own provider/model.
    assert_eq!(turns[1].bot_id.as_deref(), Some(b2.as_str()));
    assert_eq!(turns[1].provider_id.as_deref(), Some("prov-two"));
    assert_eq!(turns[1].model.as_deref(), Some("model-two"));
    // Synthesis (chief again): still no override.
    assert_eq!(turns[2].bot_id.as_deref(), Some(b1.as_str()));
    assert!(turns[2].provider_id.is_none(), "turns: {turns:?}");
    // The client-sent mode is ignored (routing is automatic now):
    // every turn of this message runs with mode None.
    assert!(
        turns.iter().all(|t| t.mode.is_none()),
        "turns: {turns:?}"
    );
}

#[tokio::test]
async fn group_mention_turn_honors_mentioned_bots_override() {
    let turns = Arc::new(Mutex::new(Vec::new()));
    let harness = Arc::new(TurnCaptureHarness {
        turns: turns.clone(),
        delegate: false,
    });
    let (state, _b1, b2, gid) =
        provider_group_state(harness, None, Some(("prov-two", "model-two")));

    let resp = post_msg(
        &state,
        &gid,
        body(&[
            ("text", json!("@Two cho mình hỏi")),
            ("mode", json!("chat")),
        ]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    let turns = turns.lock().unwrap();
    assert_eq!(turns.len(), 1, "turns: {turns:?}");
    assert_eq!(turns[0].bot_id.as_deref(), Some(b2.as_str()));
    assert_eq!(turns[0].provider_id.as_deref(), Some("prov-two"));
    assert_eq!(turns[0].model.as_deref(), Some("model-two"));
    // Client-sent "chat" mode is ignored — routing is automatic.
    assert!(turns[0].mode.is_none(), "turns: {turns:?}");
}

#[tokio::test]
async fn group_fanout_turn_honors_override() {
    let turns = Arc::new(Mutex::new(Vec::new()));
    let harness = Arc::new(TurnCaptureHarness {
        turns: turns.clone(),
        delegate: false,
    });
    let (state, b1, b2, gid) =
        provider_group_state(harness, None, Some(("prov-two", "model-two")));

    // Fan-out flow: a member bot spoke, so only "Two" replies.
    let resp = post_msg(
        &state,
        &gid,
        body(&[
            ("text", json!("mọi người xem giúp")),
            ("from_bot_id", json!(b1)),
            ("mode", json!("cowork")),
        ]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    let turns = turns.lock().unwrap();
    assert_eq!(turns.len(), 1, "turns: {turns:?}");
    assert_eq!(turns[0].bot_id.as_deref(), Some(b2.as_str()));
    assert_eq!(turns[0].provider_id.as_deref(), Some("prov-two"));
    assert_eq!(turns[0].model.as_deref(), Some("model-two"));
    // Client-sent "cowork" mode is ignored — routing is automatic.
    assert!(turns[0].mode.is_none(), "turns: {turns:?}");
}

#[tokio::test]
async fn group_dm_recipient_turn_honors_recipient_override() {
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;

    let turns = Arc::new(Mutex::new(Vec::new()));
    let harness = Arc::new(TurnCaptureHarness {
        turns: turns.clone(),
        delegate: false,
    });
    let (state, b1, b2, gid) =
        provider_group_state(harness, None, Some(("prov-two", "model-two")));
    let group = state.storage.get_bot_group(&gid).unwrap();
    let out = with_dm_scope(&state, &group, &b1, "One", None, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "Summarize the attached launch notes into three bullets",
                "context": "Launch is next Tuesday",
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(true));

    let turns = turns.lock().unwrap();
    // Exactly one harness turn ran: the DM recipient's.
    assert_eq!(turns.len(), 1, "turns: {turns:?}");
    assert_eq!(turns[0].bot_id.as_deref(), Some(b2.as_str()));
    assert_eq!(turns[0].provider_id.as_deref(), Some("prov-two"));
    assert_eq!(turns[0].model.as_deref(), Some("model-two"));
    // A DM turn is an internal sub-turn: mode stays None (auto).
    assert!(turns[0].mode.is_none(), "turns: {turns:?}");
}

// ---------------------------------------------------------------------------
// DM reply cleaning (research-pack leak): bot-to-bot DM replies and
// 1:1 bot-message replies must be sanitized before persist/return,
// exactly like group replies are at `persist_reply`.
// ---------------------------------------------------------------------------

/// A bot reply polluted with a fenced ```json dump AND a bare JSON
/// dump (both must go), wrapped in normal prose, plus a short inline
/// JSON snippet that must survive.
fn dump_reply() -> String {
    let bare = format!(
        "{{\"query\": \"nghien cuu thi truong\", \"results\": [{}]}}",
        (0..12)
            .map(|i| format!(
                "{{\"title\": \"Result {i}\", \"snippet\": \"{}\" }}",
                "noi dung ".repeat(6)
            ))
            .collect::<Vec<_>>()
            .join(", ")
    );
    assert!(bare.chars().count() >= 300);
    format!(
        "Mình tra được rồi.\n\n```json\n{{\"pack\": \"fenced-dump-marker\"}}\n```\n\n{bare}\n\nKết luận: chọn phương án A nhé. Cấu hình mẫu: {{\"port\": 8080}} là đủ."
    )
}

fn assert_cleaned(text: &str) {
    assert!(text.contains("Mình tra được rồi."), "prose kept: {text}");
    assert!(text.contains("Kết luận: chọn phương án A nhé."), "conclusion kept: {text}");
    assert!(text.contains("{\"port\": 8080}"), "short inline JSON kept: {text}");
    assert!(!text.contains("fenced-dump-marker"), "fenced dump stripped: {text}");
    assert!(!text.contains("\"results\""), "bare dump stripped: {text}");
}

/// Harness double whose every reply is the polluted dump reply.
struct DumpHarness;

impl Harness for DumpHarness {
    fn is_configured(&self) -> bool {
        true
    }

    fn run_turn(&self, _req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        Box::pin(async move {
            Ok(TurnResult {
                reply: dump_reply(),
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

#[tokio::test]
async fn dm_sync_reply_is_sanitized_before_persist_and_return() {
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;

    let (state, b1, _b2, gid) = state_with_group(Arc::new(DumpHarness));
    let group = state.storage.get_bot_group(&gid).unwrap();
    let out = with_dm_scope(&state, &group, &b1, "One", None, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "Summarize the attached launch notes into three bullets",
                "context": "Launch is next Tuesday",
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(true));
    // The reply handed back to the sender bot is cleaned...
    let returned = out["reply"].as_str().unwrap();
    assert_cleaned(returned);
    // ...and the DM row persisted via resolve_bot_dm carries the
    // exact same cleaned text.
    let dms = state.storage.list_bot_dms(&gid);
    assert_eq!(dms.len(), 1);
    assert_eq!(dms[0].status.as_str(), "replied");
    assert_eq!(dms[0].reply.as_deref(), Some(returned));
}

#[tokio::test]
async fn dm_async_reply_is_sanitized_before_persist() {
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;

    let (state, b1, _b2, gid) = state_with_group(Arc::new(DumpHarness));
    let group = state.storage.get_bot_group(&gid).unwrap();
    let out = with_dm_scope(&state, &group, &b1, "One", None, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "Summarize the attached launch notes into three bullets",
                "context": "Launch is next Tuesday",
                "async": true,
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(true));
    let dm_id = out["dm_id"].as_str().unwrap().to_string();

    // The background reply lands in the DM thread already cleaned
    // (async shares the `run_prepared_dm` chokepoint with sync).
    let mut persisted: Option<String> = None;
    for _ in 0..50 {
        let dms = state.storage.list_bot_dms(&gid);
        if let Some(dm) = dms.iter().find(|d| d.id == dm_id) {
            if dm.status.as_str() == "replied" {
                persisted = dm.reply.clone();
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let persisted = persisted.expect("async DM must land as replied");
    assert_cleaned(&persisted);
}

// ---------------------------------------------------------------------------
// Secret-egress — bot-to-bot DM replies must pass the known-secret
// shield at the `run_prepared_dm` chokepoint (sync AND async), exactly
// like group replies at `persist_reply` and channel replies in the
// runner: a known-value hit is withheld (fixed notice persisted in
// the DM record AND returned / coordinated, `secret_egress` audit
// with the store label only, surface `dm_reply`); a clean reply is
// delivered unchanged. Before this fix `run_prepared_dm` applied
// only sanitize/strip helpers — a planted provider key in a DM reply
// persisted and returned raw.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn dm_replies_with_known_secret_are_withheld_sync_and_async() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;
    let _guard = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());

    const SECRET: &str = "sk-DMTESTa1B2c3D4e5F6g7H8i9J0kLmNoPqRsTuVwXyZ1234567890";
    const NOTICE: &str = crate::server::channel_runner::SECRET_WITHHELD_NOTICE;

    // Plant the secret in a fake home and rebuild the global shield.
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("providers.json"),
        format!(r#"{{"providers":{{"openai":{{"api_key":"{SECRET}"}}}}}}"#),
    )
    .unwrap();
    let prev_home = std::env::var("BOOM_HOME").ok();
    unsafe { std::env::set_var("BOOM_HOME", home.path()) };
    crate::security::refresh_shield();
    assert_eq!(
        crate::security::shield().first_hit(SECRET),
        Some(crate::security::StoreClass::ProviderKey),
        "fixture shield must track the planted provider key"
    );
    let audit_path = home.path().join("approval-decisions.jsonl");
    let audit_lines = |path: &std::path::Path| -> usize {
        std::fs::read_to_string(path)
            .map(|t| t.lines().count())
            .unwrap_or(0)
    };

    struct SecretHarness;
    impl Harness for SecretHarness {
        fn is_configured(&self) -> bool {
            true
        }
        fn run_turn(&self, _req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
            Box::pin(async move {
                Ok(TurnResult {
                    reply: format!("Here is the code you asked for: {SECRET} — done."),
                    strategy: "auto".to_string(),
                    errors: Map::new(),
                })
            })
        }
    }

    // (a) Sync DM: the reply returned to the sender bot AND the
    // persisted DM record carry the notice, never the secret; the
    // group coordination marker is clean too.
    let (state, b1, _b2, gid) = state_with_group(Arc::new(SecretHarness));
    let group = state.storage.get_bot_group(&gid).unwrap();
    let out = with_dm_scope(&state, &group, &b1, "One", None, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "Share the access code with me please",
                "context": "Need it for the deploy",
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(true), "DM completes normally: {out}");
    assert_eq!(out["reply"], json!(NOTICE), "sync return: {out}");
    assert!(
        !out.to_string().contains(SECRET),
        "sync DM return leaked the secret: {out}"
    );
    let dms = state.storage.list_bot_dms(&gid);
    assert_eq!(dms.len(), 1);
    assert_eq!(dms[0].status.as_str(), "replied");
    assert_eq!(dms[0].reply.as_deref(), Some(NOTICE));
    let messages = state.storage.list_bot_group_messages(&gid);
    assert!(
        messages.iter().all(|m| !m.text.contains(SECRET)),
        "group coordination marker leaked the secret: {messages:?}"
    );
    assert_eq!(audit_lines(&audit_path), 1);
    let audit = std::fs::read_to_string(&audit_path).unwrap();
    assert!(audit.contains("\"secret_egress\""), "audit: {audit}");
    assert!(audit.contains("\"dm_reply\""), "audit: {audit}");
    assert!(audit.contains("provider_key"), "audit: {audit}");
    assert!(!audit.contains(SECRET), "audit leaked: {audit}");

    // (b) Async DM: the reply that lands in the DM thread is the
    // notice too (async shares the `run_prepared_dm` chokepoint).
    let (state, b1, _b2, gid) = state_with_group(Arc::new(SecretHarness));
    let group = state.storage.get_bot_group(&gid).unwrap();
    let out = with_dm_scope(&state, &group, &b1, "One", None, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "Share the access code with me please",
                "context": "Need it for the deploy",
                "async": true,
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(true));
    let dm_id = out["dm_id"].as_str().unwrap().to_string();
    let mut persisted: Option<String> = None;
    for _ in 0..50 {
        let dms = state.storage.list_bot_dms(&gid);
        if let Some(dm) = dms.iter().find(|d| d.id == dm_id) {
            if dm.status.as_str() == "replied" {
                persisted = dm.reply.clone();
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        persisted.as_deref(),
        Some(NOTICE),
        "async DM record must carry the withheld notice"
    );
    assert_eq!(audit_lines(&audit_path), 2);

    // (c) Clean DM reply: delivered and persisted unchanged, no
    // further audit line.
    struct BenignHarness;
    impl Harness for BenignHarness {
        fn is_configured(&self) -> bool {
            true
        }
        fn run_turn(&self, _req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
            Box::pin(async move {
                Ok(TurnResult {
                    reply: "dinner at 7 works for me".to_string(),
                    strategy: "auto".to_string(),
                    errors: Map::new(),
                })
            })
        }
    }
    let (state, b1, _b2, gid) = state_with_group(Arc::new(BenignHarness));
    let group = state.storage.get_bot_group(&gid).unwrap();
    let out = with_dm_scope(&state, &group, &b1, "One", None, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "Ask about dinner plans tonight",
                "context": "Team dinner",
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["reply"], json!("dinner at 7 works for me"));
    let dms = state.storage.list_bot_dms(&gid);
    assert_eq!(dms[0].reply.as_deref(), Some("dinner at 7 works for me"));
    assert_eq!(audit_lines(&audit_path), 2);

    match prev_home {
        Some(v) => unsafe { std::env::set_var("BOOM_HOME", v) },
        None => unsafe { std::env::remove_var("BOOM_HOME") },
    }
    crate::security::refresh_shield();
}

#[tokio::test]
async fn message_bot_reply_is_sanitized_before_persist_and_return() {
    let state = test_state(Arc::new(DumpHarness));
    let bot = state.storage.create_bot(new_bot("Solo")).unwrap();
    let Json(resp) = message_bot(
        State(state.clone()),
        Path(bot.id.clone()),
        body(&[("text", json!("tra cứu giúp em"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    // The reply returned to the client is cleaned...
    let returned = resp["reply"].as_str().unwrap();
    assert_cleaned(returned);
    // ...and the persisted session history carries the same text.
    let history = state
        .storage
        .list_session_messages(&format!("botmsg_{}", bot.id));
    let assistant = history
        .iter()
        .find(|m| m.role == "assistant")
        .expect("assistant reply persisted");
    assert_eq!(assistant.content, returned);
}

/// Test double for auto-compact: the compaction turn (its session id
/// is `compact_<session>`) answers with a fixed summary; every other
/// turn answers with a fixed reply. Records every prompt received.
struct CompactHarness(Arc<Mutex<Vec<String>>>);

impl Harness for CompactHarness {
    fn is_configured(&self) -> bool {
        true
    }

    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        self.0.lock().unwrap().push(req.prompt.clone());
        let reply = if req.session_id.starts_with("compact_") {
            "SUMMARY-TEXT".to_string()
        } else {
            "bot reply".to_string()
        };
        Box::pin(async move {
            Ok(TurnResult {
                reply,
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

#[tokio::test]
async fn bot_message_auto_compacts_long_history_before_injection() {
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let state = test_state(Arc::new(CompactHarness(prompts.clone())));
    let bot = state.storage.create_bot(new_bot("Long")).unwrap();
    let session_id = format!("botmsg_{}", bot.id);
    // Seed a stored history past the auto-compact budget: 12 turn
    // messages × 9000 chars ≈ 27k estimated tokens (> 24k threshold).
    for i in 0..12 {
        let role = if i % 2 == 0 { "user" } else { "assistant" };
        state
            .storage
            .append_session_message(&session_id, role, &"x".repeat(9000));
    }
    let seeded = state.storage.list_session_messages(&session_id);
    let newest_before = seeded.last().unwrap().id;

    let Json(resp) = message_bot(
        State(state.clone()),
        Path(bot.id.clone()),
        body(&[("text", json!("tiếp tục nào"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true), "resp: {resp}");

    // Three turns ran: the summarizer, the post-compact memory
    // extractor (its "bot reply" parses to zero facts, so nothing is
    // stored), then the bot's own turn — and the bot's prompt carries
    // the injected summary, proving the compaction happened BEFORE
    // history injection.
    {
        let prompts = prompts.lock().unwrap();
        assert_eq!(prompts.len(), 3, "prompts: {prompts:?}");
        assert!(
            prompts[0].contains("Summarize the following conversation"),
            "first turn must be the summarizer: {}",
            prompts[0]
        );
        assert!(
            prompts[1].contains("Extract durable facts"),
            "second turn must be the memory extractor: {}",
            prompts[1]
        );
        assert!(
            prompts[2].contains("[Conversation summary]"),
            "bot turn must inject the summary: {}",
            prompts[2]
        );
        assert!(prompts[2].contains("SUMMARY-TEXT"));
    }

    // Stored history is now: the summary, this user message, the reply.
    let after = state.storage.list_session_messages(&session_id);
    assert_eq!(after.len(), 3, "history after compaction + turn: {after:?}");
    assert_eq!(after[0].role, "system");
    assert!(after[0].content.starts_with("[Conversation summary]"));
    assert!(after[0].content.contains("SUMMARY-TEXT"));
    assert_eq!(after[1].role, "user");
    assert_eq!(after[2].role, "assistant");
    // The watermark covers exactly what the compaction replaced.
    assert_eq!(
        state.storage.compact_watermark(&session_id),
        Some(newest_before)
    );

    // A follow-up turn must NOT compact again (watermark + the
    // shrunken history both say not due).
    let Json(resp2) = message_bot(
        State(state.clone()),
        Path(bot.id.clone()),
        body(&[("text", json!("ngắn thôi"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp2["ok"], json!(true), "resp: {resp2}");
    let prompts = prompts.lock().unwrap();
    assert_eq!(
        prompts.len(),
        4,
        "no second summarizer/extractor turn: {prompts:?}"
    );
    assert_eq!(
        prompts
            .iter()
            .filter(|p| p.contains("Summarize the following conversation"))
            .count(),
        1
    );
}

// ---------------------------------------------------------------------------
// Persisted turn trace (persist-design §3.2/§3.4, persist-routes slice):
// accumulator unit tests + route-level persistence on MemoryStorage.
// ---------------------------------------------------------------------------

fn phase(name: &str, detail: &str) -> TurnPhase {
    TurnPhase::with_detail(name, detail)
}

#[test]
fn trace_plan_last_snapshot_wins_and_malformed_keeps_previous() {
    let mut t = BotTurnTrace::default();
    t.absorb(&phase("plan", r#"[{"text":"first","status":"pending"}]"#));
    t.absorb(&phase("plan", "not json"));
    // Malformed payload keeps the previous snapshot (frontend parity).
    let mid = t.clone().finish();
    assert_eq!(
        mid.plan,
        vec![GroupPlanStep { text: "first".to_string(), status: "pending".to_string(), error: None }]
    );
    t.absorb(&phase(
        "plan",
        r#"[{"text":"second","status":"done"},{"text":"third","status":"blocked"}]"#,
    ));
    let meta = t.finish();
    assert_eq!(meta.plan.len(), 2);
    assert_eq!(meta.plan[0].text, "second");
    assert_eq!(meta.plan[0].status, "done");
    assert_eq!(meta.plan[1].text, "third");
    assert_eq!(meta.plan[1].status, "blocked");
    assert!(!meta.synthesis);
    assert!(meta.dm_id.is_none());
}

#[test]
fn trace_thought_keeps_tail_1500_chars() {
    let mut t = BotTurnTrace::default();
    t.absorb(&phase("reasoning_token", &"a".repeat(1490)));
    t.absorb(&phase("reasoning_token", &"b".repeat(20)));
    // Total 1510 chars: the first 10 'a's fall off the tail.
    let meta = t.finish();
    let thought = meta.thought.expect("thought persisted");
    assert_eq!(thought.chars().count(), 1500);
    assert_eq!(thought, format!("{}{}", "a".repeat(1480), "b".repeat(20)));

    // Char-counted (not byte-counted): multi-byte chars are never split.
    let mut t2 = BotTurnTrace::default();
    t2.absorb(&phase("reasoning_token", &"é".repeat(1600)));
    let thought2 = t2.finish().thought.expect("thought persisted");
    assert_eq!(thought2.chars().count(), 1500);
    assert!(thought2.chars().all(|c| c == 'é'));
}

#[test]
fn trace_narration_only_sealed_segments_and_dangling_segment_dropped() {
    let mut t = BotTurnTrace::default();
    t.absorb(&phase("token", "  intro words "));
    t.absorb(&TurnPhase::new("segment_end"));
    t.absorb(&phase("token", "second segment"));
    t.absorb(&TurnPhase::new("segment_end"));
    // Empty seal adds nothing.
    t.absorb(&TurnPhase::new("segment_end"));
    // Dangling final segment = the final answer itself, NOT narration.
    t.absorb(&phase("token", "the final answer"));
    // Irrelevant phases are ignored.
    t.absorb(&phase("tool_call", "search_web"));
    let meta = t.finish();
    assert_eq!(
        meta.narration.as_deref(),
        Some("intro words\n\nsecond segment")
    );
}

#[test]
fn trace_narration_capped_at_8000_chars_head_kept() {
    let mut t = BotTurnTrace::default();
    for i in 0..20 {
        t.absorb(&phase("token", &format!("seg{i:02}-{}", "x".repeat(500))));
        t.absorb(&TurnPhase::new("segment_end"));
    }
    let meta = t.finish();
    let narration = meta.narration.expect("narration persisted");
    assert_eq!(narration.chars().count(), 8000);
    assert!(narration.starts_with("seg00-"), "head kept: {narration:.40}");
}

#[test]
fn trace_empty_turn_finishes_to_empty_meta() {
    let meta = BotTurnTrace::default().finish();
    assert!(meta.is_empty());
    assert_eq!(serde_json::to_value(&meta).unwrap(), json!({}));
}

#[test]
fn trace_merge_chief_rules() {
    // Triage trace: plan P1, thought T1, narration N1 (+ dangling segment).
    let mut triage = BotTurnTrace::default();
    triage.absorb(&phase("plan", r#"[{"text":"coordinate","status":"in_progress"}]"#));
    triage.absorb(&phase("reasoning_token", "triage-thought "));
    triage.absorb(&phase("token", "triage narration"));
    triage.absorb(&TurnPhase::new("segment_end"));
    triage.absorb(&phase("token", "triage visible answer"));
    // Synthesis trace with NO plan: triage plan survives the merge.
    let mut synth = BotTurnTrace::default();
    synth.absorb(&phase("reasoning_token", "synth-thought"));
    synth.absorb(&phase("token", "synth narration"));
    synth.absorb(&TurnPhase::new("segment_end"));
    synth.absorb(&phase("token", "final consolidated answer"));
    triage.merge(synth);
    let meta = triage.finish();
    assert_eq!(meta.plan.len(), 1);
    assert_eq!(meta.plan[0].text, "coordinate");
    assert_eq!(meta.thought.as_deref(), Some("triage-thought synth-thought"));
    assert_eq!(
        meta.narration.as_deref(),
        Some("triage narration\n\nsynth narration")
    );

    // A later non-empty plan wins; thought concatenates in order and
    // is re-tailed to 1500.
    let mut a = BotTurnTrace::default();
    a.absorb(&phase("plan", r#"[{"text":"old","status":"pending"}]"#));
    a.absorb(&phase("reasoning_token", &"a".repeat(1400)));
    let mut b = BotTurnTrace::default();
    b.absorb(&phase("plan", r#"[{"text":"new","status":"done"}]"#));
    b.absorb(&phase("reasoning_token", &"b".repeat(200)));
    a.merge(b);
    let meta = a.finish();
    assert_eq!(meta.plan[0].text, "new");
    let thought = meta.thought.expect("thought");
    assert_eq!(thought.chars().count(), 1500);
    assert!(thought.ends_with(&"b".repeat(200)));
}

/// Harness double that emits real `TurnPhase`s through the turn's
/// progress channel exactly like the production wiring does (plan /
/// reasoning_token / token / segment_end), scripted by prompt shape.
struct TraceHarness;

fn emit(req: &TurnRequest, name: &str, detail: &str) {
    if let Some(tx) = &req.progress {
        let _ = tx.send(TurnPhase::with_detail(name, detail));
    }
}
fn emit_bare(req: &TurnRequest, name: &str) {
    if let Some(tx) = &req.progress {
        let _ = tx.send(TurnPhase::new(name));
    }
}

impl Harness for TraceHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        let reply = if req.prompt.contains("Triage this now") {
            if req.prompt.contains("please delegate") {
                emit(&req, "plan", r#"[{"text":"coordinate","status":"in_progress"}]"#);
                emit(&req, "reasoning_token", "triage-thought ");
                emit(&req, "token", "triage narration");
                emit_bare(&req, "segment_end");
                emit(&req, "token", "Routing this now.");
                "Routing this now.\n[HANDOFF:@Two] do the task".to_string()
            } else {
                emit(&req, "plan", r#"[{"text":"answer directly","status":"done"}]"#);
                emit(&req, "reasoning_token", "solo-thought");
                emit(&req, "token", "chief pre-tool note");
                emit_bare(&req, "segment_end");
                emit(&req, "token", "chief direct answer");
                "chief direct answer".to_string()
            }
        } else if req.prompt.contains("consolidated final answer") {
            // No plan in the synthesis turn: the triage plan must survive.
            emit(&req, "reasoning_token", "synth-thought");
            emit(&req, "token", "synth narration");
            emit_bare(&req, "segment_end");
            emit(&req, "token", "Final: done.");
            "Final: done.".to_string()
        } else if req.prompt.contains("via chief delegation") {
            emit(&req, "plan", r#"[{"text":"specialist step","status":"done"}]"#);
            emit(&req, "reasoning_token", "specialist-thought");
            emit(&req, "token", "specialist narration");
            emit_bare(&req, "segment_end");
            emit(&req, "token", "specialist reply");
            "specialist reply".to_string()
        } else {
            // Fan-out / mention turn.
            emit(&req, "plan", r#"[{"text":"draft","status":"pending"}]"#);
            emit(&req, "plan", r#"[{"text":"final step","status":"in_progress"}]"#);
            emit(&req, "reasoning_token", "fanout-thought");
            emit(&req, "token", "fanout narration");
            emit_bare(&req, "segment_end");
            emit(&req, "token", "fanout reply");
            "fanout reply".to_string()
        };
        Box::pin(async move {
            Ok(TurnResult {
                reply,
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

#[tokio::test]
async fn group_bot_reply_persists_trace_on_plain_json_path() {
    // Plain JSON (progress: None at the dispatch level): capture must
    // still work — run_group_bot_turn always builds its phase channel.
    let (state, b1, b2, gid) = state_with_group(Arc::new(TraceHarness));
    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("hello")), ("from_bot_id", json!(b1))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    let messages = state.storage.list_bot_group_messages(&gid);
    assert_eq!(messages.len(), 2);
    // Incoming (bot-sent) message: permanently empty meta (§3.4 #1/#2 source).
    assert!(messages[0].meta().is_empty());
    // Bot reply carries the turn's real trace.
    let reply = &messages[1];
    assert_eq!(reply.bot_id, b2);
    assert_eq!(reply.plan.len(), 1, "last plan snapshot wins: {reply:?}");
    assert_eq!(reply.plan[0].text, "final step");
    assert_eq!(reply.plan[0].status, "in_progress");
    // Phase 2 fix (root cause 4): the raw reasoning tail is NEVER
    // persisted on a sealed group message, even though the turn's
    // trace captured it ("fanout-thought" was emitted). Plan and
    // narration still persist.
    assert!(reply.thought.is_none(), "thought must not persist: {reply:?}");
    assert_eq!(reply.narration.as_deref(), Some("fanout narration"));
    assert!(!reply.synthesis);
    assert!(reply.dm_id.is_none());
    // And GET detail exposes the flat fields in JSON.
    let Json(detail) = get_bot_group(State(state.clone()), Path(gid.clone()))
        .await
        .unwrap();
    let msgs = detail["messages"].as_array().unwrap();
    assert_eq!(msgs[1]["plan"][0]["text"], json!("final step"));
    assert!(
        msgs[1].get("thought").is_none(),
        "sealed message JSON must carry no thought: {msgs:?}"
    );
    assert_eq!(msgs[1]["narration"], json!("fanout narration"));
    assert!(msgs[1].get("synthesis").is_none(), "false must be omitted: {msgs:?}");
    assert!(msgs[0].get("plan").is_none(), "trace-free stays byte-identical: {msgs:?}");
}

#[tokio::test]
async fn chief_synthesis_persists_merged_trace_with_synthesis_flag() {
    let (state, _b1, _b2, gid) = state_with_group(Arc::new(TraceHarness));
    let resp = post_msg(&state, &gid, body(&[("text", json!("please delegate this"))]))
        .await
        .unwrap();
    assert_eq!(resp["delegated"], json!(true));
    assert_eq!(resp["chief_reply"], json!("Final: done."));
    let messages = state.storage.list_bot_group_messages(&gid);
    assert_eq!(messages.len(), 3, "user + specialist + chief: {messages:?}");
    // Specialist reply: its own trace, not synthesis. Thought is
    // captured in the trace but never persisted (root cause 4).
    let spec = &messages[1];
    assert!(spec.thought.is_none(), "thought must not persist: {spec:?}");
    assert_eq!(spec.narration.as_deref(), Some("specialist narration"));
    assert!(!spec.synthesis);
    // Chief final: merge(triage, synthesis), synthesis = true.
    let chief = &messages[2];
    assert!(chief.synthesis, "chief synthesis flag: {chief:?}");
    assert_eq!(chief.plan.len(), 1);
    assert_eq!(chief.plan[0].text, "coordinate", "triage plan survives (synth had none)");
    assert!(chief.thought.is_none(), "thought must not persist: {chief:?}");
    assert_eq!(
        chief.narration.as_deref(),
        Some("triage narration\n\nsynth narration")
    );
}

#[tokio::test]
async fn chief_direct_answer_persists_triage_trace_without_synthesis() {
    let (state, _b1, _b2, gid) = state_with_group(Arc::new(TraceHarness));
    let resp = post_msg(&state, &gid, body(&[("text", json!("just answer"))]))
        .await
        .unwrap();
    assert_eq!(resp["delegated"], json!(false));
    let messages = state.storage.list_bot_group_messages(&gid);
    assert_eq!(messages.len(), 2);
    let chief = &messages[1];
    assert!(!chief.synthesis);
    assert_eq!(chief.plan[0].text, "answer directly");
    assert!(chief.thought.is_none(), "thought must not persist: {chief:?}");
    assert_eq!(chief.narration.as_deref(), Some("chief pre-tool note"));
}

#[tokio::test]
async fn dm_marker_message_persists_dm_id_and_keeps_text_marker() {
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;

    let (state, b1, _b2, gid) = state_with_group(Arc::new(EchoHarness));
    let group = state.storage.get_bot_group(&gid).unwrap();
    let out = with_dm_scope(&state, &group, &b1, "One", None, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "Summarize the attached launch notes into three bullets",
                "context": "Launch is next Tuesday",
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(true));
    let dms = state.storage.list_bot_dms(&gid);
    assert_eq!(dms.len(), 1);
    let dm_id = dms[0].id.clone();
    let messages = state.storage.list_bot_group_messages(&gid);
    let marker = messages
        .iter()
        .find(|m| m.bot_id == DM_TRANSCRIPT_MARKER)
        .expect("DM transcript marker persisted");
    assert_eq!(marker.dm_id.as_deref(), Some(dm_id.as_str()));
    assert!(
        marker.text.starts_with(&format!("[dm:{dm_id}]")),
        "text marker kept as fallback: {}",
        marker.text
    );
    assert!(marker.plan.is_empty() && !marker.synthesis);
}

// -- last_message preview (preview-design §2/§7): the field flows through
// the BotGroup struct, so both GET handlers carry it with 0 route code --

#[tokio::test]
async fn list_and_detail_carry_last_message_with_exact_shape() {
    let (state, b1, _b2, gid) = state_with_group(Arc::new(NoHarness));
    state
        .storage
        .add_bot_group_message(&gid, "", "user", "hi team", &GroupMessageMeta::default())
        .unwrap();
    let last = state
        .storage
        .add_bot_group_message(&gid, &b1, "One", "latest reply", &GroupMessageMeta::default())
        .unwrap();

    // GET list (runs on MemoryStorage): groups[0].last_message is the
    // exact object shape the frontend parses, created_at a NUMBER
    // (epoch seconds).
    let Json(list) = list_bot_groups(State(state.clone())).await;
    assert_eq!(list["count"], json!(1));
    let groups = list["groups"].as_array().unwrap();
    let g = groups.iter().find(|g| g["id"] == json!(gid)).expect("group in list");
    let lm = &g["last_message"];
    assert!(lm.is_object(), "last_message must be an object: {lm}");
    assert_eq!(lm["id"], json!(last.id));
    assert_eq!(lm["bot_id"], json!(b1));
    assert_eq!(lm["bot_name"], json!("One"));
    assert_eq!(lm["text"], json!("latest reply"));
    assert!(
        lm["created_at"].is_number(),
        "created_at must be a JSON number (epoch seconds): {}",
        lm["created_at"]
    );
    assert_eq!(lm["created_at"], json!(last.created_at));

    // GET detail carries the same field on the embedded group object.
    let Json(detail) = get_bot_group(State(state.clone()), Path(gid.clone()))
        .await
        .unwrap();
    let dlm = &detail["group"]["last_message"];
    assert_eq!(dlm["id"], json!(last.id));
    assert_eq!(dlm["text"], json!("latest reply"));
    assert!(dlm["created_at"].is_number());
    assert_eq!(dlm["created_at"], json!(last.created_at));
}

#[tokio::test]
async fn list_and_detail_empty_group_last_message_is_null() {
    let (state, _b1, _b2, gid) = state_with_group(Arc::new(NoHarness));

    // The key is present and explicitly null (not absent) on both GETs,
    // so the frontend never falls back to a full-history fetch.
    let Json(list) = list_bot_groups(State(state.clone())).await;
    let g = &list["groups"][0];
    assert_eq!(g["id"], json!(gid));
    assert!(
        g.as_object().unwrap().contains_key("last_message"),
        "last_message key must be present: {g}"
    );
    assert_eq!(g["last_message"], Value::Null);

    let Json(detail) = get_bot_group(State(state), Path(gid)).await.unwrap();
    assert!(detail["group"]
        .as_object()
        .unwrap()
        .contains_key("last_message"));
    assert_eq!(detail["group"]["last_message"], Value::Null);
}

// ---------------------------------------------------------------------------
// A2-S2 fixes: DM factory scope (A2-W3-01), handoff dedupe/cap
// (A2-W3-05), per-bot failure isolation (A2-W3-06)
// ---------------------------------------------------------------------------

fn named_group_state(
    harness: Arc<dyn Harness>,
    names: &[&str],
) -> (AppState, Vec<String>, String) {
    let state = test_state(harness);
    let mut ids = Vec::new();
    for n in names {
        let b = state.storage.create_bot(new_bot(n)).unwrap();
        ids.push(b.id);
    }
    let g = state
        .storage
        .create_bot_group("Team", ids.clone())
        .unwrap();
    (state, ids, g.id)
}

fn count_turn(counts: &Arc<Mutex<std::collections::HashMap<String, usize>>>, req: &TurnRequest) {
    let id = req.bot_id.clone().unwrap_or_default();
    *counts.lock().unwrap().entry(id).or_insert(0) += 1;
}

fn turn_count(
    counts: &Arc<Mutex<std::collections::HashMap<String, usize>>>,
    bot_id: &str,
) -> usize {
    counts.lock().unwrap().get(bot_id).copied().unwrap_or(0)
}

// --- FIX 1: sync DM recipient runs under the recipient's factory scope ---

struct IdentityProbeHarness {
    observed: Arc<Mutex<Vec<String>>>,
    fact_path: Arc<std::path::PathBuf>,
}

impl Harness for IdentityProbeHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(&self, _req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        // Same expression tools/memory.rs::current_bot_id uses.
        let observed_id = crate::groups::bot_factory::BOT_FACTORY_CONTEXT
            .try_with(|ctx| ctx.requester_bot_id.clone())
            .unwrap_or_else(|_| "<none>".to_string());
        self.observed.lock().unwrap().push(observed_id.clone());
        // Simulate a remember_fact write keyed by the observed identity.
        let _ = crate::tools::memory::add_fact_at(
            self.fact_path.as_path(),
            &observed_id,
            "recipient remembers this fact",
        );
        Box::pin(async move {
            Ok(TurnResult {
                reply: "recipient reply".to_string(),
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

#[tokio::test]
async fn dm_sync_recipient_turn_runs_under_recipient_factory_scope() {
    let dir = tempfile::tempdir().unwrap();
    let fact_path = Arc::new(dir.path().join("facts.json"));
    let observed = Arc::new(Mutex::new(Vec::new()));
    let (state, ids, gid) = named_group_state(
        Arc::new(IdentityProbeHarness {
            observed: observed.clone(),
            fact_path: fact_path.clone(),
        }),
        &["Sender", "Recipient"],
    );
    let sender_id = ids[0].clone();
    let recipient_id = ids[1].clone();
    let group = state.storage.get_bot_group(&gid).unwrap();
    let result = with_dm_scope(&state, &group, &sender_id, "Sender", None, async {
        let ctx = crate::groups::dm::DM_CONTEXT
            .try_with(|c| c.clone())
            .expect("DM_CONTEXT must be set inside with_dm_scope");
        ctx.executor
            .send_dm(
                &ctx,
                "Recipient",
                "Summarize the launch notes into three bullets",
                "",
            )
            .await
    })
    .await;
    // (1) send_dm returns Ok.
    assert!(result.is_ok(), "send_dm must succeed: {result:?}");
    // (2) The identity recorded during the recipient's turn is the
    // RECIPIENT's id, not the sender's.
    {
        let observed = observed.lock().unwrap();
        assert_eq!(observed.len(), 1, "observed: {observed:?}");
        assert_eq!(observed[0], recipient_id, "observed: {observed:?}");
        assert_ne!(observed[0], sender_id);
    }
    // (3) The fact landed under the recipient, none under the sender.
    let recip_facts = crate::tools::memory::facts_at(fact_path.as_path(), &recipient_id);
    assert_eq!(recip_facts.len(), 1, "recipient facts: {recip_facts:?}");
    assert_eq!(recip_facts[0].text, "recipient remembers this fact");
    assert!(
        crate::tools::memory::facts_at(fact_path.as_path(), &sender_id).is_empty(),
        "no fact may be written under the sender's id"
    );
}

// --- FIX 2a: fan-out handoff dedupe ---

struct FanoutDedupeHarness {
    counts: Arc<Mutex<std::collections::HashMap<String, usize>>>,
}

impl Harness for FanoutDedupeHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        count_turn(&self.counts, &req);
        let sys = req.system_prompt.clone().unwrap_or_default();
        let reply = if sys.contains("You are Alpha.") {
            "alpha done\n[HANDOFF:@Beta] handle the beta subtask please".to_string()
        } else if sys.contains("You are Beta.") {
            "beta done".to_string()
        } else {
            "other done".to_string()
        };
        Box::pin(async move {
            Ok(TurnResult {
                reply,
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

#[tokio::test]
async fn fanout_handoff_dedupes_later_main_loop_member() {
    let counts = Arc::new(Mutex::new(std::collections::HashMap::new()));
    let (state, ids, gid) = named_group_state(
        Arc::new(FanoutDedupeHarness {
            counts: counts.clone(),
        }),
        &["Sender", "Alpha", "Beta"],
    );
    let (sender_id, beta_id) = (ids[0].clone(), ids[2].clone());
    let resp = post_msg(
        &state,
        &gid,
        body(&[
            ("text", json!("hello team")),
            ("from_bot_id", json!(sender_id)),
        ]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    // Beta ran exactly once (as Alpha's handoff), not again in the main loop.
    assert_eq!(turn_count(&counts, &beta_id), 1, "counts: {:?}", counts.lock().unwrap());
    let replies = resp["replies"].as_array().unwrap();
    assert_eq!(
        replies.iter().filter(|r| r["bot_id"] == json!(beta_id)).count(),
        1,
        "exactly one reply entry for Beta: {replies:?}"
    );
    let persisted_beta = state
        .storage
        .list_bot_group_messages(&gid)
        .into_iter()
        .filter(|m| m.bot_id == beta_id)
        .count();
    assert_eq!(persisted_beta, 1, "exactly one persisted message from Beta");
}

// --- FIX 2b: mention handoff dedupe ---

struct MentionDedupeHarness {
    counts: Arc<Mutex<std::collections::HashMap<String, usize>>>,
}

impl Harness for MentionDedupeHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        count_turn(&self.counts, &req);
        let sys = req.system_prompt.clone().unwrap_or_default();
        let reply = if sys.contains("You are Alpha.") {
            "alpha done\n[HANDOFF:@Gamma] handle the gamma subtask please".to_string()
        } else if sys.contains("You are Beta.") {
            "beta done\n[HANDOFF:@Gamma] handle the gamma subtask please".to_string()
        } else if sys.contains("You are Gamma.") {
            "gamma done".to_string()
        } else {
            "other done".to_string()
        };
        Box::pin(async move {
            Ok(TurnResult {
                reply,
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

#[tokio::test]
async fn mention_handoff_dedupes_shared_target() {
    let counts = Arc::new(Mutex::new(std::collections::HashMap::new()));
    let (state, ids, gid) = named_group_state(
        Arc::new(MentionDedupeHarness {
            counts: counts.clone(),
        }),
        &["Alpha", "Beta", "Gamma"],
    );
    let gamma_id = ids[2].clone();
    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("@Alpha @Beta please look at this"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(
        turn_count(&counts, &gamma_id),
        1,
        "Gamma must be invoked once despite two handoffs: {:?}",
        counts.lock().unwrap()
    );
}

// --- FIX 3a: fan-out failure isolation ---

struct FanoutFailHarness;

impl Harness for FanoutFailHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        let sys = req.system_prompt.clone().unwrap_or_default();
        Box::pin(async move {
            if sys.contains("You are Two.") {
                Err(TurnError::Failed("provider exploded for Two".to_string()))
            } else if sys.contains("You are Three.") {
                Ok(TurnResult {
                    reply: "three reply ok".to_string(),
                    strategy: "auto".to_string(),
                    errors: Map::new(),
                })
            } else {
                Ok(TurnResult {
                    reply: "reply ok".to_string(),
                    strategy: "auto".to_string(),
                    errors: Map::new(),
                })
            }
        })
    }
}

#[tokio::test]
async fn fanout_failure_isolates_failed_bot() {
    let (state, ids, gid) = named_group_state(Arc::new(FanoutFailHarness), &["One", "Two", "Three"]);
    let (one_id, two_id, three_id) = (ids[0].clone(), ids[1].clone(), ids[2].clone());
    let resp = post_msg(
        &state,
        &gid,
        body(&[
            ("text", json!("hello team")),
            ("from_bot_id", json!(one_id)),
        ]),
    )
    .await
    .expect("dispatch must succeed despite Two failing");
    assert_eq!(resp["ok"], json!(true));
    let replies = resp["replies"].as_array().unwrap();
    let three_entry = replies
        .iter()
        .find(|r| r["bot_id"] == json!(three_id))
        .expect("Three's reply entry");
    assert_eq!(three_entry["reply"], json!("three reply ok"));
    let two_entry = replies
        .iter()
        .find(|r| r["bot_id"] == json!(two_id))
        .expect("Two's failed entry");
    assert_eq!(two_entry["failed"], json!(true));
    assert!(
        !two_entry["error"].as_str().unwrap_or("").is_empty(),
        "failed entry must carry a non-empty error: {two_entry}"
    );
    let messages = state.storage.list_bot_group_messages(&gid);
    assert!(
        messages.iter().any(|m| m.bot_id == three_id && m.text.contains("three reply ok")),
        "Three's reply must be persisted: {messages:?}"
    );
    assert!(
        !messages.iter().any(|m| m.bot_id == two_id),
        "no reply from Two may be persisted: {messages:?}"
    );
}

// --- FIX 3b: chief specialist failure isolation + synthesis honesty ---

struct ChiefFailHarness {
    synth_prompts: Arc<Mutex<Vec<String>>>,
}

impl Harness for ChiefFailHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        let sys = req.system_prompt.clone().unwrap_or_default();
        if req.prompt.contains("consolidated final answer") {
            self.synth_prompts.lock().unwrap().push(req.prompt.clone());
        }
        Box::pin(async move {
            if req.prompt.contains("Triage this now") {
                Ok(TurnResult {
                    reply: "Delegating now.\n[HANDOFF:@Two] do the two part\n[HANDOFF:@Three] do the three part"
                        .to_string(),
                    strategy: "auto".to_string(),
                    errors: Map::new(),
                })
            } else if req.prompt.contains("consolidated final answer") {
                Ok(TurnResult {
                    reply: "Final synthesis answer.".to_string(),
                    strategy: "auto".to_string(),
                    errors: Map::new(),
                })
            } else if sys.contains("You are Two.") {
                Err(TurnError::Failed("provider exploded for Two".to_string()))
            } else {
                Ok(TurnResult {
                    reply: "three result ok".to_string(),
                    strategy: "auto".to_string(),
                    errors: Map::new(),
                })
            }
        })
    }
}

#[tokio::test]
async fn chief_specialist_failure_isolated_and_synthesis_notes_it() {
    let synth_prompts = Arc::new(Mutex::new(Vec::new()));
    let (state, ids, gid) = named_group_state(
        Arc::new(ChiefFailHarness {
            synth_prompts: synth_prompts.clone(),
        }),
        &["One", "Two", "Three"],
    );
    let two_id = ids[1].clone();
    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("please do both parts"))]),
    )
    .await
    .expect("chief dispatch must succeed despite Two failing");
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(resp["chief_reply"], json!("Final synthesis answer."));
    let replies = resp["replies"].as_array().unwrap();
    let two_entry = replies
        .iter()
        .find(|r| r["bot_id"] == json!(two_id))
        .expect("failed entry for Two");
    assert_eq!(two_entry["failed"], json!(true));
    let prompts = synth_prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1, "synthesis prompts: {prompts:?}");
    assert!(
        prompts[0].contains("failed to reply"),
        "synthesis prompt must contain the failure note for Two: {}",
        prompts[0]
    );
}

// --- A4-H3: persist_reply returns the persisted row's identity ---------

#[test]
fn persist_reply_json_carries_persisted_id_reply_to_and_created_at() {
    let (state, ids, gid) =
        named_group_state(Arc::new(EchoHarness), &["Alpha", "Beta"]);
    let bot = state.storage.get_bot(&ids[0]).unwrap();
    let mut meta = GroupMessageMeta::default();
    meta.reply_to_id = Some("msg-parent".to_string());
    let out = persist_reply(&state, &gid, &bot, "hello team", meta).unwrap();

    // The reply JSON must identify the persisted row (A4-H3): clients
    // address this message for reactions/threading without refetching.
    let id = out
        .get("id")
        .and_then(|v| v.as_str())
        .expect("reply JSON must carry the persisted message id");
    assert!(!id.is_empty(), "persisted id must not be empty");
    assert_eq!(
        out.get("reply_to_id").and_then(|v| v.as_str()),
        Some("msg-parent"),
        "reply JSON must carry the stamped reply_to_id"
    );
    let created_at = out
        .get("created_at")
        .and_then(|v| v.as_i64())
        .expect("reply JSON must carry created_at");
    assert!(created_at > 0, "created_at must be epoch seconds");

    // …and the identity must match the row actually persisted.
    let messages = state.storage.list_bot_group_messages(&gid);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].id, id);
    assert_eq!(messages[0].created_at, created_at);
    assert_eq!(messages[0].reply_to_id.as_deref(), Some("msg-parent"));
    assert_eq!(messages[0].text, "hello team");
}

// ---------------------------------------------------------------------------
// Secret-egress GĐ1 (audit F2) — GROUP replies pass the known-secret
// shield at `persist_reply` (the funnel every group reply exit shares),
// with the channel semantics of audit E1: a known-value hit is
// withheld (fixed notice persisted AND returned, `secret_egress`
// audit with the store label only) and the dispatch completes
// normally; a clean reply is delivered unchanged. Before this fix a
// bot's group reply delivered a planted channel token verbatim.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn group_replies_with_known_secret_are_withheld_everywhere() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _guard = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());

    const SECRET: &str = "sk-GROUPF2TESTb2C3d4E5f6G7h8I9j0K1lMnOpQrStUvWxYz123456";
    const NOTICE: &str = crate::server::channel_runner::SECRET_WITHHELD_NOTICE;

    // Plant the secret in a fake home and rebuild the global shield.
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("providers.json"),
        format!(r#"{{"providers":{{"openai":{{"api_key":"{SECRET}"}}}}}}"#),
    )
    .unwrap();
    let prev_home = std::env::var("BOOM_HOME").ok();
    std::env::set_var("BOOM_HOME", home.path());
    crate::security::refresh_shield();
    assert_eq!(
        crate::security::shield().first_hit(SECRET),
        Some(crate::security::StoreClass::ProviderKey),
        "fixture shield must track the planted provider key"
    );
    let audit_path = home.path().join("approval-decisions.jsonl");
    let audit_lines = |path: &std::path::Path| -> usize {
        std::fs::read_to_string(path)
            .map(|t| t.lines().count())
            .unwrap_or(0)
    };

    // Harness that answers every turn with the same fixed text.
    struct FixedHarness(String);
    impl Harness for FixedHarness {
        fn is_configured(&self) -> bool {
            true
        }
        fn run_turn(&self, _req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
            let reply = self.0.clone();
            Box::pin(async move {
                Ok(TurnResult {
                    reply,
                    strategy: "auto".to_string(),
                    errors: Map::new(),
                })
            })
        }
    }
    let secret_reply = format!("Hey everyone, here is that access code: {SECRET} — enjoy!");

    // (a) Mention flow: the mentioned bot's reply is withheld.
    let (state, _b1, b2, gid) = state_with_group(Arc::new(FixedHarness(secret_reply.clone())));
    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("@Two please share the code"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true), "turn completes normally: {resp}");
    let replies = resp["replies"].as_array().unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["reply"], json!(NOTICE));
    assert!(
        !resp.to_string().contains(SECRET),
        "response leaked the secret: {resp}"
    );
    let messages = state.storage.list_bot_group_messages(&gid);
    assert!(
        messages.iter().all(|m| !m.text.contains(SECRET)),
        "stored message leaked the secret: {messages:?}"
    );
    assert_eq!(messages.last().unwrap().text, NOTICE);
    // Audit: exactly one event, label only, group surface + session.
    assert_eq!(audit_lines(&audit_path), 1);
    let audit = std::fs::read_to_string(&audit_path).unwrap();
    assert!(audit.contains("\"secret_egress\""), "audit: {audit}");
    assert!(audit.contains("\"group_reply\""), "audit: {audit}");
    assert!(audit.contains("provider_key"), "audit: {audit}");
    assert!(
        audit.contains(&format!("botmsg_{gid}_{b2}")),
        "audit must name the replying bot's group session: {audit}"
    );
    assert!(!audit.contains(SECRET), "audit leaked: {audit}");

    // (b) Chief flow, direct answer: `chief_reply` in the payload is
    // the withheld notice too (not just the persisted row).
    let (state, _b1, _b2, gid) = state_with_group(Arc::new(FixedHarness(secret_reply.clone())));
    let resp = post_msg(&state, &gid, body(&[("text", json!("hello team"))]))
        .await
        .unwrap();
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(resp["delegated"], json!(false));
    assert_eq!(resp["chief_reply"], json!(NOTICE));
    assert!(
        !resp.to_string().contains(SECRET),
        "chief payload leaked the secret: {resp}"
    );
    let messages = state.storage.list_bot_group_messages(&gid);
    assert!(messages.iter().all(|m| !m.text.contains(SECRET)));
    assert_eq!(messages.last().unwrap().text, NOTICE);
    assert_eq!(audit_lines(&audit_path), 2);

    // (c) Fan-out flow (a member bot spoke): the other member's reply
    // is withheld the same way.
    let (state, b1, _b2, gid) = state_with_group(Arc::new(FixedHarness(secret_reply.clone())));
    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("hi all")), ("from_bot_id", json!(b1))]),
    )
    .await
    .unwrap();
    let replies = resp["replies"].as_array().unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["reply"], json!(NOTICE));
    let messages = state.storage.list_bot_group_messages(&gid);
    assert!(messages.iter().all(|m| !m.text.contains(SECRET)));
    assert_eq!(audit_lines(&audit_path), 3);

    // (d) Delegation: a SPECIALIST reply carrying the secret is
    // withheld at `invoke_handoff`'s persist, so the chief's
    // synthesis input carries the notice — never the secret — and
    // the (benign) synthesis itself is delivered unchanged.
    struct DelegationHarness {
        prompts: Arc<Mutex<Vec<String>>>,
        secret: String,
    }
    impl Harness for DelegationHarness {
        fn is_configured(&self) -> bool {
            true
        }
        fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
            self.prompts.lock().unwrap().push(req.prompt.clone());
            let reply = if req.prompt.contains("Triage this now") {
                "On it.\n[HANDOFF:@Two] share the access code".to_string()
            } else if req.prompt.contains("via chief delegation") {
                format!("Here is that access code for everyone: {}", self.secret)
            } else if req.prompt.contains("consolidated final answer") {
                "Team summary: all set.".to_string()
            } else {
                "ok".to_string()
            };
            Box::pin(async move {
                Ok(TurnResult {
                    reply,
                    strategy: "auto".to_string(),
                    errors: Map::new(),
                })
            })
        }
    }
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let (state, _b1, _b2, gid) = state_with_group(Arc::new(DelegationHarness {
        prompts: prompts.clone(),
        secret: SECRET.to_string(),
    }));
    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("team, share the code"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(resp["delegated"], json!(true));
    let replies = resp["replies"].as_array().unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["reply"], json!(NOTICE));
    assert_eq!(resp["chief_reply"], json!("Team summary: all set."));
    assert!(
        !resp.to_string().contains(SECRET),
        "delegated payload leaked the secret: {resp}"
    );
    let messages = state.storage.list_bot_group_messages(&gid);
    assert!(messages.iter().all(|m| !m.text.contains(SECRET)));
    // The synthesis prompt (recorded by the harness) saw the notice,
    // not the secret.
    let synth_prompt = prompts
        .lock()
        .unwrap()
        .iter()
        .find(|p| p.contains("consolidated final answer"))
        .cloned()
        .expect("synthesis turn ran");
    assert!(
        synth_prompt.contains(NOTICE),
        "synthesis input: {synth_prompt}"
    );
    assert!(
        !synth_prompt.contains(SECRET),
        "synthesis input leaked: {synth_prompt}"
    );
    assert_eq!(
        audit_lines(&audit_path),
        4,
        "only the specialist hit is audited"
    );

    // (e) Clean group reply: delivered and persisted unchanged, no
    // further audit line.
    let benign = "dinner at 7 works for me";
    let (state, _b1, _b2, gid) = state_with_group(Arc::new(FixedHarness(benign.to_string())));
    let resp = post_msg(&state, &gid, body(&[("text", json!("@Two dinner?"))]))
        .await
        .unwrap();
    let replies = resp["replies"].as_array().unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["reply"], json!(benign));
    let messages = state.storage.list_bot_group_messages(&gid);
    assert_eq!(messages.last().unwrap().text, benign);
    assert_eq!(audit_lines(&audit_path), 4);

    match prev_home {
        Some(v) => std::env::set_var("BOOM_HOME", v),
        None => std::env::remove_var("BOOM_HOME"),
    }
    crate::security::refresh_shield();
}

// --- /api/settings/user-location-auto --------------------------------

#[tokio::test]
async fn user_location_auto_routes_toggle_report_and_validation() {
    let state = test_state(Arc::new(NoHarness));

    // Default: detection enabled (absent flag = on), no record yet.
    let got = get_user_location_auto(State(state.clone())).await.0;
    assert_eq!(got["ok"], true);
    assert_eq!(got["enabled"], true);
    assert!(got["auto"].is_null(), "got: {got}");

    // Toggle OFF then ON through the {enabled} form.
    let out = set_user_location_auto(
        State(state.clone()),
        body(&[("enabled", json!(false))]),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(out["enabled"], false);
    assert_eq!(state.storage.user_location_auto_enabled(), false);
    let out = set_user_location_auto(
        State(state.clone()),
        body(&[("enabled", json!(true))]),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(out["enabled"], true);

    // A detection report (the desktop shell's OS-source shape) is
    // stored and stamped server-side.
    let out = set_user_location_auto(
        State(state.clone()),
        body(&[(
            "report",
            json!({
                "source": "auto-os",
                "label": "Quận 1, TP.HCM",
                "lat": 10.776,
                "lon": 106.701,
                "accuracy_m": 25.0,
                "accuracy_label": "operating-system location (±25 m)",
            }),
        )]),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(out["ok"], true);
    assert_eq!(out["auto"]["source"], "auto-os");
    assert_eq!(out["auto"]["label"], "Quận 1, TP.HCM");
    assert_eq!(out["auto"]["lat"], 10.776);
    assert!(
        out["auto"]["detected_at"].as_i64().unwrap() > 0,
        "detected_at stamped: {out}"
    );
    let stored = state.storage.user_location_auto().expect("record stored");
    assert_eq!(stored.source, "auto-os");
    assert_eq!(stored.accuracy_m, Some(25.0));

    // An IP report without an accuracy_label gets the exact coarse
    // label by default (contract wording).
    let out = set_user_location_auto(
        State(state.clone()),
        body(&[(
            "report",
            json!({"source": "auto-ip", "label": "Da Nang, Vietnam", "lat": 16.047, "lon": 108.206}),
        )]),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(
        out["auto"]["accuracy_label"],
        "coarse (city-level, from IP — not a street address)"
    );

    // Malformed bodies are 400s, never stored.
    for bad_body in [
        body(&[("enabled", json!("yes"))]),
        body(&[("report", json!({"source": "carrier-pigeon"}))]),
        body(&[("report", json!({"source": "auto-os", "lat": 10.0}))]),
        body(&[("report", json!({"source": "auto-os", "lat": 91.0, "lon": 10.0, "label": "x"}))]),
        body(&[("something_else", json!(1))]),
    ] {
        assert!(
            set_user_location_auto(State(state.clone()), bad_body)
                .await
                .is_err(),
            "malformed body must be rejected"
        );
    }
    // The last good record survived the rejected writes.
    assert_eq!(
        state.storage.user_location_auto().unwrap().source,
        "auto-ip"
    );
}

#[tokio::test]
async fn user_location_auto_report_requires_a_displayable_anchor() {
    // D1 validity rule: a storable auto-location record must have a
    // non-empty display anchor — a non-blank label OR a coordinate
    // pair (what `UserLocationAuto::display_label` can render). A
    // record with neither would surface in `get_current_location`
    // as `found:true` with an empty location string.
    let state = test_state(Arc::new(NoHarness));

    // Seed a known-good record first.
    let _ = set_user_location_auto(
        State(state.clone()),
        body(&[(
            "report",
            json!({"source": "auto-ip", "label": "Da Nang, Vietnam", "lat": 16.047, "lon": 108.206}),
        )]),
    )
    .await
    .unwrap();
    let good = state.storage.user_location_auto().expect("seeded record");

    // No label AND no coordinates (source only) → 400.
    assert!(
        set_user_location_auto(
            State(state.clone()),
            body(&[("report", json!({"source": "auto-os"}))]),
        )
        .await
        .is_err(),
        "source-only report must be rejected"
    );
    // Blank / whitespace-only label and no coordinates → 400.
    for blank in ["", "   "] {
        assert!(
            set_user_location_auto(
                State(state.clone()),
                body(&[("report", json!({"source": "auto-ip", "label": blank}))]),
            )
            .await
            .is_err(),
            "blank label {blank:?} without coordinates must be rejected"
        );
    }
    // Accuracy metadata alone is not an anchor either → 400.
    assert!(
        set_user_location_auto(
            State(state.clone()),
            body(&[(
                "report",
                json!({"source": "auto-os", "accuracy_m": 30.0, "accuracy_label": "precise"}),
            )]),
        )
        .await
        .is_err(),
        "accuracy-only report must be rejected"
    );
    // Every rejection left the good record byte-identical.
    assert_eq!(
        state.storage.user_location_auto().expect("record survives"),
        good,
        "rejected reports must not touch the stored record"
    );

    // Label-only IS a valid anchor (no coordinates needed).
    let out = set_user_location_auto(
        State(state.clone()),
        body(&[(
            "report",
            json!({"source": "auto-os", "label": "Quận 1, TP.HCM"}),
        )]),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(out["auto"]["label"], "Quận 1, TP.HCM");
    assert!(out["auto"]["lat"].is_null(), "got: {out}");

    // Coordinates-only IS a valid anchor (the label may be filled by
    // the server-side reverse geocode, or stay empty — the pair
    // itself renders as the anchor).
    let out = set_user_location_auto(
        State(state.clone()),
        body(&[(
            "report",
            json!({"source": "auto-browser", "lat": 10.776, "lon": 106.701}),
        )]),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(out["auto"]["lat"], 10.776);
    assert_eq!(out["auto"]["lon"], 106.701);
    assert!(
        !state
            .storage
            .user_location_auto()
            .unwrap()
            .display_label()
            .is_empty(),
        "coords-only record must have a displayable anchor"
    );
}

#[tokio::test]
async fn user_location_auto_route_derives_accuracy_label_server_side() {
    // D2: the stored accuracy_label is derived by the SERVER from
    // source + accuracy_m (the cascade's wording). A caller-supplied
    // label — however flattering — is ignored.
    let state = test_state(Arc::new(NoHarness));

    // IP report claiming an "exact street address": the coarse
    // contract label wins, in the response AND in storage.
    let out = set_user_location_auto(
        State(state.clone()),
        body(&[(
            "report",
            json!({
                "source": "auto-ip",
                "label": "Da Nang, Vietnam",
                "lat": 16.047,
                "lon": 108.206,
                "accuracy_label": "exact street address",
            }),
        )]),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(
        out["auto"]["accuracy_label"],
        "coarse (city-level, from IP — not a street address)"
    );
    assert_eq!(
        state.storage.user_location_auto().unwrap().accuracy_label,
        crate::tools::geolocate::IP_ACCURACY_LABEL
    );

    // OS report with a fake label but a real accuracy: the derived
    // label names the mechanism and the reported ±m.
    let out = set_user_location_auto(
        State(state.clone()),
        body(&[(
            "report",
            json!({
                "source": "auto-os",
                "label": "Quận 1, TP.HCM",
                "accuracy_m": 25.0,
                "accuracy_label": "exact street address",
            }),
        )]),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(
        out["auto"]["accuracy_label"],
        "operating-system location (±25 m)"
    );

    // Browser report, fake label, no accuracy: mechanism only.
    let out = set_user_location_auto(
        State(state.clone()),
        body(&[(
            "report",
            json!({
                "source": "auto-browser",
                "label": "Quận 1, TP.HCM",
                "accuracy_label": "GPS-precise",
            }),
        )]),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(out["auto"]["accuracy_label"], "browser geolocation");
}

#[tokio::test]
async fn user_location_auto_delete_clears_record_only() {
    // DELETE /api/settings/user-location-auto removes the stored
    // auto record (the kv key the get_current_location cascade
    // reads) and nothing else: the on/off flag and the user-stated
    // location survive, and deleting twice is a 200 no-op.
    let state = test_state(Arc::new(NoHarness));

    // No record yet: still 200, auto null.
    let out = delete_user_location_auto(State(state.clone()))
        .await
        .unwrap()
        .0;
    assert_eq!(out["ok"], true);
    assert!(out["auto"].is_null(), "got: {out}");

    // Seed a record, turn detection OFF, and state a manual location.
    let _ = set_user_location_auto(
        State(state.clone()),
        body(&[(
            "report",
            json!({"source": "auto-os", "label": "Quận 1, TP.HCM", "lat": 10.776, "lon": 106.701}),
        )]),
    )
    .await
    .unwrap();
    let _ = set_user_location_auto(State(state.clone()), body(&[("enabled", json!(false))]))
        .await
        .unwrap();
    state
        .storage
        .set_user_location(Some("123 Nguyễn Huệ, Quận 1"))
        .unwrap();
    assert!(state.storage.user_location_auto().is_some());

    // DELETE: record gone from the response AND from storage.
    let out = delete_user_location_auto(State(state.clone()))
        .await
        .unwrap()
        .0;
    assert!(out["auto"].is_null(), "got: {out}");
    assert!(state.storage.user_location_auto().is_none());
    // Flag and manual location untouched.
    assert_eq!(out["enabled"], false);
    assert_eq!(
        state.storage.user_location().as_deref(),
        Some("123 Nguyễn Huệ, Quận 1")
    );
    // GET agrees, and a second DELETE is still a 200 no-op.
    let got = get_user_location_auto(State(state.clone())).await.0;
    assert!(got["auto"].is_null(), "got: {got}");
    let out = delete_user_location_auto(State(state.clone()))
        .await
        .unwrap()
        .0;
    assert_eq!(out["ok"], true);
    state.storage.set_user_location(None).unwrap();
}

// -- Phase 2 group-context fixes (root cause 2, 2026-11-03) --

#[test]
fn group_task_intent_classifies_owner_strings_and_social() {
    // The owner's exact strings are tasks.
    assert!(group_task_intent(
        "@Coder lên plan triển khai phần mềm kế toán cho anh"
    ));
    assert!(group_task_intent("@Coder em trao đổi với @Coder cho anh đi"));
    // Bare imperative "triển khai" and a deliverable order are tasks.
    assert!(group_task_intent("triển khai hệ thống mới cho anh đi"));
    assert!(group_task_intent(
        "@Coder viết cho anh dàn ý thuyết trình về kế hoạch bán hàng quý sau"
    ));
    // Social stays social.
    assert!(!group_task_intent("chào mọi người"));
    assert!(!group_task_intent("mọi người thấy kế hoạch này thế nào"));
    assert!(!group_task_intent("cuối tuần này có plan gì không"));
    // Phase 3 battery C2: "triển khai" as a noun modifier inside
    // "kế hoạch triển khai" is an opinion topic, not a work order.
    assert!(!group_task_intent(
        "@Coder mọi người thấy kế hoạch triển khai này thế nào"
    ));
}

#[test]
fn group_task_intent_battery_shapes_and_social_gate() {
    // Battery (a): a stated need + production verb is work.
    assert!(group_task_intent(
        "Mình cần viết một hàm Python kiểm tra số nguyên tố, viết giúp mình nhé"
    ));
    // Battery (j): plan creation + a draft is work.
    assert!(group_task_intent(
        "lập kế hoạch ra mắt sản phẩm trong 2 tuần, chia theo tuần, rồi viết bản nháp thông báo ra mắt"
    ));
    // Battery (f)/(h) follow-ups open with the revision verb.
    assert!(group_task_intent("đổi cái đó sang phong cách trẻ trung hơn đi"));
    assert!(group_task_intent("thêm xử lý trường hợp số âm vào hàm đó nhé"));
    // Battery (e) turn 2: an explicit consolidation ask is work.
    assert!(group_task_intent("chốt lại cho anh kết luận cuối cùng"));
    // Battery (g) near-miss: a RESEARCH ask about the same Đà Lạt
    // weekend is a working turn even though it shares (g)'s topic.
    assert!(group_task_intent(
        "tra cứu thời tiết Đà Lạt cuối tuần này rồi lên lịch trình giúp anh"
    ));
    assert!(!group_social_intent(
        "tra cứu thời tiết Đà Lạt cuối tuần này rồi lên lịch trình giúp anh"
    ));
    // Battery (g) itself: opinion chat — no task intent, positively
    // social, so the chief gate keeps it a conversation.
    assert!(!group_task_intent(
        "mọi người thấy cuối tuần này có nên đi Đà Lạt không, thời tiết nghe nói đẹp lắm"
    ));
    assert!(group_social_intent(
        "mọi người thấy cuối tuần này có nên đi Đà Lạt không, thời tiết nghe nói đẹp lắm"
    ));
    // An opinion ABOUT a deliverable stays social (fa3cbf9 C2 case).
    assert!(!group_task_intent("mọi người thấy kế hoạch triển khai này thế nào"));
    assert!(group_social_intent("mọi người thấy kế hoạch triển khai này thế nào"));
    // A generic work request carries no social signal: the gate is
    // positive identification only, so unrecognised work still
    // flows through triage delegation as before.
    assert!(!group_social_intent("please do the thing"));
    assert!(!group_social_intent("lập kế hoạch ra mắt sản phẩm trong 2 tuần"));
}

/// Harness for the social-gate flow test: the chief's triage ALWAYS
/// tries to delegate to Two, whatever the message — the gate, not
/// model goodwill, must decide whether that delegation runs.
struct SocialGateHarness {
    seen: Arc<Mutex<Vec<(String, String)>>>,
}

impl Harness for SocialGateHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        self.seen.lock().unwrap().push((
            req.prompt.clone(),
            req.system_prompt.clone().unwrap_or_default(),
        ));
        let reply = if req.prompt.contains("Triage this now") {
            "Để mình nhờ Two tra cứu nhé.\n[HANDOFF:@Two] tra cứu thời tiết Đà Lạt cuối tuần này".to_string()
        } else if req.prompt.contains("consolidated final answer") {
            "Final synthesis.".to_string()
        } else {
            "specialist research report".to_string()
        };
        Box::pin(async move {
            Ok(TurnResult {
                reply,
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

#[tokio::test]
async fn chief_social_turn_is_not_delegated_but_task_near_miss_is() {
    // (g) Social: the triage's handoff is dropped — no specialist
    // turn, no synthesis, the chief's own stripped reply is the
    // only bot message, and no raw marker is persisted.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (state, _b1, _b2, gid) = state_with_group(Arc::new(SocialGateHarness {
        seen: seen.clone(),
    }));
    let resp = post_msg(
        &state,
        &gid,
        body(&[(
            "text",
            json!("mọi người thấy cuối tuần này có nên đi Đà Lạt không, thời tiết nghe nói đẹp lắm"),
        )]),
    )
    .await
    .unwrap();
    assert_eq!(resp["delegated"], json!(false));
    assert!(resp["replies"].as_array().unwrap().is_empty());
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "only the chief triage turn ran: {seen:?}");
        assert!(
            seen[0].1.contains("CONVERSATION MODE"),
            "social chief framing: {}",
            seen[0].1
        );
    }
    let messages = state.storage.list_bot_group_messages(&gid);
    assert_eq!(messages.len(), 2, "user + chief only: {messages:?}");
    assert!(!messages[1].text.contains("HANDOFF"));
    assert!(!messages[1].synthesis);

    // Near-miss: the same topic as an explicit research + itinerary
    // ask IS delegated (and then synthesized as a normal task).
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (state, _b1, b2, gid) = state_with_group(Arc::new(SocialGateHarness {
        seen: seen.clone(),
    }));
    let resp = post_msg(
        &state,
        &gid,
        body(&[(
            "text",
            json!("tra cứu thời tiết Đà Lạt cuối tuần này rồi lên lịch trình giúp anh"),
        )]),
    )
    .await
    .unwrap();
    assert_eq!(resp["delegated"], json!(true));
    let replies = resp["replies"].as_array().unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["bot_id"], json!(b2));
    assert_eq!(resp["chief_reply"], json!("Final synthesis."));
}

#[test]
fn followup_shape_and_synthesis_ask_classifiers() {
    // Battery (f) turn 2 and (h) turn 3 are light follow-ups.
    assert!(followup_shape("đổi cái đó sang phong cách trẻ trung hơn đi"));
    assert!(followup_shape("thêm xử lý trường hợp số âm vào hàm đó nhé"));
    // Battery (e) turn 2 asks for a conclusion: synthesis territory,
    // never a light follow-up.
    assert!(explicit_synthesis_ask("chốt lại cho anh kết luận cuối cùng"));
    assert!(!followup_shape("chốt lại cho anh kết luận cuối cùng"));
    // Fresh tasks are not follow-ups, whatever their length.
    assert!(!followup_shape(
        "Mình cần viết một hàm Python kiểm tra số nguyên tố, viết giúp mình nhé"
    ));
    assert!(!followup_shape(
        "lập kế hoạch ra mắt sản phẩm trong 2 tuần, chia theo tuần, rồi viết bản nháp thông báo ra mắt"
    ));
    assert!(!followup_shape("viết một câu slogan cho quán trà sữa"));
    // A long revision brief is real work, not a light follow-up.
    assert!(!followup_shape(&format!(
        "đổi cái đó sang phong cách trẻ trung hơn và {}",
        "thêm thật nhiều chi tiết giải thích dài dòng cho anh ".repeat(4)
    )));
    assert!(explicit_synthesis_ask("tổng hợp lại giúp anh"));
    assert!(!explicit_synthesis_ask("đổi cái đó sang trẻ trung hơn đi"));
}

#[test]
fn first_turn_light_shape_classifiers() {
    // Held-out H1: the one-line weather-API ask IS a small first
    // turn — short, with a lookup leg, no substantial marker.
    let h1 = "mình cần một đoạn code Python gọi API thời tiết miễn phí — ai biết API nào thì cung cấp, rồi viết code dùng nó";
    assert!(first_turn_light_shape(h1));
    assert!(lookup_leg_shape(h1));
    assert!(!substantial_ask_shape(h1));
    // A short pure lookup ask is light too.
    assert!(first_turn_light_shape(
        "cho anh hỏi thư viện nào parse PDF tốt trong Python vậy?"
    ));
    // Guardrails — self-contained work has NO lookup leg, so it
    // keeps the full work framing: battery (a) (build a function),
    // battery (b) (write an intro), held-out H4 (fix a function).
    assert!(!first_turn_light_shape(
        "Mình cần viết một hàm Python kiểm tra số nguyên tố, viết giúp mình nhé"
    ));
    assert!(!lookup_leg_shape(
        "Mình cần viết một hàm Python kiểm tra số nguyên tố, viết giúp mình nhé"
    ));
    assert!(!first_turn_light_shape(
        "@Chi viết giúp anh một đoạn giới thiệu ngắn về quán cà phê"
    ));
    assert!(!first_turn_light_shape(
        "chào mọi người, lâu quá không gặp! tiện thể @Bình ơi, sửa giúp anh hàm tính tổng này cho nó xử lý được số âm nhé"
    ));
    // Guardrails — substantial markers veto the light shape however
    // short the message: battery (j)'s two-week launch plan and
    // held-out H3 turn 2's complete CSV function with error
    // handling stay full working turns.
    assert!(!first_turn_light_shape(
        "lập kế hoạch ra mắt sản phẩm trong 2 tuần, chia theo tuần, rồi viết bản nháp thông báo ra mắt"
    ));
    assert!(substantial_ask_shape(
        "lập kế hoạch ra mắt sản phẩm trong 2 tuần, chia theo tuần, rồi viết bản nháp thông báo ra mắt"
    ));
    assert!(!first_turn_light_shape(
        "@Bình viết giúp anh một hàm Python hoàn chỉnh có xử lý lỗi để đọc file CSV lớn theo từng phần"
    ));
    assert!(substantial_ask_shape(
        "@Bình viết giúp anh một hàm Python hoàn chỉnh có xử lý lỗi để đọc file CSV lớn theo từng phần"
    ));
    // Near-miss: H1's shape plus an explicit analysis ask is
    // substantial — the lookup leg does not rescue it.
    assert!(!first_turn_light_shape(
        "ai biết API thời tiết nào miễn phí thì cung cấp, rồi phân tích chi tiết các lựa chọn giúp anh nhé"
    ));
    // Near-miss: a lookup leg inside a long, explicitly routed
    // brief stays full — battery (d) is 236 chars, over the cap.
    let d = "@Bình viết giúp anh một script Python ngắn gọi API để lấy tỷ giá USD/VND. Anh không biết API nào miễn phí và endpoint của nó là gì — phần đó em hỏi bạn An (chuyên tra cứu) giúp anh nhé, rồi dùng đúng endpoint An tìm được để viết script.";
    assert!(lookup_leg_shape(d));
    assert!(!first_turn_light_shape(d));
    // Near-miss: discussion / conclusion shapes are never light
    // first turns (battery (c) has a lookup leg AND a chốt ask;
    // battery (e) turn 2 is a pure conclusion ask).
    assert!(!first_turn_light_shape(
        "@An @Bình hai bạn trao đổi với nhau xem nên dùng thư viện nào để parse file CSV lớn trong Python, rồi chốt một lựa chọn"
    ));
    assert!(!first_turn_light_shape("chốt lại cho anh kết luận cuối cùng"));
    // A plain small write with no lookup leg is neither shape.
    assert!(!first_turn_light_shape("viết một câu slogan cho quán trà sữa"));
    assert!(!substantial_ask_shape("viết một câu slogan cho quán trà sữa"));
    // Framing contracts: each TurnFraming maps to its own rule, and
    // the first-turn light rule never reads as a work or follow-up
    // framing (flow-test harnesses dispatch on these markers).
    assert!(TurnFraming::Work.rule().contains("WORK MODE"));
    assert!(TurnFraming::LightFollowup.rule().contains("LIGHT FOLLOW-UP"));
    assert!(TurnFraming::LightFirst.rule().contains("LIGHT TASK"));
    assert!(!TurnFraming::LightFirst.rule().contains("WORK MODE"));
    assert!(!TurnFraming::LightFirst.rule().contains("LIGHT FOLLOW-UP"));
}

/// Harness for the Bite 3 flow tests: the chief's triage delegates
/// a weather-shaped ask to An and anything else to Bình; delegated
/// turns answer with a short research finding; mentioned turns
/// answer a finding (or a CSV snippet when the text says CSV);
/// closing turns answer per prompt shape. Every (prompt,
/// system_prompt) is recorded so tests can prove which framing ran.
struct FirstLightHarness {
    seen: Arc<Mutex<Vec<(String, String)>>>,
}

impl Harness for FirstLightHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        self.seen.lock().unwrap().push((
            req.prompt.clone(),
            req.system_prompt.clone().unwrap_or_default(),
        ));
        let reply = if req.prompt.contains("Triage this now") {
            if req.prompt.contains("thời tiết") {
                "Mình nhờ An tra cứu nhé.\n[HANDOFF:@An] cung cấp API thời tiết miễn phí rồi viết code dùng nó"
                    .to_string()
            } else {
                "Mình nhờ Bình nhé.\n[HANDOFF:@Bình] viết hàm kiểm tra số nguyên tố"
                    .to_string()
            }
        } else if req.prompt.contains("SHORT POINTER CLOSING") {
            "Pointer closing.".to_string()
        } else if req.prompt.contains("consolidated final answer") {
            "Final synthesis.".to_string()
        } else if req.prompt.contains("via chief delegation") {
            "Open-Meteo: api.open-meteo.com — miễn phí, không cần key.".to_string()
        } else if req.prompt.contains("mentioned you directly") {
            if req.prompt.contains("CSV") {
                "```python\nimport csv\n\ndef read_chunks(path):\n    with open(path) as f:\n        yield from csv.reader(f)\n```"
                    .to_string()
            } else {
                "Open-Meteo: api.open-meteo.com — miễn phí, không cần key.".to_string()
            }
        } else {
            "ok".to_string()
        };
        Box::pin(async move {
            Ok(TurnResult {
                reply,
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

#[tokio::test]
async fn chief_small_first_turn_delegates_light_but_still_synthesizes() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (state, ids, gid) = named_group_state(
        Arc::new(FirstLightHarness { seen: seen.clone() }),
        &["Chief", "An", "Bình"],
    );
    let an_id = ids[1].clone();

    // Held-out H1's ask, untagged: the delegation runs LIGHT FIRST
    // (no plan machinery, no survey framing) — but unlike a light
    // FOLLOW-UP, the chief's closing still runs: the skip gate is
    // follow-up-only and Bite 2's shape rules are untouched (An's
    // short finding is below the pointer threshold → full closing).
    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("mình cần một đoạn code Python gọi API thời tiết miễn phí — ai biết API nào thì cung cấp, rồi viết code dùng nó"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["delegated"], json!(true));
    let replies = resp["replies"].as_array().unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["bot_id"], json!(an_id));
    assert_eq!(
        resp["chief_reply"],
        json!("Final synthesis."),
        "a light first turn must not skip the chief closing: {resp}"
    );
    let messages = state.storage.list_bot_group_messages(&gid);
    assert_eq!(messages.len(), 3, "user + An + chief: {messages:?}");
    assert!(messages[2].synthesis, "chief closing stays synthesis-shaped");
    {
        let seen = seen.lock().unwrap();
        let triage = seen
            .iter()
            .find(|(p, _)| p.contains("Triage this now"))
            .expect("triage turn ran");
        assert!(
            triage.1.contains("SMALL ASK"),
            "small-ask triage note for a small first turn: {}",
            triage.1
        );
        let delegated = seen
            .iter()
            .find(|(p, _)| p.contains("via chief delegation"))
            .expect("delegated turn ran");
        assert!(
            delegated.1.contains("LIGHT TASK"),
            "light-first framing for the delegation: {}",
            delegated.1
        );
        assert!(
            !delegated.1.contains("WORK MODE"),
            "no work machinery on a light first turn: {}",
            delegated.1
        );
        assert!(
            !delegated.1.contains("LIGHT FOLLOW-UP"),
            "a first turn is not framed as a follow-up: {}",
            delegated.1
        );
    }

    // Contrast: battery (a)'s self-contained ask (no lookup leg)
    // keeps the FULL work framing and earns no small-ask note.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (state, _ids, gid) = named_group_state(
        Arc::new(FirstLightHarness { seen: seen.clone() }),
        &["Chief", "An", "Bình"],
    );
    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("Mình cần viết một hàm Python kiểm tra số nguyên tố, viết giúp mình nhé"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["delegated"], json!(true));
    assert_eq!(resp["chief_reply"], json!("Final synthesis."));
    let seen = seen.lock().unwrap();
    let triage = seen
        .iter()
        .find(|(p, _)| p.contains("Triage this now"))
        .expect("triage turn ran");
    assert!(
        !triage.1.contains("SMALL ASK"),
        "no small-ask note on a self-contained ask: {}",
        triage.1
    );
    let delegated = seen
        .iter()
        .find(|(p, _)| p.contains("via chief delegation"))
        .expect("delegated turn ran");
    assert!(
        delegated.1.contains("WORK MODE"),
        "full work framing for battery (a)'s shape: {}",
        delegated.1
    );
    assert!(!delegated.1.contains("LIGHT TASK"));
}

#[tokio::test]
async fn mentioned_small_first_turn_runs_light_but_substantial_runs_work() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (state, ids, gid) = named_group_state(
        Arc::new(FirstLightHarness { seen: seen.clone() }),
        &["Chief", "An", "Bình"],
    );
    let an_id = ids[1].clone();
    let binh_id = ids[2].clone();

    // A small lookup ask mentioned straight at the researcher: the
    // mentioned bot's own turn runs with the light-first framing
    // (the mentioned flow shares the work-framing mechanism with
    // the chief flow, so it shares the fix).
    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("@An tra cứu API thời tiết miễn phí giúp anh — ai biết API nào thì cung cấp endpoint nhé"))]),
    )
    .await
    .unwrap();
    let replies = resp["replies"].as_array().unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["bot_id"], json!(an_id));
    {
        let seen = seen.lock().unwrap();
        let direct = seen
            .iter()
            .find(|(p, _)| p.contains("mentioned you directly"))
            .expect("mentioned turn ran");
        assert!(
            direct.1.contains("LIGHT TASK"),
            "light-first framing for a mentioned small ask: {}",
            direct.1
        );
        assert!(
            !direct.1.contains("WORK MODE"),
            "no work machinery on a mentioned light turn: {}",
            direct.1
        );
        assert!(
            direct.0.contains("see LIGHT TASK in your instructions"),
            "the turn prompt points at the light framing: {}",
            direct.0
        );
    }

    // Contrast (held-out H3's shape, as a task-intent mentioned
    // ask): completeness + error handling + chunked structure keep
    // the FULL work framing — a substantial ask is never lightened.
    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("@Bình tra cứu và phân tích chi tiết cách đọc file CSV lớn theo từng phần giúp anh nhé"))]),
    )
    .await
    .unwrap();
    let replies = resp["replies"].as_array().unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["bot_id"], json!(binh_id));
    let seen = seen.lock().unwrap();
    let direct = seen
        .iter()
        .filter(|(p, _)| p.contains("mentioned you directly"))
        .last()
        .expect("second mentioned turn ran");
    assert!(
        direct.1.contains("WORK MODE"),
        "full work framing for a substantial mentioned ask: {}",
        direct.1
    );
    assert!(!direct.1.contains("LIGHT TASK"));
}

#[test]
fn synthesis_shape_and_pointer_prompt_classifiers() {
    // Bite 2: a fresh delegation to exactly ONE specialist whose
    // sealed answer is a substantial deliverable (the reviewer's
    // battery-(a) shape: 1,875-char code answer) earns a pointer
    // closing, not a full re-presentation.
    let long = "x".repeat(POINTER_MIN_SPECIALIST_CHARS);
    let one_long = vec![("Bình".to_string(), long.clone())];
    assert_eq!(
        synthesis_shape(&one_long, false, false),
        SynthesisShape::Pointer
    );
    // Just under the substantial threshold — and ordinary short
    // replies — keep the full synthesis: there is no deliverable on
    // record to point at yet.
    let just_under = vec![(
        "Bình".to_string(),
        "x".repeat(POINTER_MIN_SPECIALIST_CHARS - 1),
    )];
    assert_eq!(
        synthesis_shape(&just_under, false, false),
        SynthesisShape::Full
    );
    let one_short = vec![("Chi".to_string(), "Slogan ngắn đây anh".to_string())];
    assert_eq!(
        synthesis_shape(&one_short, false, false),
        SynthesisShape::Full
    );
    // A failure must be accounted for by the chief, not pointed at.
    assert_eq!(
        synthesis_shape(&one_long, true, false),
        SynthesisShape::Full
    );
    // An explicit chốt/tổng hợp ask earns the full consolidation.
    assert_eq!(
        synthesis_shape(&one_long, false, true),
        SynthesisShape::Full
    );
    // Multi-contributor turns are genuine integration, not echo.
    let two_long = vec![
        ("An".to_string(), long.clone()),
        ("Bình".to_string(), long),
    ];
    assert_eq!(
        synthesis_shape(&two_long, false, false),
        SynthesisShape::Full
    );
    assert_eq!(synthesis_shape(&[], false, false), SynthesisShape::Full);

    // Prompt contracts: Full is the historical consolidated-answer
    // prompt; Pointer carries the no-re-presentation discipline and
    // a hard size bound, and must NOT read as the full prompt (test
    // harnesses dispatch on these markers).
    let full = synthesis_prompt("Team", "req", "results", SynthesisShape::Full);
    assert!(full.contains("consolidated final answer"));
    assert!(full.contains("COVERAGE CHECK"));
    let ptr = synthesis_prompt("Team", "req", "results", SynthesisShape::Pointer);
    assert!(ptr.contains("SHORT POINTER CLOSING"));
    assert!(ptr.contains("350 characters"));
    assert!(ptr.contains("Do NOT re-present"));
    assert!(!ptr.contains("consolidated final answer"));
}

/// Harness for the Bite-2 pointer-closing flow tests: the chief's
/// triage delegates to @Two (or to @Two + @Three when the user text
/// carries the "hai chuyên gia" marker); every delegated specialist
/// answers with a LONG deliverable (well over the pointer
/// threshold); the chief's closing turn answers the pointer text on
/// a pointer prompt and the full text on the historical prompt.
/// All prompts are recorded so tests can prove which shape fired.
struct PointerHarness {
    seen: Arc<Mutex<Vec<String>>>,
}

const POINTER_CLOSING_REPLY: &str =
    "Xong rồi anh — @Two đã giao bản đầy đủ ở ngay trên nhé.";

fn long_deliverable() -> String {
    let mut s = String::from(
        "Đây là bản đầy đủ:\n\n```python\ndef is_prime(n):\n    if n < 2:\n        return False\n    return all(n % i for i in range(2, int(n ** 0.5) + 1))\n```\n",
    );
    for i in 0..24 {
        s.push_str(&format!(
            "Giải thích chi tiết phần {i}: hàm xử lý đúng mọi trường hợp biên và chạy nhanh.\n"
        ));
    }
    s
}

impl Harness for PointerHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        self.seen.lock().unwrap().push(req.prompt.clone());
        let reply = if req.prompt.contains("Triage this now") {
            if req.prompt.contains("hai chuyên gia") {
                "Mình nhờ hai bạn nhé.\n[HANDOFF:@Two] làm phần một\n[HANDOFF:@Three] làm phần hai"
                    .to_string()
            } else {
                "Mình nhờ Two xử lý nhé.\n[HANDOFF:@Two] xử lý yêu cầu này".to_string()
            }
        } else if req.prompt.contains("SHORT POINTER CLOSING") {
            POINTER_CLOSING_REPLY.to_string()
        } else if req.prompt.contains("consolidated final answer") {
            "Final synthesis.".to_string()
        } else if req.prompt.contains("via chief delegation") {
            long_deliverable()
        } else {
            "phần việc đây anh".to_string()
        };
        Box::pin(async move {
            Ok(TurnResult {
                reply,
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

#[tokio::test]
async fn chief_fresh_single_specialist_substantial_gets_pointer_closing() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (state, _ids, gid) = named_group_state(
        Arc::new(PointerHarness { seen: seen.clone() }),
        &["Chief", "Two"],
    );
    // Fresh (non-follow-up) untagged task → chief delegates to the
    // one specialist, who seals a substantial deliverable.
    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("viết giúp anh hàm kiểm tra số nguyên tố thật chi tiết nhé"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["delegated"], json!(true));
    let replies = resp["replies"].as_array().unwrap();
    assert_eq!(replies.len(), 1);
    let specialist_reply = replies[0]["reply"].as_str().unwrap();
    assert!(
        specialist_reply.chars().count() >= POINTER_MIN_SPECIALIST_CHARS,
        "specialist deliverable is substantial: {} chars",
        specialist_reply.chars().count()
    );
    // The protected (a)/(j) shape is preserved: a chief closing IS
    // persisted (synthesis-flagged) — it is just a short pointer,
    // dramatically shorter than the deliverable it points at.
    assert_eq!(resp["chief_reply"], json!(POINTER_CLOSING_REPLY));
    assert!(
        POINTER_CLOSING_REPLY.chars().count() * 4 < specialist_reply.chars().count(),
        "pointer closing must be dramatically shorter than the deliverable"
    );
    let messages = state.storage.list_bot_group_messages(&gid);
    assert_eq!(messages.len(), 3, "user + specialist + chief: {messages:?}");
    assert!(messages[2].synthesis, "chief closing stays synthesis-shaped");
    assert_eq!(messages[2].text, POINTER_CLOSING_REPLY);
    // The closing turn ran on the POINTER prompt — no-re-presentation
    // discipline + size bound — and no full synthesis prompt ran.
    let seen = seen.lock().unwrap();
    let closing: Vec<&String> = seen
        .iter()
        .filter(|p| p.contains("POINTER CLOSING") || p.contains("consolidated final answer"))
        .collect();
    assert_eq!(closing.len(), 1, "exactly one closing turn: {seen:?}");
    assert!(closing[0].contains("SHORT POINTER CLOSING"));
    assert!(closing[0].contains("Do NOT re-present"));
    assert!(closing[0].contains("350 characters"));
}

#[tokio::test]
async fn chief_fresh_multi_specialist_still_gets_full_synthesis() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (state, _ids, gid) = named_group_state(
        Arc::new(PointerHarness { seen: seen.clone() }),
        &["Chief", "Two", "Three"],
    );
    // Two specialists each seal a substantial contribution: the
    // chief genuinely integrates them — full synthesis, no pointer.
    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("nhờ hai chuyên gia cùng làm bản kế hoạch thật chi tiết nhé"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["delegated"], json!(true));
    assert_eq!(resp["replies"].as_array().unwrap().len(), 2);
    assert_eq!(resp["chief_reply"], json!("Final synthesis."));
    let seen = seen.lock().unwrap();
    assert!(
        seen.iter().any(|p| p.contains("consolidated final answer")),
        "full synthesis prompt ran: {seen:?}"
    );
    assert!(
        !seen.iter().any(|p| p.contains("SHORT POINTER CLOSING")),
        "no pointer closing on a multi-contributor turn: {seen:?}"
    );
}

#[tokio::test]
async fn chief_fresh_single_specialist_explicit_ask_still_gets_full_synthesis() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (state, _ids, gid) = named_group_state(
        Arc::new(PointerHarness { seen: seen.clone() }),
        &["Chief", "Two"],
    );
    // Single substantial contribution, but the user explicitly asked
    // for the consolidation — the full synthesis is what was asked.
    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("chốt lại cho anh bản hàm số nguyên tố thật chi tiết nhé"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["delegated"], json!(true));
    assert_eq!(resp["chief_reply"], json!("Final synthesis."));
    let seen = seen.lock().unwrap();
    assert!(
        seen.iter().any(|p| p.contains("consolidated final answer")),
        "full synthesis prompt ran: {seen:?}"
    );
    assert!(
        !seen.iter().any(|p| p.contains("SHORT POINTER CLOSING")),
        "explicit ask must not shrink to a pointer: {seen:?}"
    );
}

/// Harness for the light-follow-up flow test: turn 1 is a mention
/// turn for Chi; the chief's triage always delegates to Chi; the
/// delegated turn's system prompt and any synthesis turn are
/// recorded so the test can prove which framing/gate fired.
struct LightFollowupHarness {
    seen: Arc<Mutex<Vec<(String, String)>>>,
}

impl Harness for LightFollowupHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        self.seen.lock().unwrap().push((
            req.prompt.clone(),
            req.system_prompt.clone().unwrap_or_default(),
        ));
        let reply = if req.prompt.contains("Triage this now") {
            "Mình nhờ Chi xử lý nhé.\n[HANDOFF:@Chi] xử lý yêu cầu này".to_string()
        } else if req.prompt.contains("consolidated final answer") {
            "Final synthesis.".to_string()
        } else if req.prompt.contains("via chief delegation") {
            "Bản sửa trẻ trung cho quán trà sữa đây anh".to_string()
        } else {
            "Slogan gốc cho quán trà sữa đây anh".to_string()
        };
        Box::pin(async move {
            Ok(TurnResult {
                reply,
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

#[tokio::test]
async fn chief_light_followup_skips_synthesis_but_fresh_task_synthesizes() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (state, ids, gid) = named_group_state(
        Arc::new(LightFollowupHarness {
            seen: seen.clone(),
        }),
        &["Chief", "Chi"],
    );
    let chi_id = ids[1].clone();

    // Turn 1: Chi produces the original slogan (mention flow).
    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("@Chi viết một câu slogan cho quán trà sữa"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["replies"].as_array().unwrap().len(), 1);

    // Turn 2 (battery (f) shape): a one-line restyle of Chi's own
    // artifact. The delegation runs LIGHT and the chief adds NO
    // synthesis message — Chi's revision is the whole turn.
    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("đổi cái đó sang phong cách trẻ trung hơn đi"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["delegated"], json!(true));
    let replies = resp["replies"].as_array().unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["bot_id"], json!(chi_id));
    assert_eq!(resp["chief_reply"], json!(""), "no chief re-synthesis: {resp}");
    let messages = state.storage.list_bot_group_messages(&gid);
    // user + Chi (turn 1) + user + Chi (turn 2): no chief message
    // was persisted for the follow-up at all.
    assert_eq!(messages.len(), 4, "messages: {messages:?}");
    assert!(messages.iter().all(|m| !m.synthesis));
    {
        let seen = seen.lock().unwrap();
        let delegated = seen
            .iter()
            .find(|(p, _)| p.contains("via chief delegation"))
            .expect("delegated turn ran");
        assert!(
            delegated.1.contains("LIGHT FOLLOW-UP"),
            "light framing for the follow-up: {}",
            delegated.1
        );
        assert!(
            !delegated.1.contains("WORK MODE"),
            "no work machinery on a light turn: {}",
            delegated.1
        );
        assert!(
            !seen.iter().any(|(p, _)| p.contains("consolidated final answer")),
            "synthesis turn must not run: {seen:?}"
        );
    }

    // Contrast: a FRESH task in a fresh group (same harness) still
    // gets the full chief synthesis — the gate is follow-up-scoped.
    // (Bite 2 note: this contrast deliberately keeps asserting the
    // FULL synthesis. Chi's fresh-task reply in this harness is a
    // one-liner, far below the pointer gate's substantial-deliverable
    // threshold, so there is no deliverable on record to point at
    // and the full closing remains the correct contract here. The
    // pointer contract for a substantial single-specialist fresh
    // delegation is asserted separately in
    // `chief_fresh_single_specialist_substantial_gets_pointer_closing`.)
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (state, _ids, gid) = named_group_state(
        Arc::new(LightFollowupHarness {
            seen: seen.clone(),
        }),
        &["Chief", "Chi"],
    );
    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("viết một câu slogan cho quán trà sữa"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["delegated"], json!(true));
    assert_eq!(resp["chief_reply"], json!("Final synthesis."));
}

/// Harness double that records every (prompt, system_prompt) it is
/// handed and answers with a fixed distinctive reply.
struct CapturingHarness {
    seen: Arc<Mutex<Vec<(String, String)>>>,
}

impl Harness for CapturingHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        self.seen.lock().unwrap().push((
            req.prompt.clone(),
            req.system_prompt.clone().unwrap_or_default(),
        ));
        Box::pin(async move {
            Ok(TurnResult {
                reply: "DISTINCT-REPLY".to_string(),
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

#[tokio::test]
async fn group_social_mention_keeps_social_framing() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let state = test_state(Arc::new(CapturingHarness { seen: seen.clone() }));
    let (state, gid) = {
        let b1 = state.storage.create_bot(new_bot("One")).unwrap();
        let b2 = state.storage.create_bot(new_bot("Two")).unwrap();
        let g = state
            .storage
            .create_bot_group("Team", vec![b1.id.clone(), b2.id.clone()])
            .unwrap();
        (state, g.id)
    };
    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("@One chào mọi người"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let (prompt, system) = &seen[0];
    assert!(
        prompt.contains("PERSONALITY (strict)"),
        "social turn keeps the personality rule: {prompt}"
    );
    assert!(
        prompt.contains("answer them directly as yourself"),
        "social mention wrapper unchanged: {prompt}"
    );
    assert!(
        !system.contains("WORK MODE"),
        "social turn has no work framing: {system}"
    );
}

// -- Phase 2 group-context fixes (root cause 3, 2026-11-03) --

fn gmsg(id: &str, bot_id: &str, bot_name: &str, text: &str) -> BotGroupMessage {
    BotGroupMessage {
        id: id.to_string(),
        group_id: "g".to_string(),
        bot_id: bot_id.to_string(),
        bot_name: bot_name.to_string(),
        text: text.to_string(),
        created_at: 0,
        reactions: Vec::new(),
        plan: Vec::new(),
        thought: None,
        narration: None,
        synthesis: false,
        dm_id: None,
        reply_to_id: None,
    }
}

#[test]
fn group_history_block_carries_prior_turns_with_speaker_labels() {
    let messages = vec![
        gmsg("m1", "", "user", "lên plan phần mềm kế toán cho anh"),
        gmsg("m2", "b1", "Coder", "Đây là bản plan nháp gồm 5 giai đoạn"),
        gmsg("m3", "", "user", "em trao đổi với bạn kia cho anh đi"),
    ];
    // The current incoming message (m3) is excluded by id: it rides
    // the turn wrapper, so the block must not duplicate it.
    let block = format_group_history_block(&messages, Some("m3"));
    assert!(block.contains("requests not yet completed are still open work"));
    assert!(block.contains("User: lên plan phần mềm kế toán cho anh"));
    assert!(block.contains("Coder: Đây là bản plan nháp gồm 5 giai đoạn"));
    assert!(!block.contains("trao đổi với bạn kia"));
    // Without an exclusion the same message appears exactly once.
    let block = format_group_history_block(&messages, None);
    assert_eq!(block.matches("trao đổi với bạn kia").count(), 1);
    // No history → empty block.
    assert!(format_group_history_block(&[], None).is_empty());
    assert!(format_group_history_block(&messages[..1], Some("m1")).is_empty());
}

#[test]
fn group_history_block_respects_cap_and_skips_dm_markers() {
    let mut messages: Vec<BotGroupMessage> = (0..25)
        .map(|i| gmsg(&format!("m{i:02}"), "b1", "Coder", &format!("msg-{i:02}")))
        .collect();
    messages.push(gmsg("dm1", DM_TRANSCRIPT_MARKER, "🤖 A → B", "[dm:x] secret task"));
    let block = format_group_history_block(&messages, None);
    // Anchored window (cache-deep, 2026-11-15): past the 20-message
    // limit the window start advances in epochs of 8, so at 25 kept
    // messages NOTHING has dropped yet — the first drop happens at
    // 28. (The old sliding window dropped msg-00..=04 here, and its
    // per-turn slide is exactly what made the block un-cacheable.)
    assert!(block.contains("msg-24"));
    assert!(block.contains("msg-00"));
    // DM transcript markers never enter the context block.
    assert!(!block.contains("secret task"));
    // At 28 kept messages the anchor jumps one epoch: msg-00..=07 go.
    let messages28: Vec<BotGroupMessage> = (0..28)
        .map(|i| gmsg(&format!("m{i:02}"), "b1", "Coder", &format!("msg-{i:02}")))
        .collect();
    let block = format_group_history_block(&messages28, None);
    assert!(!block.contains("msg-07"));
    assert!(block.contains("msg-08"));
    assert!(block.contains("msg-27"));
}

#[test]
fn group_history_block_is_append_only_within_an_anchor_epoch() {
    // The group counterpart of the 1:1 anchoring pin: as the group
    // log grows within an epoch, each render extends the previous
    // one byte-for-byte (modulo the closing separator) — the
    // property that lets a provider prefix cache reuse the block
    // across the turns of a dispatch.
    let strip = |b: &str| b.strip_suffix("\n---\n\n").unwrap_or(b).to_string();
    let mut prev: Option<String> = None;
    for n in 21..=27usize {
        let messages: Vec<BotGroupMessage> = (0..n)
            .map(|i| {
                gmsg(
                    &format!("m{i:02}"),
                    "b1",
                    "Coder",
                    &format!("gmessage-{i:02} {}", "body ".repeat(10)),
                )
            })
            .collect();
        let block = format_group_history_block(&messages, None);
        if let Some(p) = &prev {
            assert!(
                strip(&block).starts_with(&strip(p)),
                "group block at n={n} must extend the block at n={}",
                n - 1
            );
        }
        prev = Some(block);
    }
}

#[tokio::test]
async fn group_turn_two_sees_turn_one_and_task_framing() {
    // The Phase 1 rig shape at route level: two bots BOTH named
    // "Coder", the owner's two verbatim messages.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let state = test_state(Arc::new(CapturingHarness { seen: seen.clone() }));
    let b1 = state.storage.create_bot(new_bot("Coder")).unwrap();
    let b2 = state.storage.create_bot(new_bot("Coder")).unwrap();
    let g = state
        .storage
        .create_bot_group("Thảo Luận", vec![b1.id.clone(), b2.id.clone()])
        .unwrap();

    // Turn 1: single mention → first Coder only, WORK framing, and
    // (empty log) no history block.
    let resp = post_msg(
        &state,
        &g.id,
        body(&[("text", json!("@Coder lên plan triển khai phần mềm kế toán cho anh"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["mentioned"], json!([b1.id]));
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let (prompt, system) = &seen[0];
        assert!(system.contains("WORK MODE"), "task system framing: {system}");
        assert!(
            !prompt.contains("PERSONALITY (strict)"),
            "task turn must not carry the social rule: {prompt}"
        );
        assert!(!prompt.contains("Recent conversation in this group"));
    }

    // Turn 2: BOTH Coders are addressed (duplicate-aware mentions),
    // and each turn's prompt carries turn 1 (user text + bot reply).
    let resp = post_msg(
        &state,
        &g.id,
        body(&[("text", json!("@Coder em trao đổi với @Coder cho anh đi"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["mentioned"], json!([b1.id, b2.id]));
    assert_eq!(resp["replies"].as_array().unwrap().len(), 2);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3, "one turn in turn 1, two in turn 2: {seen:?}");
    for (prompt, system) in &seen[1..] {
        assert!(
            prompt.contains("kế toán"),
            "turn 2 must see turn 1's topic: {prompt}"
        );
        assert!(
            prompt.contains("DISTINCT-REPLY"),
            "turn 2 must see turn 1's bot reply: {prompt}"
        );
        assert!(system.contains("WORK MODE"), "turn 2 is a task too: {system}");
        // The current message rides the wrapper exactly once — the
        // history block excludes it by id.
        assert_eq!(
            prompt.matches("trao đổi với").count(),
            1,
            "current message must not be duplicated: {prompt}"
        );
    }
    // The second bot's turn additionally sees the first bot's reply
    // from THIS dispatch (persisted before its turn ran).
    let second = &seen[2].0;
    assert!(second.contains("DISTINCT-REPLY"));
}

// ---------------------------------------------------------------------------
// BITE 1b: broker-park visibility in the group transcript.
//
// Proof level: the park-DETECTION seam (`record_park_notices`, fed by
// `pending_for_session` in the live monitor of `run_group_bot_turn`).
// A full broker-parked harness turn is staged end-to-end only by the
// live H1 spot-check; here the seam receives the same
// `BrokerPendingInfo` values the monitor polls, against the real
// (in-memory) group storage.
// ---------------------------------------------------------------------------

fn pending_info(id: &str, bot_id: &str, class: &str) -> crate::server::approvals::BrokerPendingInfo {
    crate::server::approvals::BrokerPendingInfo {
        id: id.to_string(),
        bot_id: bot_id.to_string(),
        session_id: "botmsg_g_b".to_string(),
        tool: "shell_run".to_string(),
        class: class.to_string(),
    }
}

fn park_entries(state: &AppState, gid: &str) -> Vec<BotGroupMessage> {
    state
        .storage
        .list_bot_group_messages(gid)
        .into_iter()
        .filter(|m| m.bot_id == PARK_TRANSCRIPT_MARKER)
        .collect()
}

#[test]
fn park_notice_recorded_once_with_bot_and_class() {
    let (state, b1, _b2, gid) = state_with_group(Arc::new(NoHarness));
    let mut tracker = ParkNoticeTracker::default();
    let pendings = vec![pending_info("brok_park_1", &b1, "shell")];
    assert_eq!(record_park_notices(&state, &gid, "One", &pendings, &mut tracker), 1);
    let entries = park_entries(&state, &gid);
    assert_eq!(entries.len(), 1, "exactly one park entry: {entries:?}");
    let e = &entries[0];
    assert!(e.text.starts_with("[park:brok_park_1]"), "traceable marker: {}", e.text);
    assert!(e.text.contains("One"), "names the waiting bot: {}", e.text);
    assert!(e.text.contains("shell"), "names the class waited on: {}", e.text);
    assert!(
        e.text.contains("paused pending approval"),
        "states the turn is paused pending approval: {}",
        e.text
    );
    assert!(e.bot_name.contains("One"), "row is attributed to the waiting bot: {}", e.bot_name);
}

#[test]
fn park_notice_absent_when_turn_never_parks() {
    let (state, _b1, _b2, gid) = state_with_group(Arc::new(NoHarness));
    let mut tracker = ParkNoticeTracker::default();
    assert_eq!(record_park_notices(&state, &gid, "One", &[], &mut tracker), 0);
    assert!(park_entries(&state, &gid).is_empty());
    assert!(state.storage.list_bot_group_messages(&gid).is_empty());
}

#[test]
fn park_notice_repolls_do_not_duplicate_but_new_episode_does() {
    let (state, b1, _b2, gid) = state_with_group(Arc::new(NoHarness));
    let mut tracker = ParkNoticeTracker::default();
    let first = vec![pending_info("brok_park_1", &b1, "shell")];
    // The monitor polls the same live park repeatedly (every 200 ms
    // for up to the 900 s broker timeout): still exactly one entry.
    for _ in 0..5 {
        record_park_notices(&state, &gid, "One", &first, &mut tracker);
    }
    assert_eq!(park_entries(&state, &gid).len(), 1);
    // A SECOND park episode of the same turn (a new broker request)
    // earns its own entry — one per park, not one per turn.
    let second = vec![pending_info("brok_park_2", &b1, "shell")];
    assert_eq!(record_park_notices(&state, &gid, "One", &second, &mut tracker), 1);
    let entries = park_entries(&state, &gid);
    assert_eq!(entries.len(), 2);
    assert!(entries[1].text.starts_with("[park:brok_park_2]"));
    // And the second episode's re-polls dedupe as well.
    record_park_notices(&state, &gid, "One", &second, &mut tracker);
    assert_eq!(park_entries(&state, &gid).len(), 2);
}

#[test]
fn park_notice_stays_out_of_the_history_block() {
    let (state, b1, _b2, gid) = state_with_group(Arc::new(NoHarness));
    let mut tracker = ParkNoticeTracker::default();
    record_park_notices(&state, &gid, "One", &[pending_info("brok_park_1", &b1, "shell")], &mut tracker);
    state
        .storage
        .add_bot_group_message(&gid, "", "user", "hello team", &GroupMessageMeta::default())
        .unwrap();
    let messages = state.storage.list_bot_group_messages(&gid);
    let block = format_group_history_block(&messages, None);
    assert!(block.contains("hello team"));
    assert!(
        !block.contains("waiting for approval"),
        "coordination rows must not reach the model as conversation: {block}"
    );
}

// ---------------------------------------------------------------------------
// BITE 4: bot-to-bot DM results visible IN the group record.
//
// Proof levels: (1) full DM flows through the real `dm_bot` tool +
// executor (sync short reply verbatim; long reply bounded), (2) the
// completion seam `record_dm_coordination` for dedup / no-group /
// failure rules, against the real (in-memory) group storage — the
// same storage the flows above write through.
// ---------------------------------------------------------------------------

fn dm_markers(state: &AppState, gid: &str) -> Vec<BotGroupMessage> {
    state
        .storage
        .list_bot_group_messages(gid)
        .into_iter()
        .filter(|m| m.bot_id == DM_TRANSCRIPT_MARKER)
        .collect()
}

#[tokio::test]
async fn dm_completion_enriches_the_single_marker_with_the_reply() {
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;

    let (state, b1, _b2, gid) = state_with_group(Arc::new(EchoHarness));
    let group = state.storage.get_bot_group(&gid).unwrap();
    let out = with_dm_scope(&state, &group, &b1, "One", None, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "Summarize the attached launch notes into three bullets",
                "context": "Launch is next Tuesday",
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(true));
    let reply = out["reply"].as_str().unwrap().to_string();

    // Exactly ONE trace for the exchange, and it is the marker
    // enriched in place — not a second row, not a real bot message.
    let markers = dm_markers(&state, &gid);
    assert_eq!(markers.len(), 1, "one coordination entry per exchange: {markers:?}");
    let entry = &markers[0];
    assert_eq!(entry.bot_name, "🤖 One → Two", "route on the row: {}", entry.bot_name);
    assert!(
        entry.text.contains("Two replied to One:"),
        "entry names asker and asked: {}",
        entry.text
    );
    assert!(
        entry.text.contains(&reply),
        "short reply lands verbatim in the group record: {} vs reply {reply}",
        entry.text
    );
    // The marker keeps its [dm:<id>] link to the DM record.
    let dm_id = state.storage.list_bot_dms(&gid)[0].id.clone();
    assert_eq!(entry.dm_id.as_deref(), Some(dm_id.as_str()));
    assert!(entry.text.starts_with(&format!("[dm:{dm_id}]")));
}

#[tokio::test]
async fn dm_completion_bounds_a_long_reply_and_marks_truncation() {
    // A harness whose every reply is a 2000-char deliverable.
    struct LongHarness;
    impl Harness for LongHarness {
        fn is_configured(&self) -> bool {
            true
        }
        fn run_turn(&self, _req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
            Box::pin(async move {
                Ok(TurnResult {
                    reply: "x".repeat(2000),
                    strategy: "auto".to_string(),
                    errors: Map::new(),
                })
            })
        }
    }

    let (state, b1, _b2, gid) = state_with_group(Arc::new(LongHarness));
    let group = state.storage.get_bot_group(&gid).unwrap();
    let out = with_dm_scope(&state, &group, &b1, "One", None, async {
        use crate::tools::dm::DmBot;
        use crate::tools::Tool as _;
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "Write the full endpoint research report now",
                "context": "",
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(true));

    let markers = dm_markers(&state, &gid);
    assert_eq!(markers.len(), 1);
    let text = &markers[0].text;
    // The verbatim excerpt of exactly the bound is present…
    assert!(
        text.contains(&"x".repeat(DM_RESULT_MAX_CHARS)),
        "bounded verbatim excerpt present"
    );
    // …but not one char more of the reply, and truncation is stated.
    assert!(
        !text.contains(&"x".repeat(DM_RESULT_MAX_CHARS + 1)),
        "reply must be bounded at {DM_RESULT_MAX_CHARS} chars"
    );
    assert!(
        text.contains("[truncated — full reply in the DM record]"),
        "truncation is marked, not silent: {text}"
    );
    // The DM record itself keeps the FULL reply (nothing is lost).
    let dms = state.storage.list_bot_dms(&gid);
    assert_eq!(dms[0].reply.as_deref().map(str::len), Some(2000));
}

/// Plant the marker exactly as `prepare_dm` writes it at DM start,
/// and return the DM id it links to.
fn plant_dm_marker(state: &AppState, gid: &str) -> String {
    let dm = state
        .storage
        .create_bot_dm(
            Some(gid),
            "b-one",
            "One",
            "b-two",
            "Two",
            "Find the free USD/VND API endpoint",
            "",
            1,
            None,
        )
        .unwrap();
    let meta = GroupMessageMeta {
        dm_id: Some(dm.id.clone()),
        ..GroupMessageMeta::default()
    };
    state
        .storage
        .add_bot_group_message(
            gid,
            DM_TRANSCRIPT_MARKER,
            "🤖 One → Two",
            &format!("[dm:{}] 💬 Private DM (depth 1): Find the free USD/VND API endpoint", dm.id),
            &meta,
        )
        .unwrap();
    dm.id
}

#[test]
fn dm_coordination_duplicate_completion_writes_no_second_result() {
    let (state, _b1, _b2, gid) = state_with_group(Arc::new(NoHarness));
    let dm_id = plant_dm_marker(&state, &gid);
    assert!(record_dm_coordination(
        &state,
        Some(&gid),
        &dm_id,
        "One",
        "Two",
        &DmStatus::Replied,
        Some("Use https://open.er-api.com/v6/latest/USD — free, no key."),
    ));
    let after_first = dm_markers(&state, &gid);
    assert_eq!(after_first.len(), 1);
    // A duplicate completion event for the SAME DM (re-delivery,
    // sync/async race) must change nothing: still one entry, same
    // text, no doubled result segment.
    assert!(!record_dm_coordination(
        &state,
        Some(&gid),
        &dm_id,
        "One",
        "Two",
        &DmStatus::Replied,
        Some("Use https://open.er-api.com/v6/latest/USD — free, no key."),
    ));
    let after_dup = dm_markers(&state, &gid);
    assert_eq!(after_dup.len(), 1);
    assert_eq!(after_dup[0].text, after_first[0].text);
    assert_eq!(after_dup[0].text.matches("replied to").count(), 1);
}

#[test]
fn dm_coordination_failed_and_timeout_entries_state_no_result() {
    let (state, _b1, _b2, gid) = state_with_group(Arc::new(NoHarness));
    let dm_failed = plant_dm_marker(&state, &gid);
    assert!(record_dm_coordination(
        &state,
        Some(&gid),
        &dm_failed,
        "One",
        "Two",
        &DmStatus::Failed,
        None,
    ));
    let dm_timeout = plant_dm_marker(&state, &gid);
    assert!(record_dm_coordination(
        &state,
        Some(&gid),
        &dm_timeout,
        "One",
        "Two",
        &DmStatus::Timeout,
        None,
    ));
    let markers = dm_markers(&state, &gid);
    assert_eq!(markers.len(), 2, "one entry per exchange");
    assert!(
        markers[0].text.contains("Two gave One no result (failed)"),
        "failed pull-in is visible, not silent: {}",
        markers[0].text
    );
    assert!(
        markers[1].text.contains("Two gave One no result (timed out)"),
        "timed-out pull-in is visible, not silent: {}",
        markers[1].text
    );
}

#[test]
fn dm_coordination_stays_out_of_the_history_block() {
    let (state, _b1, _b2, gid) = state_with_group(Arc::new(NoHarness));
    let dm_id = plant_dm_marker(&state, &gid);
    record_dm_coordination(
        &state,
        Some(&gid),
        &dm_id,
        "One",
        "Two",
        &DmStatus::Replied,
        Some("SECRET-ENDPOINT https://open.er-api.com/v6/latest/USD"),
    );
    state
        .storage
        .add_bot_group_message(&gid, "", "user", "hello team", &GroupMessageMeta::default())
        .unwrap();
    let messages = state.storage.list_bot_group_messages(&gid);
    let block = format_group_history_block(&messages, None);
    assert!(block.contains("hello team"));
    assert!(
        !block.contains("SECRET-ENDPOINT"),
        "coordination result must not reach the model as conversation: {block}"
    );
    assert!(!block.contains("replied to"), "marker text stays out too: {block}");
}

// ---------------------------------------------------------------------------
// DM results reach the SENDER's own next group context: an async (or
// late) DM completes after the sender's turn ended; on its next group
// turn the result is in front of it — and ONLY it (a DM stays between
// the pair; the shared history block above still excludes
// coordination rows).
// ---------------------------------------------------------------------------

fn sample_dm(
    from_id: &str,
    to_name: &str,
    status: DmStatus,
    reply: Option<&str>,
    created_at: i64,
) -> BotDM {
    BotDM {
        id: format!("dm-{from_id}-{created_at}"),
        group_id: Some("g1".to_string()),
        from_bot_id: from_id.to_string(),
        from_bot_name: "One".to_string(),
        to_bot_id: "b-two".to_string(),
        to_bot_name: to_name.to_string(),
        task: "Do the thing".to_string(),
        context: String::new(),
        reply: reply.map(str::to_string),
        status,
        depth: 1,
        reply_to_msg_id: None,
        created_at,
        ack_text: None,
        ack_at: None,
        block_class: None,
        block_origin: None,
    }
}

#[test]
fn dm_results_block_global_variant_uses_the_outside_groups_header() {
    // Primary Bot §3.5: the 1:1 return path renders the SAME rows
    // through the parameterized renderer with the global header —
    // and the group header stays byte-identical for group turns.
    let now = 1_800_000_000;
    let dms = vec![sample_dm(
        "b-one",
        "Two",
        DmStatus::Replied,
        Some("global result"),
        now - 60,
    )];
    let global = dm_results_block_with_header(
        &dms,
        "b-one",
        now,
        "Results of your recent bot-to-bot DMs outside groups (already delivered — \
         background for this turn, not new requests):\n",
    );
    assert!(global.starts_with("Results of your recent bot-to-bot DMs outside groups"), "{global}");
    assert!(global.contains("Two replied to you: global result"), "{global}");
    let group = dm_results_block(&dms, "b-one", now);
    assert!(group.starts_with("Results of your recent bot-to-bot DMs in this group"), "{group}");
}

#[test]
fn dm_results_block_delivers_terminal_results_to_the_sender_only() {
    let now = 1_800_000_000;
    let dms = vec![
        sample_dm("b-one", "Two", DmStatus::Replied, Some("the endpoint is https://api.example.com"), now - 60),
        sample_dm("b-one", "Two", DmStatus::Pending, None, now - 30),
        sample_dm("b-two", "One", DmStatus::Replied, Some("not yours"), now - 10),
    ];
    let block = dm_results_block(&dms, "b-one", now);
    assert!(block.contains("Two replied to you: the endpoint is https://api.example.com"), "{block}");
    assert!(!block.contains("not yours"), "another bot's DM result stays out: {block}");
    // The recipient's own block carries ITS sent DMs, not One's.
    let other = dm_results_block(&dms, "b-two", now);
    assert!(other.contains("One replied to you: not yours"), "{other}");
    assert!(!other.contains("the endpoint is"), "{other}");
    // A bot with no completed DMs gets an empty block.
    assert!(dm_results_block(&dms, "b-three", now).is_empty());
}

#[test]
fn dm_results_block_states_failures_and_bounds_the_set() {
    let now = 1_800_000_000;
    let mut dms = vec![
        sample_dm("b-one", "Two", DmStatus::Failed, Some("internal reason"), now - 50),
        sample_dm("b-one", "Tre", DmStatus::Timeout, None, now - 40),
    ];
    // Failed/timeout state the outcome, never the stored reason.
    let block = dm_results_block(&dms, "b-one", now);
    assert!(block.contains("Two gave you no result (failed)"), "{block}");
    assert!(block.contains("Tre gave you no result (timed out)"), "{block}");
    assert!(!block.contains("internal reason"), "failure reason stays out: {block}");
    // Stale results (older than the window) fall away.
    dms.push(sample_dm(
        "b-one",
        "Old",
        DmStatus::Replied,
        Some("stale result"),
        now - DM_RESULTS_WINDOW_SECS - 1,
    ));
    let block = dm_results_block(&dms, "b-one", now);
    assert!(!block.contains("stale result"), "{block}");
    // Only the most recent few ride, oldest dropped first.
    let many: Vec<BotDM> = (0..DM_RESULTS_IN_CONTEXT + 2)
        .map(|i| {
            sample_dm(
                "b-one",
                "Two",
                DmStatus::Replied,
                Some(&format!("result {i}")),
                now - 100 + i as i64,
            )
        })
        .collect();
    let block = dm_results_block(&many, "b-one", now);
    assert!(!block.contains("result 0"), "oldest dropped: {block}");
    assert!(!block.contains("result 1"), "second-oldest dropped: {block}");
    assert!(block.contains("result 2"), "{block}");
    assert!(
        block.contains(&format!("result {}", DM_RESULTS_IN_CONTEXT + 1)),
        "newest kept: {block}"
    );
}

#[test]
fn dm_results_reach_the_sender_via_group_context_prefix() {
    let (state, b1, b2, gid) = state_with_group(Arc::new(NoHarness));
    let dm = state
        .storage
        .create_bot_dm(
            Some(&gid),
            &b1,
            "One",
            &b2,
            "Two",
            "Find the free USD/VND API endpoint",
            "",
            1,
            None,
        )
        .unwrap();
    state
        .storage
        .resolve_bot_dm(&dm.id, Some("https://open.er-api.com/v6/latest/USD"), DmStatus::Replied)
        .unwrap();
    // The sender's next group turn sees the result in its prefix…
    let prefix = group_context_prefix(&state, &gid, &b1, None);
    assert!(
        prefix.contains("Two replied to you: https://open.er-api.com/v6/latest/USD"),
        "sender prefix carries its DM result: {prefix}"
    );
    // …and no other member's prefix does.
    let other = group_context_prefix(&state, &gid, &b2, None);
    assert!(
        !other.contains("open.er-api.com"),
        "DM result stays between the pair: {other}"
    );
}

#[tokio::test]
async fn dm_without_group_context_gets_no_group_entry() {
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;

    // "Three" exists globally but is NOT a member of the group, so
    // One's DM to Three is a global DM: no group entry may appear.
    let (state, b1, _b2, gid) = state_with_group(Arc::new(EchoHarness));
    let b3 = state.storage.create_bot(new_bot("Three")).unwrap();
    let _ = b3;
    let group = state.storage.get_bot_group(&gid).unwrap();
    let out = with_dm_scope(&state, &group, &b1, "One", None, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Three",
                "task": "Summarize the attached launch notes into three bullets",
                "context": "",
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(true));
    // The DM landed in the global inbox, replied — and the group
    // record gained nothing at all.
    let global = state.storage.list_global_dms();
    assert_eq!(global.len(), 1);
    assert_eq!(global[0].status.as_str(), "replied");
    assert!(state.storage.list_bot_dms(&gid).is_empty());
    assert!(dm_markers(&state, &gid).is_empty());
    assert!(state.storage.list_bot_group_messages(&gid).is_empty());
    // The seam itself refuses a group-less completion too.
    assert!(!record_dm_coordination(
        &state,
        None,
        &global[0].id,
        "One",
        "Three",
        &DmStatus::Replied,
        Some("done"),
    ));
}

// ---------------------------------------------------------------------------
// Cold DMs — a bot opening a NEW DM thread from a non-group turn
// (1:1 chat, channel, routine). The guards beyond the group path:
// send-side secret shield, per-bot/per-pair daily caps, and the
// admission audit for routine-origin initiations.
// ---------------------------------------------------------------------------

/// State with two bots and NO group: any DM between them is cold.
fn state_two_bots_no_group(harness: Arc<dyn Harness>) -> (AppState, String, String) {
    let state = test_state(harness);
    let b1 = state.storage.create_bot(new_bot("One")).unwrap();
    let b2 = state.storage.create_bot(new_bot("Two")).unwrap();
    (state, b1.id, b2.id)
}

#[tokio::test]
async fn cold_dm_opens_delivers_and_reply_round_trips() {
    use crate::groups::dm::DmOrigin;
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;

    let (state, b1, b2) = state_two_bots_no_group(Arc::new(EchoHarness));

    // Sync cold DM from a plain 1:1 turn scope.
    let out = with_cold_dm_scope(&state, &b1, "One", DmOrigin::Direct, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "Write a haiku about deployment pipelines, three lines",
                "context": "For the release notes",
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(true), "cold DM completes: {out}");
    let reply = out["reply"].as_str().unwrap_or_default().to_string();
    assert!(reply.contains("echo from turn"), "reply round-trips: {out}");

    // The DM is a global (group-less) row at depth 1, replied.
    let global = state.storage.list_global_dms();
    assert_eq!(global.len(), 1);
    assert_eq!(global[0].group_id, None);
    assert_eq!(global[0].from_bot_id, b1);
    assert_eq!(global[0].to_bot_id, b2);
    assert_eq!(global[0].depth, 1);
    assert_eq!(global[0].status.as_str(), "replied");
    assert_eq!(global[0].reply.as_deref(), Some(reply.as_str()));

    // Async cold DM: delivered in the background, reply lands in the
    // DM thread.
    let out = with_cold_dm_scope(&state, &b1, "One", DmOrigin::Direct, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "List two risks of a Friday deploy, one line each",
                "async": true,
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(true), "async cold DM accepted: {out}");
    assert!(out["dm_id"].as_str().is_some(), "async returns dm_id: {out}");
    let mut replied = false;
    for _ in 0..100 {
        let dms = state.storage.list_global_dms();
        if dms.len() == 2 && dms.iter().all(|d| d.status.as_str() == "replied") {
            replied = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(replied, "async cold DM reply lands in the thread");
}

// ---------------------------------------------------------------------------
// Assignment ack — the recipient confirms take-up exactly once,
// when its turn actually starts (never at queue time, never for
// chatter), durably on the DM row.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn dm_ack_fires_when_recipient_takes_up_group_work() {
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;

    let (state, b1, _b2, gid) = state_with_group(Arc::new(EchoHarness));
    let group = state.storage.get_bot_group(&gid).unwrap();
    let out = with_dm_scope(&state, &group, &b1, "One", None, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "Summarize the attached launch notes into three bullets",
                "context": "Launch is next Tuesday",
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(true));

    // The DM row carries exactly one ack: it restates the assignment
    // and names the assigner, with a timestamp.
    let dms = state.storage.list_bot_dms(&gid);
    assert_eq!(dms.len(), 1);
    let ack = dms[0].ack_text.as_deref().expect("work DM is acked");
    assert!(ack.contains("One"), "ack names the assigner: {ack}");
    assert!(
        ack.contains("Summarize the attached launch notes"),
        "ack restates the assignment: {ack}"
    );
    assert!(dms[0].ack_at.is_some(), "ack is timestamped");

    // The group marker mirrors the same single ack (one segment).
    let markers = dm_markers(&state, &gid);
    assert_eq!(markers.len(), 1);
    assert_eq!(
        markers[0].text.matches(DM_ACK_SEGMENT_OPENER).count(),
        1,
        "exactly one ack segment on the marker: {}",
        markers[0].text
    );
    assert!(markers[0].text.contains(ack), "marker carries the ack text");

    // A re-delivery / restart re-claim is refused and the FIRST
    // ack stands untouched.
    assert!(!state
        .storage
        .record_bot_dm_ack(&dms[0].id, "a second ack", 9_999_999)
        .unwrap());
    let after = state.storage.list_bot_dms(&gid);
    assert_eq!(after[0].ack_text.as_deref(), Some(ack));
    assert_eq!(after[0].ack_at, dms[0].ack_at);
}

#[tokio::test]
async fn dm_ack_not_posted_at_prepare_time_only_at_take_up() {
    use crate::groups::dm::DmOrigin;

    let (state, b1, _b2, _gid) = state_with_group(Arc::new(EchoHarness));
    let executor = GroupDmExecutor {
        state: state.clone(),
    };
    let ctx = crate::groups::dm::DmContext {
        group_id: None,
        from_bot_id: b1.clone(),
        from_bot_name: "One".to_string(),
        depth: 0,
        chain: vec![b1.clone()],
        reply_to_msg_id: None,
        origin: DmOrigin::Direct,
        origin_request: None,
        strength: crate::groups::dm::DmStrength::OwnerInstructed,
        executor: Arc::new(GroupDmExecutor {
            state: state.clone(),
        }),
    };
    // Prepare = validated + persisted as pending (queued). No ack yet.
    let prepared = executor
        .prepare_dm(&ctx, "Two", "Write a haiku about deployment pipelines", "")
        .await
        .expect("prepare");
    let dm_id = prepared.dm_id.clone();
    let queued = state.storage.list_global_dms();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].status.as_str(), "pending");
    assert!(
        queued[0].ack_text.is_none(),
        "a merely-queued assignment is not acked"
    );
    // Take-up: the recipient's turn actually starts → the ack lands.
    executor
        .run_prepared_dm(prepared)
        .await
        .expect("recipient turn runs");
    let done = state.storage.list_global_dms();
    assert_eq!(done[0].id, dm_id);
    assert_eq!(done[0].status.as_str(), "replied");
    assert!(
        done[0].ack_text.is_some(),
        "ack fires when the recipient takes up the work"
    );
}

#[tokio::test]
async fn dm_ack_never_for_chatter_assignments() {
    use crate::groups::dm::DmOrigin;
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;

    let (state, b1, _b2) = state_two_bots_no_group(Arc::new(EchoHarness));
    // A thanks/praise DM passes DM validation (specific enough not
    // to be "vague") but is not work — it must complete with NO ack.
    let out = with_cold_dm_scope(&state, &b1, "One", DmOrigin::Direct, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "cảm ơn bạn nhiều nhé, làm tốt lắm",
                "context": "",
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(true), "chatter DM still delivers: {out}");
    let dms = state.storage.list_global_dms();
    assert_eq!(dms.len(), 1);
    assert_eq!(dms[0].status.as_str(), "replied");
    assert!(
        dms[0].ack_text.is_none(),
        "chatter is never acknowledged: {:?}",
        dms[0].ack_text
    );
    assert!(dms[0].ack_at.is_none());
}

#[tokio::test]
async fn dm_ack_fires_for_async_take_up_too() {
    use crate::groups::dm::DmOrigin;
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;

    let (state, b1, _b2) = state_two_bots_no_group(Arc::new(EchoHarness));
    let out = with_cold_dm_scope(&state, &b1, "One", DmOrigin::Direct, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "List two risks of a Friday deploy, one line each",
                "async": true,
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(true));
    // The background worker acks when IT starts, not when the
    // sender's call returned — poll for the ack to land.
    let mut acked = false;
    for _ in 0..100 {
        let dms = state.storage.list_global_dms();
        if dms.len() == 1 && dms[0].ack_text.is_some() {
            acked = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(acked, "async recipient acks at take-up");
}

// ---------------------------------------------------------------------------
// Recipient self-verification + mandate by strength — the DM
// recipient turn carries the ORIGINAL request verbatim (the
// sender's task labelled as the routing note, not the source) and,
// for inferred-origin chains only, the scope-narrowing mandate
// block in its system prompt.
// ---------------------------------------------------------------------------

/// Harness double recording every turn's (bot_id, prompt, system).
struct DmPromptCaptureHarness {
    turns: Arc<Mutex<Vec<(String, String, String)>>>,
}

impl Harness for DmPromptCaptureHarness {
    fn is_configured(&self) -> bool {
        true
    }

    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        self.turns.lock().unwrap().push((
            req.bot_id.clone().unwrap_or_default(),
            req.prompt.clone(),
            req.system_prompt.clone().unwrap_or_default(),
        ));
        Box::pin(async move {
            Ok(TurnResult {
                reply: "recipient reply".to_string(),
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

#[tokio::test]
async fn dm_recipient_turn_carries_original_and_mandate_for_inferred_origin() {
    use crate::groups::dm::DmOrigin;
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;

    let turns = Arc::new(Mutex::new(Vec::new()));
    let (state, b1, b2) = state_two_bots_no_group(Arc::new(DmPromptCaptureHarness {
        turns: turns.clone(),
    }));
    // A routine-origin turn (inferred strength) whose root text is
    // the routine's instruction, delegating a piece by cold DM.
    let original = "Every morning, check the staging server and warn me before its disk fills up";
    let out = with_cold_dm_scope_origin(
        &state,
        &b1,
        "One",
        DmOrigin::Routine,
        Some(original.to_string()),
        async {
            DmBot
                .execute(json!({
                    "to_bot_name": "Two",
                    "task": "Check the staging server disk usage and report the percentage",
                    "context": "",
                }))
                .await
                .unwrap()
        },
    )
    .await;
    assert_eq!(out["ok"], json!(true), "routine cold DM completes: {out}");

    let turns = turns.lock().unwrap();
    let (_, prompt, system) = turns
        .iter()
        .find(|(bot, _, _)| bot == &b2)
        .expect("recipient turn ran");
    // Self-verification package: the ORIGINAL request rides verbatim…
    assert!(prompt.contains(original), "original verbatim in recipient prompt: {prompt}");
    // …the sender's task is labelled as not-the-source…
    assert!(
        prompt.contains("not the source request"),
        "routing note labelled: {prompt}"
    );
    // …and the self-check rule is present.
    assert!(prompt.contains("TỰ KIỂM CHỨNG"), "self-verification rule: {prompt}");
    // Mandate by strength: inferred origin → the narrowing block is
    // in the recipient's SYSTEM prompt, embedding the assignment.
    assert!(system.contains("SCOPE LIMIT"), "mandate block present: {system}");
    assert!(system.contains("INFERRED ORIGIN"), "mandate labels origin: {system}");
    assert!(
        system.contains("Check the staging server disk usage"),
        "mandate embeds the assignment verbatim: {system}"
    );
    assert!(
        system.contains("payment-shaped"),
        "mandate carries the stop-and-report list: {system}"
    );
}

#[tokio::test]
async fn dm_recipient_turn_for_direct_owner_origin_has_no_mandate_block() {
    use crate::groups::dm::DmOrigin;
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;

    let turns = Arc::new(Mutex::new(Vec::new()));
    let (state, b1, b2) = state_two_bots_no_group(Arc::new(DmPromptCaptureHarness {
        turns: turns.clone(),
    }));
    // The owner's own 1:1 instruction (direct strength) delegating
    // by cold DM — e.g. the Primary Bot pattern.
    let original = "Please get me a one-page summary of the Q3 report, revenue table kept as-is";
    let out = with_cold_dm_scope_origin(
        &state,
        &b1,
        "One",
        DmOrigin::Direct,
        Some(original.to_string()),
        async {
            DmBot
                .execute(json!({
                    "to_bot_name": "Two",
                    "task": "Summarize the Q3 report into one page, keep the revenue table",
                    "context": "",
                }))
                .await
                .unwrap()
        },
    )
    .await;
    assert_eq!(out["ok"], json!(true), "direct cold DM completes: {out}");

    let turns = turns.lock().unwrap();
    let (_, prompt, system) = turns
        .iter()
        .find(|(bot, _, _)| bot == &b2)
        .expect("recipient turn ran");
    // Self-verification still applies on direct turns…
    assert!(prompt.contains(original), "original verbatim: {prompt}");
    assert!(prompt.contains("not the source request"), "routing note labelled: {prompt}");
    assert!(prompt.contains("TỰ KIỂM CHỨNG"), "self-verification rule: {prompt}");
    // …but NO mandate narrowing: the owner instructed this directly.
    assert!(
        !system.contains("SCOPE LIMIT"),
        "no mandate block on a direct owner turn: {system}"
    );
    assert!(!system.contains("INFERRED ORIGIN"));
}

/// Test double: answers every turn with the canned echo, but only
/// after `delay` — lets a test outlive the sync DM caller timeout.
struct DelayedEchoHarness {
    delay: std::time::Duration,
}

impl Harness for DelayedEchoHarness {
    fn is_configured(&self) -> bool {
        true
    }

    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        let reply = format!(
            "echo from turn: {}",
            req.prompt.chars().take(24).collect::<String>()
        );
        let delay = self.delay;
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            Ok(TurnResult {
                reply,
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

/// Regression (live-observed): the sync DM caller in tools/dm.rs
/// enforces its timeout by DROPPING the send future. When the
/// recipient's turn ran inline in that future, the drop aborted the
/// turn mid-flight and the persisted DM row stayed `pending` forever
/// (no terminal status, no sweep). The recipient turn now runs in a
/// detached worker, so a caller drop must not strand the row: it
/// still resolves to `replied` with the recipient's answer.
#[tokio::test]
async fn sync_dm_caller_timeout_drop_still_resolves_replied() {
    use crate::groups::dm::DmOrigin;
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;

    let (state, b1, _b2) = state_two_bots_no_group(Arc::new(DelayedEchoHarness {
        delay: std::time::Duration::from_millis(400),
    }));

    // Mirror production: an outer timeout drops the whole tool
    // future after 50ms while the recipient needs 400ms to answer.
    let dropped = with_cold_dm_scope(&state, &b1, "One", DmOrigin::Direct, async {
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            DmBot.execute(json!({
                "to_bot_name": "Two",
                "task": "Write a haiku about deployment pipelines, three lines",
                "context": "For the release notes",
            })),
        )
        .await
    })
    .await;
    assert!(dropped.is_err(), "caller must lose patience and drop");

    let mut reply = None;
    for _ in 0..150 {
        let dms = state.storage.list_global_dms();
        if dms.len() == 1 && dms[0].status.as_str() == "replied" {
            reply = dms[0].reply.clone();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let reply = reply.expect("DM must resolve to replied after a caller drop");
    assert!(
        reply.contains("echo from turn"),
        "recipient reply persisted: {reply}"
    );
}

/// The detached worker's own leash is the second completion path:
/// a recipient that never answers resolves the row to `timeout`
/// (with the outcome reported on the channel), never `pending`.
#[tokio::test]
async fn detached_dm_worker_leash_resolves_timeout() {
    use crate::groups::dm::{DmOrigin, DM_CONTEXT};

    let (state, b1, _b2) = state_two_bots_no_group(Arc::new(DelayedEchoHarness {
        delay: std::time::Duration::from_secs(60),
    }));
    let executor = GroupDmExecutor {
        state: state.clone(),
    };
    let (dm_id, rx) = with_cold_dm_scope(&state, &b1, "One", DmOrigin::Direct, async {
        let ctx = DM_CONTEXT
            .try_with(|c| c.clone())
            .expect("DM_CONTEXT set inside cold scope");
        let prepared = executor
            .prepare_dm(
                &ctx,
                "Two",
                "Write a haiku about deployment pipelines, three lines",
                "",
            )
            .await
            .expect("prepare_dm");
        let id = prepared.dm_id.clone();
        let rx = executor.spawn_prepared_dm(prepared, std::time::Duration::from_millis(200));
        (id, rx)
    })
    .await;
    let outcome = rx.await.expect("worker reports an outcome");
    assert!(outcome.is_err(), "leash expiry is an error: {outcome:?}");
    let dms = state.storage.list_global_dms();
    assert_eq!(dms.len(), 1);
    assert_eq!(dms[0].id, dm_id);
    assert_eq!(dms[0].status.as_str(), "timeout");
}

#[tokio::test]
async fn cold_dm_daily_caps_stop_a_volley() {
    use crate::groups::dm::{DmOrigin, COLD_DM_DAILY_LIMIT_PER_BOT, COLD_DM_DAILY_LIMIT_PER_PAIR};
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;

    let (state, b1, b2) = state_two_bots_no_group(Arc::new(EchoHarness));
    // Seed today's pair budget full: One → Two cold initiations.
    for _ in 0..COLD_DM_DAILY_LIMIT_PER_PAIR {
        state
            .storage
            .create_bot_dm(
                None,
                &b1,
                "One",
                &b2,
                "Two",
                "Earlier cold task from today",
                "",
                1,
                None,
            )
            .unwrap();
    }
    let out = with_cold_dm_scope(&state, &b1, "One", DmOrigin::Direct, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "One more cold task beyond the pair budget",
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(false), "pair cap refuses: {out}");
    assert!(
        out["error"].as_str().unwrap_or_default().contains("per pair"),
        "pair-cap reason: {out}"
    );
    // The refused DM was never persisted.
    assert_eq!(
        state.storage.list_global_dms().len() as i64,
        COLD_DM_DAILY_LIMIT_PER_PAIR
    );

    // Per-bot cap: spread initiations across four other bots (each
    // pair under its own cap) until the sender's day is full, then a
    // DM to a fifth, fresh bot is refused by the per-bot cap.
    let (state, b1, _b2) = state_two_bots_no_group(Arc::new(EchoHarness));
    let others: Vec<String> = ["Three", "Four", "Five", "Six"]
        .iter()
        .map(|n| state.storage.create_bot(new_bot(n)).unwrap().id)
        .collect();
    for oid in &others {
        for _ in 0..COLD_DM_DAILY_LIMIT_PER_PAIR {
            state
                .storage
                .create_bot_dm(None, &b1, "One", oid, "Peer", "Seeded cold task", "", 1, None)
                .unwrap();
        }
    }
    assert_eq!(
        state.storage.list_global_dms().len() as i64,
        COLD_DM_DAILY_LIMIT_PER_BOT
    );
    let b7 = state.storage.create_bot(new_bot("Seven")).unwrap();
    let _ = b7;
    let out = with_cold_dm_scope(&state, &b1, "One", DmOrigin::Direct, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Seven",
                "task": "A cold task beyond the sender daily budget",
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(false), "per-bot cap refuses: {out}");
    assert!(
        out["error"]
            .as_str()
            .unwrap_or_default()
            .contains("per bot per day"),
        "per-bot-cap reason: {out}"
    );
    assert_eq!(
        state.storage.list_global_dms().len() as i64,
        COLD_DM_DAILY_LIMIT_PER_BOT
    );
}

#[tokio::test]
async fn cold_dm_with_planted_secret_is_refused_and_recorded_metadata_only() {
    use crate::groups::dm::DmOrigin;
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;
    let _guard = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());

    const SECRET: &str = "<redacted>";
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("providers.json"),
        format!(r#"{{"providers":{{"openai":{{"api_key":"{SECRET}"}}}}}}"#),
    )
    .unwrap();
    let prev_home = std::env::var("BOOM_HOME").ok();
    unsafe { std::env::set_var("BOOM_HOME", home.path()) };
    crate::security::refresh_shield();
    assert_eq!(
        crate::security::shield().first_hit(SECRET),
        Some(crate::security::StoreClass::ProviderKey),
        "fixture shield must track the planted provider key"
    );

    let (state, b1, _b2) = state_two_bots_no_group(Arc::new(EchoHarness));
    let out = with_cold_dm_scope(&state, &b1, "One", DmOrigin::Direct, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": format!("Use this API key {SECRET} to call the metrics endpoint and report the totals"),
                "context": "",
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(false), "shield refuses the send: {out}");
    let err = out["error"].as_str().unwrap_or_default().to_string();
    assert!(err.contains("NOT sent"), "refusal reason: {out}");
    assert!(!err.contains(SECRET), "error must not echo the secret");
    // Nothing delivered — but the refusal itself is on the ledger
    // as a metadata-only blocked record: who tried, to whom, when,
    // and the shield's class label. The blocked text is nowhere on
    // the record (task/context empty by design).
    let dms = state.storage.list_global_dms();
    assert_eq!(dms.len(), 1, "exactly one refusal record: {dms:?}");
    let rec = &dms[0];
    assert_eq!(rec.status, crate::groups::dm::DmStatus::Blocked);
    assert_eq!(rec.from_bot_id, b1);
    assert_eq!(rec.to_bot_id, _b2);
    assert_eq!(rec.from_bot_name, "One");
    assert_eq!(rec.to_bot_name, "Two");
    assert_eq!(rec.block_class.as_deref(), Some("provider_key"));
    assert_eq!(rec.block_origin.as_deref(), Some("direct"));
    assert!(rec.task.is_empty(), "blocked text must not persist: {rec:?}");
    assert!(rec.context.is_empty(), "blocked context must not persist");
    assert!(rec.reply.is_none());
    let rec_json = serde_json::to_string(rec).unwrap();
    assert!(
        !rec_json.contains(SECRET),
        "refusal record leaked the secret: {rec_json}"
    );
    // The blocked attempt still spends cold-DM budget (bot + pair).
    let day_start = crate::server::state::now_epoch() / 86_400 * 86_400;
    assert_eq!(
        state.storage.count_cold_dm_initiations(&b1, None, day_start),
        1
    );
    assert_eq!(
        state
            .storage
            .count_cold_dm_initiations(&b1, Some(&_b2), day_start),
        1
    );
    // The interception is audited label-only on the dm_send surface.
    let audit = std::fs::read_to_string(home.path().join("approval-decisions.jsonl"))
        .unwrap_or_default();
    assert!(audit.contains("\"secret_egress\""), "audit: {audit}");
    assert!(audit.contains("\"dm_send\""), "audit: {audit}");
    assert!(!audit.contains(SECRET), "audit leaked: {audit}");

    match prev_home {
        Some(h) => unsafe { std::env::set_var("BOOM_HOME", h) },
        None => unsafe { std::env::remove_var("BOOM_HOME") },
    }
    crate::security::refresh_shield();
}

#[tokio::test]
async fn cold_dm_blocked_attempt_spends_the_pair_budget() {
    use crate::groups::dm::{DmOrigin, COLD_DM_DAILY_LIMIT_PER_PAIR};
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;
    let _guard = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());

    const SECRET: &str = "sk-FAKEpairbudget00000000000000000000000000001";
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("providers.json"),
        format!(r#"{{"providers":{{"openai":{{"api_key":"{SECRET}"}}}}}}"#),
    )
    .unwrap();
    let prev_home = std::env::var("BOOM_HOME").ok();
    unsafe { std::env::set_var("BOOM_HOME", home.path()) };
    crate::security::refresh_shield();
    assert_eq!(
        crate::security::shield().first_hit(SECRET),
        Some(crate::security::StoreClass::ProviderKey),
        "fixture shield must track the planted provider key"
    );

    let (state, b1, b2) = state_two_bots_no_group(Arc::new(EchoHarness));
    // Seed the pair budget to one below the cap with clean DMs.
    for _ in 0..COLD_DM_DAILY_LIMIT_PER_PAIR - 1 {
        state
            .storage
            .create_bot_dm(None, &b1, "One", &b2, "Two", "Earlier cold task from today", "", 1, None)
            .unwrap();
    }
    // A shield-blocked attempt: refused, recorded — and it spends
    // the last pair slot.
    let out = with_cold_dm_scope(&state, &b1, "One", DmOrigin::Direct, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": format!("Use this API key {SECRET} to call the metrics endpoint and report the totals"),
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(false), "shield refuses: {out}");
    assert_eq!(
        state.storage.list_global_dms().len() as i64,
        COLD_DM_DAILY_LIMIT_PER_PAIR,
        "seeded (cap-1) + exactly one refusal record"
    );
    // The next CLEAN DM now hits the pair cap — the refusal record
    // counted, so recording it opened no way around the caps. And
    // the cap refusal itself persists nothing further.
    let out = with_cold_dm_scope(&state, &b1, "One", DmOrigin::Direct, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "A perfectly clean follow-up task for the pair",
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(false), "pair cap refuses: {out}");
    assert!(
        out["error"].as_str().unwrap_or_default().contains("per pair"),
        "pair-cap reason: {out}"
    );
    assert_eq!(
        state.storage.list_global_dms().len() as i64,
        COLD_DM_DAILY_LIMIT_PER_PAIR
    );

    match prev_home {
        Some(h) => unsafe { std::env::set_var("BOOM_HOME", h) },
        None => unsafe { std::env::remove_var("BOOM_HOME") },
    }
    crate::security::refresh_shield();
}

#[tokio::test]
async fn cold_dm_blocked_secret_never_reaches_the_store_files() {
    use crate::groups::dm::DmOrigin;
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;
    let _guard = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());

    const SECRET: &str = "sk-FAKEfilescan0000000000000000000000000000002";
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("providers.json"),
        format!(r#"{{"providers":{{"openai":{{"api_key":"{SECRET}"}}}}}}"#),
    )
    .unwrap();
    let prev_home = std::env::var("BOOM_HOME").ok();
    unsafe { std::env::set_var("BOOM_HOME", home.path()) };
    crate::security::refresh_shield();
    assert_eq!(
        crate::security::shield().first_hit(SECRET),
        Some(crate::security::StoreClass::ProviderKey),
        "fixture shield must track the planted provider key"
    );

    // File-backed storage (boom.db + WAL sidecars) in the same home.
    let db = crate::storage::Storage::open(&home.path().join("boom.db")).unwrap();
    let mut state = test_state(Arc::new(EchoHarness));
    state.storage = Arc::new(crate::storage::SqliteStorage::new(db));
    let b1 = state.storage.create_bot(new_bot("One")).unwrap();
    let b2 = state.storage.create_bot(new_bot("Two")).unwrap();

    let out = with_cold_dm_scope(&state, &b1.id, "One", DmOrigin::Direct, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": format!("Use this API key {SECRET} to call the metrics endpoint and report the totals"),
                "context": format!("Background: the key is {SECRET}"),
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(false), "shield refuses the send: {out}");
    let dms = state.storage.list_global_dms();
    assert_eq!(dms.len(), 1, "one refusal record: {dms:?}");
    assert_eq!(dms[0].status, crate::groups::dm::DmStatus::Blocked);
    assert_eq!(dms[0].to_bot_id, b2.id);

    // The hard negative: scan EVERY file in the home except the
    // planted providers.json — the secret bytes must appear
    // nowhere: not in boom.db, not in its WAL/SHM sidecars, not in
    // the shield's audit log.
    let needle = SECRET.as_bytes();
    let mut scanned = 0usize;
    for entry in std::fs::read_dir(home.path()).unwrap() {
        let path = entry.unwrap().path();
        if !path.is_file() || path.file_name().unwrap() == "providers.json" {
            continue;
        }
        let bytes = std::fs::read(&path).unwrap();
        scanned += 1;
        assert!(
            !bytes.windows(needle.len()).any(|w| w == needle),
            "secret leaked into store file {}",
            path.display()
        );
    }
    assert!(
        scanned >= 2,
        "expected at least the db and the audit log to scan, got {scanned}"
    );
    // Sanity: the planted file DOES contain the secret, so the
    // byte scan above is capable of finding it.
    let planted = std::fs::read(home.path().join("providers.json")).unwrap();
    assert!(planted.windows(needle.len()).any(|w| w == needle));

    drop(state);
    match prev_home {
        Some(h) => unsafe { std::env::set_var("BOOM_HOME", h) },
        None => unsafe { std::env::remove_var("BOOM_HOME") },
    }
    crate::security::refresh_shield();
}

#[tokio::test]
async fn cold_dm_from_routine_is_admission_audited() {
    use crate::groups::dm::{DmOrigin, COLD_DM_DAILY_LIMIT_PER_PAIR};
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    use crate::tools::dm::DmBot;
    use crate::tools::Tool as _;
    // BOOM_HOME is process-global: serialize with the shield tests
    // that flip it.
    let _guard = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tempfile::tempdir().unwrap();
    let prev_home = std::env::var("BOOM_HOME").ok();
    unsafe { std::env::set_var("BOOM_HOME", home.path()) };

    let (state, b1, b2) = state_two_bots_no_group(Arc::new(EchoHarness));

    // Admitted: a routine-origin cold DM lands AND is recorded.
    let out = with_cold_dm_scope(&state, &b1, "One", DmOrigin::Routine, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "Check the nightly report totals and confirm they match",
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(true), "routine cold DM works: {out}");
    let records = crate::server::admission::recent_decisions_at(home.path(), Some(&b1), 10);
    let admitted = records
        .iter()
        .find(|r| r.source == "cold_dm" && r.decision == "admitted")
        .expect("admitted cold DM is admission-audited");
    assert_eq!(admitted.sender_kind, "bot");
    assert_eq!(admitted.channel, "dm");
    let dm_id = state.storage.list_global_dms()[0].id.clone();
    assert_eq!(admitted.ticket_id, dm_id);

    // Blocked: with the pair budget full, a routine-origin attempt
    // is refused AND the refusal is recorded as ignored.
    for _ in 0..COLD_DM_DAILY_LIMIT_PER_PAIR {
        state
            .storage
            .create_bot_dm(None, &b1, "One", &b2, "Two", "Seeded cold task", "", 1, None)
            .unwrap();
    }
    let out = with_cold_dm_scope(&state, &b1, "One", DmOrigin::Routine, async {
        DmBot
            .execute(json!({
                "to_bot_name": "Two",
                "task": "Another routine cold task beyond the pair budget",
            }))
            .await
            .unwrap()
    })
    .await;
    assert_eq!(out["ok"], json!(false), "cap still refuses: {out}");
    let records = crate::server::admission::recent_decisions_at(home.path(), Some(&b1), 10);
    assert!(
        records
            .iter()
            .any(|r| r.source == "cold_dm" && r.decision == "ignored"),
        "blocked routine cold DM is admission-audited as ignored: {records:?}"
    );

    match prev_home {
        Some(h) => unsafe { std::env::set_var("BOOM_HOME", h) },
        None => unsafe { std::env::remove_var("BOOM_HOME") },
    }
}

#[test]
fn history_blocks_diet_keeps_newest_verbatim_and_digests_older() {
    // The composition fixture behind the 2026-11-13 ~101k-token
    // group call: a full 20-message window at the 2000-char
    // per-message cap. BEFORE the diet (measured on the old
    // rendering): group block 40,291 chars, 1:1 block 40,914 chars.
    let text = "x".repeat(2000);
    let messages: Vec<BotGroupMessage> = (0..20)
        .map(|i| gmsg(&format!("m{i:02}"), "b1", "BotAlpha", &text))
        .collect();
    let block = format_group_history_block(&messages, None);
    // AFTER: digests for the older 12 + verbatim newest 8.
    assert!(
        block.chars().count() < 20_000,
        "group block after diet: {} chars",
        block.chars().count()
    );
    // Nothing dropped: all 20 window members still have a line.
    assert_eq!(block.matches("BotAlpha: ").count(), 20);
    // The newest message rides verbatim (its full 2000 chars).
    assert!(block.contains(&"x".repeat(2000)));
    // An older message is a one-line digest with the omission mark.
    assert!(block.contains("(older messages are condensed to one line each)"));

    // Same diet on the 1:1/channel history block.
    let history: Vec<crate::server::state::SessionMessage> = (0..21)
        .map(|i| crate::server::state::SessionMessage {
            id: i as i64,
            role: if i % 2 == 0 { "user".into() } else { "assistant".into() },
            content: text.clone(),
            created_at: 1_700_000_000 + i as i64 * 60,
        })
        .collect();
    let block = super::super::bots::build_history_block(&history, 20);
    assert!(
        block.chars().count() < 21_000,
        "1:1 block after diet: {} chars",
        block.chars().count()
    );
    assert!(block.contains(&"x".repeat(2000)), "newest rides verbatim");
    assert!(block.contains("(older messages are condensed to one line each)"));
}

#[test]
fn group_history_digest_line_collapses_and_marks_omission() {
    let line = group_history_digest_line("Coder", "first line\nsecond   line with spaces");
    assert_eq!(line, "Coder: first line second line with spaces");
    let long = "y".repeat(500);
    let line = group_history_digest_line("Coder", &long);
    assert!(line.ends_with('…'));
    assert_eq!(line.chars().count(), "Coder: ".len() + GROUP_HISTORY_DIGEST_CHARS + 1);
    // A mention at the head of an older message survives digesting.
    let line = group_history_digest_line("User", "@Coder please fix the parser bug in module x");
    assert!(line.contains("@Coder"));
}

// ---------------------------------------------------------------------------
// Closed learning loop in GROUP turns. Group turns used to resolve
// their context with no query, so a bot's learned lessons never
// reached a group prompt (the learning wave's documented follow-up).
// These tests pin the wiring per flow: each responding bot's OWN
// active lessons, ranked against that turn's text, ride in the
// volatile tail of its base prompt — never a teammate's lessons,
// never an irrelevant one, always within the inject caps.
// ---------------------------------------------------------------------------

/// RAII temp `$BOOM_HOME`: the lessons store is file-backed under
/// BOOM_HOME, so route-level lesson tests point it at a scratch dir
/// for the whole test and restore the previous value on drop. BOTH
/// env locks are held for the whole test: `SHIELD_ENV_LOCK` is this
/// module's own serialization for BOOM_HOME mutators (the images
/// test and the F2 shield test flip the var under it — holding only
/// the connectors' lock let them yank the home mid-flight, which
/// made these tests fail in batch while passing isolated), and
/// `TEST_ENV_LOCK` covers the connectors family on full-suite runs.
struct LessonsHome {
    _shield_guard: std::sync::MutexGuard<'static, ()>,
    _env_guard: tokio::sync::MutexGuard<'static, ()>,
    dir: tempfile::TempDir,
    prev_home: Option<String>,
}

impl LessonsHome {
    async fn new() -> Self {
        let shield_guard = crate::security::secret_shield::SHIELD_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let env_guard = crate::connectors::TEST_ENV_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let prev_home = std::env::var("BOOM_HOME").ok();
        std::env::set_var("BOOM_HOME", dir.path());
        Self {
            _shield_guard: shield_guard,
            _env_guard: env_guard,
            dir,
            prev_home,
        }
    }

    fn lessons_path(&self) -> std::path::PathBuf {
        self.dir.path().join("bot_lessons.json")
    }

    /// Seed one ACTIVE owner-correction lesson for `bot_id`.
    fn seed(&self, bot_id: &str, text: &str, tags: &[&str]) {
        let new = crate::tools::lessons::NewLesson {
            text: text.to_string(),
            kind: crate::tools::lessons::LessonKind::OwnerCorrection,
            source: "session:test".to_string(),
            tags: tags.iter().map(|s| s.to_string()).collect(),
        };
        crate::tools::lessons::add_lesson_at(
            &self.lessons_path(),
            bot_id,
            &new,
            &crate::security::secret_shield::SecretShield::empty(),
        )
        .unwrap();
    }
}

impl Drop for LessonsHome {
    fn drop(&mut self) {
        match &self.prev_home {
            Some(v) => std::env::set_var("BOOM_HOME", v),
            None => std::env::remove_var("BOOM_HOME"),
        }
    }
}

/// Harness double that records every turn's (bot_id, prompt,
/// system_prompt) so tests can prove exactly what each bot was
/// shown, then answers with a canned reply. When `triage_reply` is
/// set, a chief triage turn (prompt marker "Triage this now") gets
/// that reply instead — used to drive a handoff.
struct PromptCaptureHarness {
    seen: Arc<Mutex<Vec<(Option<String>, String, String)>>>,
    triage_reply: Option<String>,
}

impl Harness for PromptCaptureHarness {
    fn is_configured(&self) -> bool {
        true
    }

    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        let seen = self.seen.clone();
        let reply = if req.prompt.contains("Triage this now") {
            self.triage_reply
                .clone()
                .unwrap_or_else(|| "captured reply".to_string())
        } else {
            "captured reply".to_string()
        };
        Box::pin(async move {
            seen.lock().unwrap().push((
                req.bot_id.clone(),
                req.prompt.clone(),
                req.system_prompt.clone().unwrap_or_default(),
            ));
            Ok(TurnResult {
                reply,
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

fn capture_harness(
    triage_reply: Option<String>,
) -> (Arc<dyn Harness>, Arc<Mutex<Vec<(Option<String>, String, String)>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let harness: Arc<dyn Harness> = Arc::new(PromptCaptureHarness {
        seen: seen.clone(),
        triage_reply,
    });
    (harness, seen)
}

/// The system prompt of the captured turn run as `bot_id` whose user
/// prompt contains `prompt_marker`.
fn captured_sys<'a>(
    seen: &'a [(Option<String>, String, String)],
    bot_id: &str,
    prompt_marker: &str,
) -> &'a str {
    seen.iter()
        .find(|(b, p, _)| b.as_deref() == Some(bot_id) && p.contains(prompt_marker))
        .map(|(_, _, s)| s.as_str())
        .unwrap_or_else(|| {
            panic!("no captured turn for bot {bot_id} with prompt marker {prompt_marker:?}")
        })
}

/// The injected lessons block inside a captured system prompt: from
/// its header to the blank line that ends it in the composed prompt.
fn lessons_block_of(sys: &str) -> &str {
    let start = sys
        .find("## Lessons you have learned")
        .expect("lessons block present in the group-turn prompt");
    let rest = &sys[start..];
    let end = rest.find("\n\n").unwrap_or(rest.len());
    &rest[..end]
}

const GROUP_INVOICE_LESSON: &str =
    "For invoice PDF tasks, extract the line items into a CSV file before summarizing the totals";

#[tokio::test]
async fn group_mentioned_turns_inject_each_bots_own_relevant_lessons_only() {
    let home = LessonsHome::new().await;
    let (harness, seen) = capture_harness(None);
    let (state, b1, b2, gid) = state_with_group(harness);
    // One: a lesson relevant to the ask + one on an unrelated topic.
    home.seed(&b1, GROUP_INVOICE_LESSON, &["invoice", "pdf", "csv"]);
    home.seed(
        &b1,
        "Water the office fern every Friday and rotate the pot toward the window",
        &["fern", "office"],
    );
    // Two: its own lesson on the SAME topic, differently worded.
    home.seed(
        &b2,
        "For invoice PDF work, always convert the totals into a spreadsheet workbook first",
        &["invoice", "pdf"],
    );

    let resp = post_msg(
        &state,
        &gid,
        body(&[(
            "text",
            json!("@One @Two please process this invoice pdf and summarize it"),
        )]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(resp["replies"].as_array().unwrap().len(), 2);

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "exactly the two mentioned turns ran");
    // One's group prompt: its relevant lesson rides; its irrelevant
    // lesson and Two's lesson do not.
    let sys1 = captured_sys(&seen, &b1, "mentioned you directly");
    assert!(sys1.contains("## Lessons you have learned"), "sys1: {sys1}");
    assert!(
        sys1.contains("extract the line items into a CSV file"),
        "own relevant lesson missing: {sys1}"
    );
    assert!(
        !sys1.contains("office fern"),
        "irrelevant lesson leaked into the group prompt: {sys1}"
    );
    assert!(
        !sys1.contains("spreadsheet workbook"),
        "teammate's lesson leaked into One's group prompt: {sys1}"
    );
    // Two's group prompt: only its own lesson.
    let sys2 = captured_sys(&seen, &b2, "mentioned you directly");
    assert!(
        sys2.contains("spreadsheet workbook"),
        "own relevant lesson missing: {sys2}"
    );
    assert!(
        !sys2.contains("extract the line items"),
        "teammate's lesson leaked into Two's group prompt: {sys2}"
    );
    drop(seen);

    // Usage was recorded per bot by the group-turn injection — and
    // only for the lessons actually injected.
    let stored1 = crate::tools::lessons::list_lessons_at(&home.lessons_path(), &b1);
    let inv = stored1
        .iter()
        .find(|l| l.text.contains("extract the line items"))
        .unwrap();
    assert_eq!(inv.use_count, 1, "group injection records use");
    let fern = stored1
        .iter()
        .find(|l| l.text.contains("office fern"))
        .unwrap();
    assert_eq!(fern.use_count, 0, "uninjected lesson records no use");
    let stored2 = crate::tools::lessons::list_lessons_at(&home.lessons_path(), &b2);
    assert_eq!(stored2[0].use_count, 1);
}

#[tokio::test]
async fn group_turn_lessons_block_respects_inject_caps() {
    let home = LessonsHome::new().await;
    let (harness, seen) = capture_harness(None);
    let (state, b1, _b2, gid) = state_with_group(harness);
    // Six long, mutually-relevant lessons (the lessons suite's
    // proven budget fixture): together they overflow the block
    // budget, so the cap must cut some of them.
    let texts = [
        "For invoice pdf work, extract every line item into the csv export and verify the totals against the invoice pdf header before summarizing; keep the currency column exactly as printed on the invoice itself",
        "When an invoice pdf total looks suspicious, compare the csv extract row by row against the scanned invoice pdf pages, especially discounts, shipping fees and tax lines near the bottom of the document",
        "Invoice pdf batches arriving by email should be saved into the invoices folder first, then extracted to csv with the invoice pdf filename as the csv name so the audit trail stays obvious later",
        "Never summarize an invoice pdf from memory or from the email subject; open the invoice pdf, build the csv extract, and only then describe totals, dates and the seller details you actually saw inside",
        "For credit notes that reference an invoice pdf, extract the negative line items into a separate csv section and mark them clearly, because mixing them into the invoice pdf totals corrupts the monthly sum",
        "An invoice pdf written in another language still goes through the same pipeline: extract to csv first, translate the csv headers afterwards, and keep the original invoice pdf wording in a notes column",
    ];
    for text in texts {
        home.seed(&b1, text, &["invoice", "pdf", "csv"]);
    }
    assert_eq!(
        crate::tools::lessons::list_lessons_at(&home.lessons_path(), &b1).len(),
        6,
        "fixture lessons must not merge"
    );

    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("@One invoice pdf csv extract line items totals"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));

    let seen = seen.lock().unwrap();
    let sys = captured_sys(&seen, &b1, "mentioned you directly");
    let block = lessons_block_of(sys);
    assert!(
        block.chars().count() <= crate::tools::lessons::INJECT_BLOCK_CHARS,
        "group lessons block is {} chars, cap {}",
        block.chars().count(),
        crate::tools::lessons::INJECT_BLOCK_CHARS
    );
    let lines = block.lines().filter(|l| l.starts_with("- [")).count();
    assert!(
        lines <= crate::tools::lessons::INJECT_MAX_LESSONS,
        "injected {lines} lessons in group shape"
    );
    assert!(lines >= 2, "retrieval must actually fire: {block}");
    // The cap cut something: not all six seeded lessons fit.
    let markers = [
        "keep the currency column exactly as printed",
        "compare the csv extract row by row",
        "audit trail stays obvious",
        "Never summarize an invoice pdf from memory",
        "corrupts the monthly sum",
        "translate the csv headers afterwards",
    ];
    let present = markers.iter().filter(|m| block.contains(**m)).count();
    assert!(
        present < markers.len(),
        "all six lessons fit — the cap did not bind: {block}"
    );
}

#[tokio::test]
async fn group_chief_and_handoff_turns_carry_lessons_keyed_to_their_own_text() {
    let home = LessonsHome::new().await;
    // The chief delegates the invoice work to Two with a handoff
    // task whose wording shares NOTHING with the group message —
    // so the specialist's invoice lesson can only surface if the
    // handoff turn ranks lessons against the TASK text.
    let (harness, seen) = capture_harness(Some(
        "I'll have Two handle it.\n[HANDOFF:@Two] process this invoice pdf and extract the line items into a csv summary"
            .to_string(),
    ));
    let (state, b1, b2, gid) = state_with_group(harness);
    // The chief's own lesson matches the OWNER's message wording.
    home.seed(
        &b1,
        "For paperwork backlog tasks, sort the paperwork backlog by due date before processing any item in the queue",
        &["paperwork", "backlog"],
    );
    home.seed(&b2, GROUP_INVOICE_LESSON, &["invoice", "pdf", "csv"]);

    let resp = post_msg(
        &state,
        &gid,
        body(&[("text", json!("please handle the paperwork backlog today"))]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(resp["delegated"], json!(true));

    let seen = seen.lock().unwrap();
    // Triage turn (chief, query = the owner's message): the chief's
    // paperwork lesson rides.
    let triage_sys = captured_sys(&seen, &b1, "Triage this now");
    assert!(
        triage_sys.contains("sort the paperwork backlog by due date"),
        "chief's lesson missing from its triage prompt: {triage_sys}"
    );
    assert!(
        !triage_sys.contains("extract the line items"),
        "specialist's lesson leaked into the chief's prompt: {triage_sys}"
    );
    // Handoff turn (specialist, query = the delegated task): the
    // invoice lesson rides even though the group message never
    // mentioned invoices.
    let spec_sys = captured_sys(&seen, &b2, "via chief delegation");
    assert!(
        spec_sys.contains("extract the line items into a CSV file"),
        "specialist's lesson missing from its handoff prompt: {spec_sys}"
    );
    assert!(
        !spec_sys.contains("paperwork backlog by due date"),
        "chief's lesson leaked into the specialist's prompt: {spec_sys}"
    );
    // Synthesis turn (chief again, query still the owner's ask):
    // the chief's lesson rides there too.
    let synth_sys = captured_sys(&seen, &b1, "consolidated final answer");
    assert!(
        synth_sys.contains("sort the paperwork backlog by due date"),
        "chief's lesson missing from its synthesis prompt: {synth_sys}"
    );
}

#[tokio::test]
async fn group_fanout_turn_injects_the_repliers_own_lessons() {
    let home = LessonsHome::new().await;
    let (harness, seen) = capture_harness(None);
    let (state, b1, b2, gid) = state_with_group(harness);
    home.seed(&b2, GROUP_INVOICE_LESSON, &["invoice", "pdf", "csv"]);

    // A member bot posts; the OTHER member replies via fan-out.
    let resp = post_msg(
        &state,
        &gid,
        body(&[
            ("text", json!("please process this invoice pdf and summarize it")),
            ("from_bot_id", json!(b1)),
        ]),
    )
    .await
    .unwrap();
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(resp["replies"].as_array().unwrap().len(), 1);

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "only the replier ran a turn");
    let sys = captured_sys(&seen, &b2, "says:");
    assert!(
        sys.contains("extract the line items into a CSV file"),
        "replier's lesson missing from its fan-out prompt: {sys}"
    );
}

// -- Result gate (DSH pass-2 item 3b): a DM recipient turn that
// stopped without completing must not resolve the DM as replied.

fn turn_result(reply: &str, error_keys: &[(&str, &str)]) -> crate::server::state::TurnResult {
    let mut errors = serde_json::Map::new();
    for (k, v) in error_keys {
        errors.insert(k.to_string(), serde_json::json!(v));
    }
    crate::server::state::TurnResult {
        reply: reply.to_string(),
        strategy: "react".to_string(),
        errors,
    }
}

#[test]
fn dm_result_gate_passes_a_clean_reply() {
    let out = dm_reply_or_failure(&turn_result("the endpoint is X", &[])).unwrap();
    assert_eq!(out, "the endpoint is X");
}

#[test]
fn dm_result_gate_rejects_unfinished_turns() {
    // Watchdog cut, unsuccessful abort, and cancellation all carry
    // a reply string (the truthful-abort text) — none of them is a
    // DM result the sender may treat as delivered work.
    for (key, reason) in [
        ("watchdog", "watchdog: no progress"),
        ("unsuccessful", "max_turns"),
        ("cancelled", "cancelled"),
    ] {
        let err = dm_reply_or_failure(&turn_result("partial text", &[(key, reason)]))
            .unwrap_err();
        assert!(
            err.contains("did not complete"),
            "{key} must fail the gate: {err}"
        );
        assert!(err.contains(reason), "{key} names the reason: {err}");
    }
}
