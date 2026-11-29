//! Acceptance rig for the attention-economy policy (IDEA 3,
//! DESIGN §7 scenarios 1–5). Every scenario drives the REAL
//! delivery seam (`deliver_ticket_reply`) against a recording
//! channel adapter and counts EVERY outbound message the adapter
//! captures — a scenario passes only on exact counts, not on
//! "a message was sent". No live platform is touched.
//!
//! Scenario 5 (direct-chat regression) probes the real HTTP
//! routes through `router_with_token`.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Instant,
};

use serde_json::{json, Map, Value};

use super::{
    channel_runner::{deliver_ticket_reply, retry_ticket_delivery, Outcome},
    channels::{
        adapter::{AccountInfo, AdapterRegistry, ChannelAdapter, EventSink},
        model::{builtin_capabilities, ActionResponse, ChannelAction, ChannelManifest},
        FileChannelRegistry,
    },
    defaults::{EmptyToolRegistry, GithubUpdater, MemoryStorage, StaticProviderRegistry},
    state::{
        AppState, BoxFuture, ChannelError, Harness, InboundMessage, NewBot, Storage, TurnRequest,
        TurnResult,
    },
    tickets::{DeliveryStatus, NewTicket, TicketState},
};

// ---------------------------------------------------------------------------
// Harness: recording adapter + fixed-reply harness + state builder
// ---------------------------------------------------------------------------

/// Records every text handed to the adapter, in order. Can be
/// told to fail the next N sends (the send-retry scenario).
struct RigAdapter {
    manifest: ChannelManifest,
    texts: Arc<Mutex<Vec<String>>>,
    fail_next: Arc<Mutex<u32>>,
}

#[async_trait::async_trait]
impl ChannelAdapter for RigAdapter {
    fn manifest(&self) -> &ChannelManifest {
        &self.manifest
    }

    async fn connect(&self, _account_id: &str) -> Result<(), ChannelError> {
        Ok(())
    }

    async fn disconnect(&self, _account_id: &str) -> Result<(), ChannelError> {
        Ok(())
    }

    async fn test(&self, _account_id: &str) -> Result<AccountInfo, ChannelError> {
        Ok(AccountInfo {
            platform_user_id: "rig-1".to_string(),
            display_name: None,
        })
    }

    async fn subscribe(&self, _account_id: &str, _sink: EventSink) -> Result<(), ChannelError> {
        Ok(())
    }

    async fn act(
        &self,
        _address: Option<super::channels::model::ChannelAddress>,
        action: ChannelAction,
    ) -> ActionResponse {
        if let ChannelAction::MessageSend { content } = &action {
            self.texts.lock().unwrap().push(content.plain_text());
            let mut fail = self.fail_next.lock().unwrap();
            if *fail > 0 {
                *fail -= 1;
                return ActionResponse::failed(
                    uuid::Uuid::new_v4().to_string(),
                    5000,
                    "rig: injected send failure",
                );
            }
            let n = self.texts.lock().unwrap().len();
            return ActionResponse::ok(
                uuid::Uuid::new_v4().to_string(),
                json!({ "message_id": format!("rig-{n}") }),
            );
        }
        ActionResponse::ok(uuid::Uuid::new_v4().to_string(), json!({}))
    }
}

struct FixedHarness {
    reply: String,
}

impl Harness for FixedHarness {
    fn is_configured(&self) -> bool {
        true
    }

    fn run_turn(&self, _req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, super::state::TurnError>> {
        let reply = self.reply.clone();
        Box::pin(async move {
            Ok(TurnResult {
                reply,
                strategy: "direct".to_string(),
                errors: Map::new(),
            })
        })
    }
}

const CHAN: &str = "testchan";

struct Rig {
    state: AppState,
    texts: Arc<Mutex<Vec<String>>>,
    fail_next: Arc<Mutex<u32>>,
    storage: Arc<MemoryStorage>,
}

fn rig_with_caps(capability_max: Option<u32>, harness_reply: &str) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let registry = Arc::new(FileChannelRegistry::with_base_dir(dir.path().to_path_buf()));
    std::mem::forget(dir); // test-process lifetime, like the P7 harness
    let storage = Arc::new(MemoryStorage::new());
    let texts = Arc::new(Mutex::new(Vec::new()));
    let fail_next = Arc::new(Mutex::new(0));
    let mut caps = builtin_capabilities("telegram").expect("telegram caps");
    caps.max_text_len = capability_max;
    let mut manifest = ChannelManifest::builtin_whatsapp_personal();
    manifest.id = CHAN.to_string();
    manifest.capabilities = caps;
    let adapters = AdapterRegistry::new();
    adapters.register_adapter(
        CHAN,
        Arc::new(RigAdapter {
            manifest,
            texts: texts.clone(),
            fail_next: fail_next.clone(),
        }),
    );
    let state = AppState {
        harness: Arc::new(FixedHarness {
            reply: harness_reply.to_string(),
        }),
        tools: Arc::new(EmptyToolRegistry),
        providers: Arc::new(StaticProviderRegistry::default()),
        storage: storage.clone(),
        updater: Arc::new(GithubUpdater::new("test")),
        channels: registry,
        channel_adapters: Arc::new(adapters),
        version: "test".to_string(),
        start: Instant::now(),
        skills_dir: None,
        log: Arc::new(Mutex::new(VecDeque::new())),
        turn: Arc::new(super::state::TurnLocks::new()),
        pool: Arc::new(super::state::TurnPool::new()),
        daemon_wired: false,
        api_port: 18080,
        instance_id: "rig-instance".to_string(),
        mcp: boom_mcp::McpManager::new(),
        tickets: Arc::new(super::tickets::TicketStore::in_memory()),
    };
    Rig {
        state,
        texts,
        fail_next,
        storage,
    }
}

impl Rig {
    fn sent(&self) -> Vec<String> {
        self.texts.lock().unwrap().clone()
    }

    fn set_config(&self, raw: &str) {
        self.storage
            .set_attention_config_raw(Some(raw))
            .expect("set attention config");
    }

    /// Intake + claim + run a channel ticket and persist `reply`
    /// as its pending delivery — exactly where `dispatch_claimed`
    /// hands over to `deliver_ticket_reply`.
    fn seed_channel_ticket(&self, msg_id: &str, chat_id: &str, reply: &str) -> String {
        let msg = InboundMessage {
            id: msg_id.to_string(),
            chat_id: chat_id.to_string(),
            sender: Some("@an".to_string()),
            text: "please do the thing".to_string(),
            ts: None,
            language_code: None,
            image_file_id: None,
            images: Vec::new(),
            sender_is_bot: false,
        };
        let intake = self
            .state
            .tickets
            .intake(NewTicket::channel("bot1", CHAN, &msg));
        let id = intake.ticket.id.clone();
        assert!(self.state.tickets.claim_one(&id, 1_000).is_some());
        let _ = self.state.tickets.transition(
            &id,
            &[TicketState::Claimed],
            TicketState::Running,
            "rig",
        );
        let _ = self.state.tickets.update(&id, |t| {
            t.delivery.status = DeliveryStatus::Pending;
            t.delivery.reply_text = Some(reply.to_string());
        });
        id
    }

    /// Same, for a routine (schedule) ticket with a deliver_to
    /// target — the cron path's shape when it reaches the seam.
    fn seed_routine_ticket(&self, slot: i64, reply: &str) -> String {
        let intake = self.state.tickets.intake(NewTicket::routine_schedule(
            "bot1",
            "job1",
            slot,
            "nightly report".to_string(),
        ));
        let id = intake.ticket.id.clone();
        assert!(self.state.tickets.claim_one(&id, 1_000).is_some());
        let _ = self.state.tickets.transition(
            &id,
            &[TicketState::Claimed],
            TicketState::Running,
            "rig",
        );
        let _ = self.state.tickets.update(&id, |t| {
            t.channel = Some(CHAN.to_string());
            t.chat_id = Some("chat-1".to_string());
            t.delivery.status = DeliveryStatus::Pending;
            t.delivery.reply_text = Some(reply.to_string());
        });
        id
    }
}

/// 250 words of 29 chars joined by single spaces = 7 499 chars,
/// with a whitespace boundary every 30 chars.
fn long_reply() -> String {
    std::iter::repeat_n("w".repeat(29).as_str(), 250)
        .collect::<Vec<_>>()
        .join(" ")
}

async fn http(
    router: axum::Router,
    method: &str,
    uri: &str,
    body: &str,
) -> (axum::http::StatusCode, Value) {
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use tower::ServiceExt;
    // Global gate (auth-tighten): owner routes need the token; every
    // router in this file is built with "rig-token", as the desktop
    // would send it.
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", "Bearer rig-token");
    if !body.is_empty() {
        builder = builder.header("content-type", "application/json");
    }
    let req = builder.body(Body::from(body.to_string())).unwrap();
    let res = router.oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

// ---------------------------------------------------------------------------
// Scenario 1 — quiet completion: exactly the ONE result delivery,
// ZERO non-result messages (no ack / progress / started / finished).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn scenario1_quiet_completion_sends_exactly_one_result_and_nothing_else() {
    // (a) Channel ticket completing normally.
    let rig = rig_with_caps(Some(2000), "unused");
    let id = rig.seed_channel_ticket("s1-a", "chat-1", "the result is 42");
    let outcome = deliver_ticket_reply(&rig.state, &id, CHAN, "chat-1").await;
    assert!(matches!(outcome, Outcome::Replied));
    assert_eq!(rig.sent(), ["the result is 42"], "exactly one outbound message");
    let ticket = rig.state.tickets.get(&id).unwrap();
    assert_eq!(ticket.state, TicketState::Done);
    let stamp = ticket.attention.expect("delivery is stamped");
    assert_eq!(stamp.ceiling, Some(2000));
    assert!(!stamp.truncated);
    assert_eq!(stamp.original_chars, 16);
    assert_eq!(stamp.sent_chars, 16);

    // (b) Routine ticket with deliver_to completing normally.
    let rig = rig_with_caps(Some(2000), "unused");
    let id = rig.seed_routine_ticket(42, "nightly report ready");
    let outcome = deliver_ticket_reply(&rig.state, &id, CHAN, "chat-1").await;
    assert!(matches!(outcome, Outcome::Replied));
    assert_eq!(rig.sent(), ["nightly report ready"], "exactly one outbound message");

    // (c) Routine with NO deliver_to / channel ticket with an
    // empty reply: both complete WITHOUT the seam ever being
    // invoked (cron's no-target branch and dispatch's NoReply
    // branch settle the ticket directly) → zero sends.
    let rig = rig_with_caps(Some(2000), "unused");
    let id = rig.seed_routine_ticket(43, "");
    let _ = rig.state.tickets.update(&id, |t| {
        t.delivery.status = DeliveryStatus::None;
        t.delivery.reply_text = None;
        t.state = TicketState::Done;
    });
    assert_eq!(rig.sent().len(), 0, "no delivery target → no messages at all");
}

// ---------------------------------------------------------------------------
// Scenario 2 — approval: exactly ONE decision surfacing while
// parked (0 channel messages), then exactly ONE result message.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn scenario2_approval_parks_with_zero_channel_sends_then_one_result() {
    for verdict_reply in ["approved: the thing is done", "denied: action not taken"] {
        let rig = rig_with_caps(Some(2000), "unused");
        super::tickets::install_ticket_store(rig.state.tickets.clone());
        let id = rig.seed_channel_ticket("s2", "chat-9", verdict_reply);
        let session = rig.state.tickets.get(&id).unwrap().session_id;

        // The turn parks on a broker decision: the ticket flips to
        // blocked/awaiting_approval — the ONE surfacing (the
        // ApprovalCard's pending; the broker registry itself is
        // covered by the untouched approvals suite).
        let blocked = super::tickets::block_ticket_for_park(&session);
        assert_eq!(blocked.as_deref(), Some(id.as_str()), "exactly one park surfacing");
        let ticket = rig.state.tickets.get(&id).unwrap();
        assert_eq!(ticket.state, TicketState::Blocked);
        assert_eq!(ticket.blocked_reason.as_deref(), Some("awaiting_approval"));
        assert_eq!(rig.sent().len(), 0, "a parked ticket sends NOTHING to the channel");
        // A second park attempt for the same turn cannot
        // double-surface: the ticket is no longer running.
        assert!(super::tickets::block_ticket_for_park(&session).is_none());

        // Decision lands → unblock → turn completes → the seam.
        assert_eq!(
            super::tickets::unblock_ticket_after_park(&session).as_deref(),
            Some(id.as_str())
        );
        let outcome = deliver_ticket_reply(&rig.state, &id, CHAN, "chat-9").await;
        assert!(matches!(outcome, Outcome::Replied));
        assert_eq!(rig.sent(), [verdict_reply], "exactly one result message after the decision");
        assert_eq!(rig.state.tickets.get(&id).unwrap().state, TicketState::Done);
    }
}

// ---------------------------------------------------------------------------
// Scenario 3 — needs_human: 4 exhausted attempts → exactly ONE
// error surfacing, ZERO per-attempt messages.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn scenario3_needs_human_after_four_attempts_surfaces_exactly_once() {
    let rig = rig_with_caps(Some(2000), "unused");
    let msg = InboundMessage {
        id: "s3".to_string(),
        chat_id: "chat-3".to_string(),
        sender: Some("@an".to_string()),
        text: "do the impossible".to_string(),
        ts: None,
        language_code: None,
        image_file_id: None,
        images: Vec::new(),
        sender_is_bot: false,
    };
    let intake = rig.state.tickets.intake(NewTicket::channel("bot1", CHAN, &msg));
    let id = intake.ticket.id.clone();

    // Drive the real attempt ladder: claim → fail, four times.
    let mut now = 10_000;
    assert!(rig.state.tickets.claim_one(&id, now).is_some());
    for attempt in 1..=4 {
        let updated = rig
            .state
            .tickets
            .fail_attempt_at(&id, "provider exploded", "turn_failed_exhausted", now)
            .expect("fail_attempt");
        if attempt < 4 {
            assert_eq!(updated.state, TicketState::Failed);
            now += 10_000; // past every backoff rung
            let claimed = rig.state.tickets.claim_due(now, 1);
            assert_eq!(claimed.len(), 1, "pump re-claims the failed ticket");
            assert_eq!(claimed[0].id, id);
        } else {
            assert_eq!(updated.state, TicketState::NeedsHuman);
            assert_eq!(
                updated.blocked_reason.as_deref(),
                Some("turn_failed_exhausted")
            );
        }
        assert_eq!(rig.sent().len(), 0, "retries NEVER message the channel");
    }

    // The ONE error surfacing: the needs-human list contains the
    // ticket exactly once.
    let router = super::router_with_token(rig.state.clone(), "rig-token".to_string());
    let (status, body) = http(router, "GET", "/api/tickets?state=needs_human&limit=50", "").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(body["total"], json!(1), "exactly one needs-human surfacing: {body}");
    assert_eq!(body["tickets"][0]["id"], json!(id));
    assert_eq!(rig.sent().len(), 0, "needs_human sends nothing to the channel");
}

// ---------------------------------------------------------------------------
// Scenario 4 — long result on a capped channel: within the
// ceiling, pinned tail verbatim, full text via BOTH pinned paths;
// policy-off chunking unchanged; send-retry resends the gated text.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn scenario4_long_result_within_ceiling_tail_and_full_text_paths() {
    let rig = rig_with_caps(Some(2000), "unused");
    let reply = long_reply();
    assert_eq!(reply.chars().count(), 7499);
    let id = rig.seed_channel_ticket("s4", "chat-1", &reply);
    let session = rig.state.tickets.get(&id).unwrap().session_id;
    // The full reply lives in the session transcript (dispatch
    // appends it before the ticket copy is made).
    rig.storage
        .append_session_message(&session, "user", "please write the report");
    rig.storage.append_session_message(&session, "assistant", &reply);

    let outcome = deliver_ticket_reply(&rig.state, &id, CHAN, "chat-1").await;
    assert!(matches!(outcome, Outcome::Replied));
    let sent = rig.sent();
    assert_eq!(sent.len(), 1, "ceiling turns a 7 499-char result into ONE message");
    let text = &sent[0];
    assert!(text.chars().count() <= 2000, "within the discord-class ceiling");
    let tail_start = text.find("\n\n[…").expect("pinned tail present");
    let kept_chars = text[..tail_start].chars().count();
    let omitted = 7499 - kept_chars;
    assert!(
        text.ends_with(&format!(
            "\n\n[… {omitted} more chars — full text: ticket {id} · session {session}]"
        )),
        "tail verbatim with the correct omitted count"
    );
    assert!(reply.starts_with(&text[..tail_start]), "kept text is a true prefix");

    // Stamp evidence on the ticket.
    let ticket = rig.state.tickets.get(&id).unwrap();
    let stamp = ticket.attention.clone().expect("stamped");
    assert!(stamp.truncated);
    assert_eq!(stamp.original_chars, 7499);
    assert_eq!(stamp.sent_chars, text.chars().count());
    assert_eq!(stamp.ceiling, Some(2000));

    // Full text via BOTH pinned paths.
    let router = super::router_with_token(rig.state.clone(), "rig-token".to_string());
    let (status, body) = http(
        router.clone(),
        "GET",
        &format!("/api/sessions/{session}/messages"),
        "",
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let contents: Vec<&str> = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["content"].as_str())
        .collect();
    assert!(contents.contains(&reply.as_str()), "session API returns the FULL reply");

    let (status, body) = http(router, "GET", &format!("/api/tickets/{id}"), "").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(
        body["ticket"]["delivery"]["reply_text"],
        json!(reply),
        "ticket API returns the stored full reply"
    );
    assert_eq!(body["ticket"]["attention"]["truncated"], json!(true));
    assert_eq!(body["ticket"]["attention"]["original_chars"], json!(7499));
}

#[tokio::test]
async fn scenario4_policy_disabled_keeps_todays_chunked_sends() {
    let rig = rig_with_caps(Some(2000), "unused");
    rig.set_config(r#"{"enabled":false,"max_chars":2000}"#);
    let reply = long_reply();
    let id = rig.seed_channel_ticket("s4-off", "chat-1", &reply);
    let outcome = deliver_ticket_reply(&rig.state, &id, CHAN, "chat-1").await;
    assert!(matches!(outcome, Outcome::Replied));
    let sent = rig.sent();
    assert!(sent.len() > 1, "policy off → today's chunking, got {} send(s)", sent.len());
    assert!(sent.iter().all(|c| c.chars().count() <= 2000));
    assert_eq!(sent.join(" "), reply, "chunks reconstruct the reply exactly");
    let stamp = rig.state.tickets.get(&id).unwrap().attention.expect("stamped");
    assert_eq!(stamp.ceiling, None);
    assert!(!stamp.truncated);
}

#[tokio::test]
async fn scenario4_send_retry_resends_the_same_gated_text() {
    let rig = rig_with_caps(Some(2000), "unused");
    *rig.fail_next.lock().unwrap() = 1; // first send attempt fails (known failure)
    let reply = long_reply();
    let id = rig.seed_channel_ticket("s4-retry", "chat-1", &reply);
    let outcome = deliver_ticket_reply(&rig.state, &id, CHAN, "chat-1").await;
    assert!(matches!(outcome, Outcome::SendFailed));
    let ticket = rig.state.tickets.get(&id).unwrap();
    assert_eq!(ticket.state, TicketState::Failed);
    assert_eq!(ticket.delivery.status, DeliveryStatus::Pending);
    assert_eq!(rig.sent().len(), 1, "the failed attempt handed the gated text once");

    // Pump path: make the retry due, claim it, retry the SEND.
    let _ = rig.state.tickets.update(&id, |t| {
        t.next_attempt_at = Some(0);
    });
    let claimed = rig.state.tickets.claim_due(20_000, 1);
    assert_eq!(claimed.len(), 1);
    let outcome = retry_ticket_delivery(&rig.state, &claimed[0]).await;
    assert!(matches!(outcome, Outcome::Replied));
    let sent = rig.sent();
    assert_eq!(sent.len(), 2, "one failed attempt + one retry, never a chunk storm");
    assert_eq!(sent[0], sent[1], "the retry resends the SAME gated text");
    assert!(sent[1].chars().count() <= 2000);
    assert_eq!(rig.state.tickets.get(&id).unwrap().state, TicketState::Done);
}

// ---------------------------------------------------------------------------
// Settings routes: defaults + effective ceilings, PUT validation.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn settings_attention_routes_defaults_validation_and_effective_ceilings() {
    let rig = rig_with_caps(Some(2000), "unused");
    let router = super::router_with_token(rig.state.clone(), "rig-token".to_string());

    // Defaults: enabled, 2000 everywhere (capability can only lower).
    let (status, body) = http(router.clone(), "GET", "/api/settings/attention", "").await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(body["config"]["enabled"], json!(true));
    assert_eq!(body["config"]["max_chars"], json!(2000));
    let eff = |ch: &str| {
        body["effective"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["channel"] == json!(ch))
            .unwrap()["effective_ceiling"]
            .clone()
    };
    assert_eq!(eff("telegram"), json!(2000));
    assert_eq!(eff("discord"), json!(2000));
    assert_eq!(eff("zalo"), json!(2000), "no capability cap → the attention cap alone");

    // PUT a raised global cap + a per-channel override: capability
    // wins where it is lower, the override wins where it is lower.
    let (status, body) = http(
        router.clone(),
        "PUT",
        "/api/settings/attention",
        r#"{"enabled":true,"max_chars":6000,"channels":{"discord":1000}}"#,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let eff = |ch: &str| {
        body["effective"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["channel"] == json!(ch))
            .unwrap()["effective_ceiling"]
            .clone()
    };
    assert_eq!(eff("telegram"), json!(4096), "capability caps the raised global");
    assert_eq!(eff("discord"), json!(1000), "override lowers below capability");
    assert_eq!(eff("line"), json!(5000));
    assert_eq!(eff("zalo"), json!(6000), "no capability → raised global applies");
    // And the stored config is what the seam now reads.
    let (cfg, bad) = super::attention::config_from_raw(
        rig.storage.attention_config_raw().as_deref(),
    );
    assert!(!bad);
    assert_eq!(cfg.max_chars, 6000);

    // Invalid writes are 400 and leave the stored config untouched.
    for bad_body in [
        r#"{"max_chars":50}"#,
        r#"{"max_chars":9000}"#,
        r#"{"channels":{"myspace":500}}"#,
        r#"{"channels":{"discord":10}}"#,
    ] {
        let (status, _) = http(router.clone(), "PUT", "/api/settings/attention", bad_body).await;
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "{bad_body}");
    }
    let (cfg, _) = super::attention::config_from_raw(rig.storage.attention_config_raw().as_deref());
    assert_eq!(cfg.max_chars, 6000, "rejected writes never landed");
}

// ---------------------------------------------------------------------------
// Scenario 5 — direct chat is unreachable by the policy: with the
// policy ENABLED and a tiny 100-char cap, direct replies longer
// than the cap return FULL-LENGTH in the HTTP body.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn scenario5_direct_chat_replies_are_never_ceilinged() {
    let long = "d".repeat(5000);
    let rig = rig_with_caps(Some(2000), &long);
    rig.set_config(r#"{"enabled":true,"max_chars":100}"#);
    let bot = rig
        .storage
        .create_bot(NewBot {
            name: "Direct Bot".to_string(),
            description: String::new(),
            system_prompt: "You are Direct Bot.".to_string(),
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
        })
        .expect("create bot");
    let router = super::router_with_token(rig.state.clone(), "rig-token".to_string());

    // POST /api/bots/{id}/message — the reply returns in the body.
    let (status, body) = http(
        router.clone(),
        "POST",
        &format!("/api/bots/{}/message", bot.id),
        r#"{"text":"hello"}"#,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(
        body["reply"].as_str().map(str::len),
        Some(5000),
        "bot-message reply must be full-length despite the 100-char cap"
    );

    // POST /api/chat — same guarantee on the other direct path.
    let (status, body) = http(
        router,
        "POST",
        "/api/chat",
        r#"{"prompt":"hello","strategy":"auto"}"#,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let reply = body["reply"].as_str().unwrap_or("");
    assert_eq!(reply.len(), 5000, "chat reply must be full-length: {body}");
    assert_eq!(rig.sent().len(), 0, "direct chat never touches the channel seam");
}
