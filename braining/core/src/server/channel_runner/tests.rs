//! Runner tests. The pipeline pieces (gate, dedupe, pause) are
//! tested against in-memory storage; the end-to-end test drives the
//! real `FileChannelRegistry` + Telegram adapter against a local
//! mock Telegram API — never the real network.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Instant,
};

use serde_json::Map;

use super::*;
use crate::server::{
    channels::{
        adapter::{AdapterRegistry, BridgeClient},
        model::ChannelManifest,
        FileChannelRegistry,
    },
    defaults::{
        EmptyToolRegistry, GithubUpdater, MemoryStorage, NoHarness,
        StaticProviderRegistry,
    },
    state::{BoxFuture, ChannelRegistry, Harness, NewBot, TurnResult},
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn msg(id: &str, chat_id: &str, sender: Option<&str>, text: &str) -> InboundMessage {
    InboundMessage {
        id: id.to_string(),
        chat_id: chat_id.to_string(),
        sender: sender.map(|s| s.to_string()),
        text: text.to_string(),
        ts: None,
        language_code: None,
        image_file_id: None,
        images: Vec::new(),
        sender_is_bot: false,
    }
}

fn binding(own_sender: Option<&str>) -> AutoReplyBinding {
    AutoReplyBinding {
        bot_id: "bot1".to_string(),
        own_sender: own_sender.map(|s| s.to_string()),
        poll_channel_ids: Vec::new(),
        sender_allowlist: Vec::new(),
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

fn make_state(
    channels: Arc<dyn ChannelRegistry>,
    storage: Arc<MemoryStorage>,
    harness: Arc<dyn Harness>,
) -> AppState {
    AppState {
        harness,
        tools: Arc::new(EmptyToolRegistry),
        providers: Arc::new(StaticProviderRegistry::default()),
        storage,
        updater: Arc::new(GithubUpdater::new("test")),
        channels,
        channel_adapters: Arc::new(
            crate::server::channels::adapter::AdapterRegistry::default(),
        ),
        version: "test".to_string(),
        start: Instant::now(),
        skills_dir: None,
        log: Arc::new(Mutex::new(VecDeque::new())),
        turn: Arc::new(crate::server::state::TurnLocks::new()),
        pool: Arc::new(crate::server::state::TurnPool::new()),
        daemon_wired: false,
        api_port: 18080,
        instance_id: "test-instance".to_string(),
        mcp: dias_mcp::McpManager::new(),
        tickets: Arc::new(crate::server::tickets::TicketStore::in_memory()),
    }
}

/// Test double: configured, records every prompt it is given and
/// answers with a fixed reply.
struct FixedHarness {
    reply: String,
    prompts: Arc<Mutex<Vec<String>>>,
}

impl Harness for FixedHarness {
    fn is_configured(&self) -> bool {
        true
    }

    fn run_turn(&self, req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        self.prompts.lock().unwrap().push(req.prompt.clone());
        let reply = self.reply.clone();
        Box::pin(async move {
            Ok(TurnResult {
                reply,
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

// ---------------------------------------------------------------------------
// Gate: dedupe, handoff pause, self-echo
// ---------------------------------------------------------------------------

#[test]
fn dedupe_second_sighting_is_skipped() {
    let storage: Arc<dyn Storage> = Arc::new(MemoryStorage::new());
    let b = binding(None);
    let m = msg("1", "chat", Some("@an_dev"), "hi");
    assert!(matches!(
        gate(storage.as_ref(), "telegram", &b, &m, 1_000),
        Gate::Proceed
    ));
    // Same id again — even with different text — is a duplicate.
    let m2 = msg("1", "chat", Some("@an_dev"), "hi again");
    assert!(matches!(
        gate(storage.as_ref(), "telegram", &b, &m2, 1_001),
        Gate::Seen
    ));
    // A fresh id proceeds.
    let m3 = msg("2", "chat", Some("@an_dev"), "new");
    assert!(matches!(
        gate(storage.as_ref(), "telegram", &b, &m3, 1_002),
        Gate::Proceed
    ));
}

#[test]
fn empty_message_id_is_never_a_gate_duplicate() {
    // F7: the seen-set claim for "" would drop every id-less
    // message after the first. Id-less messages always proceed
    // through the gate (self-echo / pause checks still apply).
    let storage: Arc<dyn Storage> = Arc::new(MemoryStorage::new());
    let b = binding(None);
    let m = msg("", "chat", Some("@an_dev"), "hi");
    assert!(matches!(
        gate(storage.as_ref(), "telegram", &b, &m, 1_000),
        Gate::Proceed
    ));
    let m2 = msg("", "chat", Some("@an_dev"), "another id-less message");
    assert!(matches!(
        gate(storage.as_ref(), "telegram", &b, &m2, 1_001),
        Gate::Proceed
    ));
}

#[test]
fn seen_list_is_capped_at_max() {
    let storage: Arc<dyn Storage> = Arc::new(MemoryStorage::new());
    for i in 0..(MAX_SEEN_IDS + 10) {
        mark_seen(storage.as_ref(), "telegram", &i.to_string());
    }
    let ids = storage.channel_seen_ids("telegram");
    assert_eq!(ids.len(), MAX_SEEN_IDS);
    // Oldest dropped, newest kept.
    assert!(!ids.iter().any(|x| x == "0"));
    assert!(ids.iter().any(|x| x == &(MAX_SEEN_IDS + 9).to_string()));
}

#[test]
fn owner_message_pauses_chat_and_expiry_resumes() {
    let storage: Arc<dyn Storage> = Arc::new(MemoryStorage::new());
    let b = binding(Some("diasi_bot"));
    let now = 10_000;
    // The owner posts as the account → self-echo + pause.
    let own = msg("1", "chat", Some("@Diasi_Bot"), "I'll take it from here");
    assert!(matches!(
        gate(storage.as_ref(), "discord", &b, &own, now),
        Gate::SelfEcho
    ));
    assert_eq!(
        storage.channel_pause_until("discord", "chat"),
        Some(now + HANDOFF_PAUSE_SECS)
    );
    // A user message inside the window is not answered…
    let user = msg("2", "chat", Some("@an_dev"), "hello?");
    assert!(matches!(
        gate(storage.as_ref(), "discord", &b, &user, now + 60),
        Gate::Paused
    ));
    // …but a different chat is unaffected…
    let other_chat = msg("3", "elsewhere", Some("@an_dev"), "hi");
    assert!(matches!(
        gate(storage.as_ref(), "discord", &b, &other_chat, now + 60),
        Gate::Proceed
    ));
    // …and after the pause expires, replies resume.
    let later = msg("4", "chat", Some("@an_dev"), "are you back?");
    assert!(matches!(
        gate(
            storage.as_ref(),
            "discord",
            &b,
            &later,
            now + HANDOFF_PAUSE_SECS + 1
        ),
        Gate::Proceed
    ));
}

#[test]
fn other_senders_do_not_pause() {
    let storage: Arc<dyn Storage> = Arc::new(MemoryStorage::new());
    let b = binding(Some("diasi_bot"));
    for (i, sender) in ["@an_dev", "@someone_else", "An"].iter().enumerate() {
        let m = msg(&i.to_string(), "chat", Some(sender), "hi");
        assert!(matches!(
            gate(storage.as_ref(), "telegram", &b, &m, 5_000),
            Gate::Proceed
        ));
    }
    assert_eq!(storage.channel_pause_until("telegram", "chat"), None);
}

#[test]
fn self_echo_matching_is_lenient() {
    let m = msg("1", "c", Some("@Diasi_Bot"), "x");
    assert!(is_self_echo(&m, Some("diasi_bot")));
    assert!(is_self_echo(&m, Some("@diasi_bot")));
    assert!(!is_self_echo(&m, Some("other_bot")));
    assert!(!is_self_echo(&m, None));
    let anonymous = msg("2", "c", None, "x");
    assert!(!is_self_echo(&anonymous, Some("diasi_bot")));
}

#[tokio::test]
async fn handle_message_reports_self_echo_then_paused() {
    // No network involved: both outcomes return before any adapter
    // call. Uses a registry over an empty temp dir (never called).
    let dir = tempfile::tempdir().unwrap();
    let registry = FileChannelRegistry::with_base_dir(dir.path().to_path_buf());
    let storage = Arc::new(MemoryStorage::new());
    let state = make_state(
        Arc::new(registry),
        storage,
        Arc::new(NoHarness),
    );
    let b = binding(Some("diasi_bot"));
    let now = now_epoch();
    let own = msg("1", "chat", Some("@diasi_bot"), "taking over");
    assert_eq!(
        handle_message(&state, "telegram", &b, own, now).await,
        Outcome::SelfEcho
    );
    let user = msg("2", "chat", Some("@an_dev"), "hello?");
    assert_eq!(
        handle_message(&state, "telegram", &b, user, now).await,
        Outcome::Paused
    );
}

// ---------------------------------------------------------------------------
// Binding: the config-file opt-in
// ---------------------------------------------------------------------------

#[test]
fn binding_requires_explicit_opt_in() {
    let dir = tempfile::tempdir().unwrap();
    let channels_dir = dir.path().join("channels");
    std::fs::create_dir_all(&channels_dir).unwrap();
    let path = channels_dir.join("telegram.json");
    let reg = FileChannelRegistry::with_base_dir(dir.path().to_path_buf());

    // Connected but no binding fields → no auto-reply.
    std::fs::write(
        &path,
        r#"{"token":"123456:TESTTOKEN","bot_username":"diasi_bot","connected_at":"2026-10-21T00:00:00"}"#,
    )
    .unwrap();
    assert!(reg.auto_reply_binding("telegram").is_none());

    // auto_reply without a bot_id → still off.
    std::fs::write(
        &path,
        r#"{"token":"123456:TESTTOKEN","bot_username":"diasi_bot","connected_at":"2026-10-21T00:00:00","auto_reply":true}"#,
    )
    .unwrap();
    assert!(reg.auto_reply_binding("telegram").is_none());

    // Full opt-in → binding with the account's own sender label.
    std::fs::write(
        &path,
        r#"{"token":"123456:TESTTOKEN","bot_username":"diasi_bot","connected_at":"2026-10-21T00:00:00","bot_id":"bot_1","auto_reply":true}"#,
    )
    .unwrap();
    let b = reg.auto_reply_binding("telegram").expect("binding");
    assert_eq!(b.bot_id, "bot_1");
    assert_eq!(b.own_sender.as_deref(), Some("diasi_bot"));
    assert!(b.poll_channel_ids.is_empty());
}

#[test]
fn binding_carries_discord_poll_channel_ids() {
    let dir = tempfile::tempdir().unwrap();
    let channels_dir = dir.path().join("channels");
    std::fs::create_dir_all(&channels_dir).unwrap();
    let path = channels_dir.join("discord.json");
    let reg = FileChannelRegistry::with_base_dir(dir.path().to_path_buf());

    // poll_channel_ids without the auto-reply opt-in → no binding.
    std::fs::write(
        &path,
        r#"{"token":"DISCORDTOKEN","bot_username":"diasi","connected_at":"2026-10-21T00:00:00","bot_id":"bot_1","poll_channel_ids":["111"]}"#,
    )
    .unwrap();
    assert!(reg.auto_reply_binding("discord").is_none());

    // Full opt-in: the ids are normalized (trimmed, blanks dropped,
    // duplicates removed, order kept).
    std::fs::write(
        &path,
        r#"{"token":"DISCORDTOKEN","bot_username":"diasi","connected_at":"2026-10-21T00:00:00","bot_id":"bot_1","auto_reply":true,"poll_channel_ids":[" 111 ","","111","222"]}"#,
    )
    .unwrap();
    let b = reg.auto_reply_binding("discord").expect("binding");
    assert_eq!(b.bot_id, "bot_1");
    assert_eq!(b.poll_channel_ids, vec!["111".to_string(), "222".to_string()]);
}

#[tokio::test]
async fn discord_binding_without_channel_ids_is_skipped() {
    // No network involved: the runner must return before any adapter
    // call when the binding lists no Discord channels to poll.
    let dir = tempfile::tempdir().unwrap();
    let registry = FileChannelRegistry::with_base_dir(dir.path().to_path_buf());
    let storage = Arc::new(MemoryStorage::new());
    let state = make_state(Arc::new(registry), storage, Arc::new(NoHarness));
    let book = RunnerBook::default();
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_TURNS));
    let b = binding(Some("diasi"));
    process_channel(&state, &book, &sem, "discord", &b)
        .await
        .expect("skip is not an error");
    assert!(book.is_disabled("discord"));
}

// ---------------------------------------------------------------------------
// Integration: mock Telegram API + CaptureHarness-style double
// ---------------------------------------------------------------------------

/// A tiny stateful stand-in for the Telegram Bot API: `getUpdates`
/// answers the current `updates` body (replaceable between cycles),
/// `sendMessage` records the raw request and answers a canned ok.
struct MockTelegram {
    url: String,
    sends: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

async fn mock_telegram(updates_body: &str) -> MockTelegram {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock telegram");
    let addr = listener.local_addr().expect("mock addr");
    let updates = Arc::new(Mutex::new(updates_body.to_string()));
    let sends = Arc::new(Mutex::new(Vec::new()));
    let (u, s) = (updates.clone(), sends.clone());
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let (u, s) = (u.clone(), s.clone());
            tokio::spawn(async move {
                let mut req: Vec<u8> = Vec::new();
                let mut buf = vec![0u8; 8192];
                let header_end = loop {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            req.extend_from_slice(&buf[..n]);
                            if let Some(pos) =
                                req.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                break pos + 4;
                            }
                        }
                    }
                };
                let headers = String::from_utf8_lossy(&req[..header_end]).into_owned();
                let content_len = headers
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while req.len() < header_end + content_len {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&req).into_owned();
                let body = if text.contains("sendMessage") {
                    s.lock().unwrap().push(text);
                    r#"{"ok":true,"result":{"message_id":555}}"#.to_string()
                } else {
                    u.lock().unwrap().clone()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    MockTelegram {
        url: format!("http://{addr}"),
        sends,
        task,
    }
}

#[tokio::test]
async fn telegram_auto_reply_end_to_end_and_dedupes() {
    let updates = r#"{"ok":true,"result":[{"update_id":101,"message":{"message_id":11,"date":1700000000,"chat":{"id":4242,"type":"private"},"from":{"id":777,"first_name":"An","username":"an_dev"},"text":"hello bot"}}]}"#;
    let mock = mock_telegram(updates).await;

    let dir = tempfile::tempdir().unwrap();
    let storage = Arc::new(MemoryStorage::new());
    let bot = storage.create_bot(new_bot("Chan")).expect("create bot");

    // Channel config: connected + the owner opt-in binding.
    let channels_dir = dir.path().join("channels");
    std::fs::create_dir_all(&channels_dir).unwrap();
    std::fs::write(
        channels_dir.join("telegram.json"),
        serde_json::json!({
            "token": "123456:TESTTOKEN",
            "bot_username": "diasi_bot",
            "connected_at": "2026-10-21T00:00:00",
            "bot_id": bot.id,
            "auto_reply": true,
        })
        .to_string(),
    )
    .unwrap();
    let registry = FileChannelRegistry::with_base_dir_and_apis(
        dir.path().to_path_buf(),
        mock.url.clone(),
        mock.url.clone(),
        mock.url.clone(),
        mock.url.clone(),
        mock.url.clone(),
        mock.url.clone(),
        mock.url.clone(),
    );
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let harness = Arc::new(FixedHarness {
        reply: "pong from bot".to_string(),
        prompts: prompts.clone(),
    });
    let state = make_state(Arc::new(registry), storage, harness);

    let binding = state
        .channels
        .auto_reply_binding("telegram")
        .expect("binding present");
    assert_eq!(binding.bot_id, bot.id);

    let book = RunnerBook::default();
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_TURNS));
    process_channel(&state, &book, &sem, "telegram", &binding)
        .await
        .expect("first cycle");

    // Exactly one reply went out, carrying the harness's text, to the
    // originating chat.
    {
        let sends = mock.sends.lock().unwrap();
        assert_eq!(sends.len(), 1, "sends: {sends:?}");
        assert!(sends[0].contains("pong from bot"), "send: {}", sends[0]);
        assert!(sends[0].contains("4242"), "send: {}", sends[0]);
    }
    // The turn saw the user's text.
    {
        let prompts = prompts.lock().unwrap();
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].contains("hello bot"), "prompt: {}", prompts[0]);
    }
    // The conversation persisted under the channel session key:
    // a FRESH conversation (no legacy history) uses the BBP routing
    // string (see pick_session_id / the dual-read tests below).
    assert_eq!(
        state
            .storage
            .list_session_messages("chan:telegram:default:4242")
            .len(),
        2
    );

    // Re-injecting the same message id: no second turn, no second send.
    process_channel(&state, &book, &sem, "telegram", &binding)
        .await
        .expect("second cycle");
    assert_eq!(mock.sends.lock().unwrap().len(), 1);
    assert_eq!(prompts.lock().unwrap().len(), 1);

    mock.task.abort();
}

// ---------------------------------------------------------------------------
// Reply cleaning (research-pack leak): channel replies pass through
// the same sanitize step as UI DM/group replies before they are
// persisted or sent back out over the channel.
// ---------------------------------------------------------------------------

/// A bot reply polluted with a fenced ```json dump AND a bare
/// JSON dump (both must go), wrapped in normal prose, plus a
/// short inline JSON snippet that must survive. (Same fixture as
/// the DM cleaning tests in routes::chat.)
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
    assert!(
        text.contains("Kết luận: chọn phương án A nhé."),
        "conclusion kept: {text}"
    );
    assert!(
        text.contains("{\"port\": 8080}"),
        "short inline JSON kept: {text}"
    );
    assert!(
        !text.contains("fenced-dump-marker"),
        "fenced dump stripped: {text}"
    );
    assert!(!text.contains("\"results\""), "bare dump stripped: {text}");
}

#[tokio::test]
async fn channel_turn_reply_is_cleaned_before_persist_and_return() {
    // No channel network: dispatch_turn never touches the registry
    // (sending is the caller's job), so an empty temp dir suffices.
    let dir = tempfile::tempdir().unwrap();
    let registry = FileChannelRegistry::with_base_dir(dir.path().to_path_buf());
    let storage = Arc::new(MemoryStorage::new());
    let bot = storage.create_bot(new_bot("Chan")).expect("create bot");
    let harness = Arc::new(FixedHarness {
        reply: dump_reply(),
        prompts: Arc::new(Mutex::new(Vec::new())),
    });
    let state = make_state(Arc::new(registry), storage, harness);
    let incoming = msg("11", "4242", Some("@an_dev"), "tra cứu giúp em");

    // The returned text is exactly what `handle_message` sends back
    // out over the channel — it must already be clean here.
    let (reply, _watchdog_cut, _failure) = dispatch_turn(&state, &bot, "telegram", &incoming, false)
        .await
        .expect("turn runs");
    assert_cleaned(&reply);
    // And the persisted assistant message is the same cleaned text.
    let history = state.storage.list_session_messages("chan:telegram:default:4242");
    let assistant = history
        .iter()
        .find(|m| m.role == "assistant")
        .expect("assistant reply persisted");
    assert_cleaned(&assistant.content);
    assert_eq!(assistant.content, reply);
}

/// Harness whose turns block until the test opens the gate —
/// for proving a second channel turn WAITS for its pool grant
/// instead of being abandoned.
struct ChannelGateHarness {
    gate: Arc<tokio::sync::Semaphore>,
}

impl Harness for ChannelGateHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(&self, _req: TurnRequest) -> BoxFuture<'_, Result<TurnResult, TurnError>> {
        let gate = self.gate.clone();
        Box::pin(async move {
            let _permit = gate.acquire().await.expect("gate open");
            Ok(TurnResult {
                reply: "gated reply".to_string(),
                strategy: "auto".to_string(),
                errors: Map::new(),
            })
        })
    }
}

/// Parallel-chat P2: the channel runner no longer retries the
/// turn lock 20×250ms and abandons the message as "agent busy".
/// A second turn for the same conversation queues in the TurnPool
/// and runs when a slot frees — here both turns are for the SAME
/// session, the first is still blocked in the harness when the
/// second arrives, and the second must still be waiting (not
/// errored) after well over the old 5s abandon window's first
/// retries would have mattered; once the gate opens, both land.
#[tokio::test]
async fn channel_turn_waits_for_pool_grant_instead_of_agent_busy() {
    let dir = tempfile::tempdir().unwrap();
    let registry = FileChannelRegistry::with_base_dir(dir.path().to_path_buf());
    let storage = Arc::new(MemoryStorage::new());
    let bot = storage.create_bot(new_bot("Chan")).expect("create bot");
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let harness = Arc::new(ChannelGateHarness { gate: gate.clone() });
    let state = make_state(Arc::new(registry), storage, harness);
    let session_key = "chat:chan:telegram:default:4242";

    let st1 = state.clone();
    let b1 = bot.clone();
    let m1 = msg("21", "4242", Some("@an_dev"), "first");
    let h1 = tokio::spawn(async move { dispatch_turn(&st1, &b1, "telegram", &m1, false).await });
    // Wait until turn 1 holds a pool slot.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if state.pool.running_count(session_key) == 1 {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "turn 1 never granted");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    // Turn 2 for the same conversation: cap is 3 per conversation,
    // so it is granted too — block it in the harness as well and
    // prove a THIRD surface (the pool record) shows both active
    // with no "agent busy" error surfacing anywhere.
    let st2 = state.clone();
    let b2 = bot.clone();
    let m2 = msg("22", "4242", Some("@an_dev"), "second");
    let h2 = tokio::spawn(async move { dispatch_turn(&st2, &b2, "telegram", &m2, false).await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!h1.is_finished() && !h2.is_finished(), "both turns wait at the gate, neither abandoned");
    assert_eq!(state.pool.running_count(session_key), 2, "both turns hold pool slots concurrently");
    gate.add_permits(10);
    let (r1, _, _) = h1.await.unwrap().expect("turn 1 completes");
    let (r2, _, _) = h2.await.unwrap().expect("turn 2 completes — no agent busy");
    assert_eq!(r1, "gated reply");
    assert_eq!(r2, "gated reply");
    assert!(!state.pool.has_active(session_key), "pool drained");
}

#[tokio::test]
async fn channel_turn_dump_only_reply_becomes_placeholder() {
    let dir = tempfile::tempdir().unwrap();
    let registry = FileChannelRegistry::with_base_dir(dir.path().to_path_buf());
    let storage = Arc::new(MemoryStorage::new());
    let bot = storage.create_bot(new_bot("Chan")).expect("create bot");
    let harness = Arc::new(FixedHarness {
        reply: "```json\n{\"pack\": \"fenced-dump-marker\"}\n```".to_string(),
        prompts: Arc::new(Mutex::new(Vec::new())),
    });
    let state = make_state(Arc::new(registry), storage, harness);
    let incoming = msg("11", "4242", Some("@an_dev"), "tra cứu giúp em");

    // A reply that is nothing but a dump degrades to the same
    // one-line placeholder the UI DM/group paths produce.
    let (reply, _watchdog_cut, _failure) = dispatch_turn(&state, &bot, "telegram", &incoming, false)
        .await
        .expect("turn runs");
    assert_eq!(reply, "Đã xử lý xong phần việc này.");
    let history = state.storage.list_session_messages("chan:telegram:default:4242");
    let assistant = history
        .iter()
        .find(|m| m.role == "assistant")
        .expect("assistant reply persisted");
    assert_eq!(assistant.content, reply);
}

// ---------------------------------------------------------------------------
// Integration: mock Discord API (REST polling)
// ---------------------------------------------------------------------------

/// A tiny stateful stand-in for the Discord API: `GET /users/@me`
/// answers the bot identity, `GET /channels/<id>/messages` answers
/// the stored messages newer than `after` (newest-first, like the
/// real API), `POST /channels/<id>/messages` records the send.
struct MockDiscord {
    url: String,
    sends: Arc<Mutex<Vec<String>>>,
    requests: Arc<Mutex<Vec<String>>>,
    messages: Arc<Mutex<Vec<serde_json::Value>>>,
    task: tokio::task::JoinHandle<()>,
}

fn discord_message(id: &str, author_id: &str, username: &str, content: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "channel_id": "chan1",
        "author": {"id": author_id, "username": username},
        "content": content,
        "timestamp": "2026-10-22T00:00:00+00:00",
    })
}

async fn mock_discord(messages: Vec<serde_json::Value>) -> MockDiscord {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock discord");
    let addr = listener.local_addr().expect("mock addr");
    let messages = Arc::new(Mutex::new(messages));
    let sends = Arc::new(Mutex::new(Vec::new()));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (m, s, r) = (messages.clone(), sends.clone(), requests.clone());
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let (m, s, r) = (m.clone(), s.clone(), r.clone());
            tokio::spawn(async move {
                let mut req: Vec<u8> = Vec::new();
                let mut buf = vec![0u8; 8192];
                let header_end = loop {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            req.extend_from_slice(&buf[..n]);
                            if let Some(pos) =
                                req.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                break pos + 4;
                            }
                        }
                    }
                };
                let headers = String::from_utf8_lossy(&req[..header_end]).into_owned();
                let content_len = headers
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while req.len() < header_end + content_len {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&req).into_owned();
                let request_line = text.lines().next().unwrap_or("").to_string();
                r.lock().unwrap().push(request_line.clone());
                let body = if request_line.starts_with("GET /users/@me") {
                    r#"{"id":"999","username":"diasi","global_name":"Diasi"}"#.to_string()
                } else if request_line.starts_with("POST /channels/") {
                    s.lock().unwrap().push(text);
                    r#"{"id":"5001","content":"pong from bot"}"#.to_string()
                } else if request_line.starts_with("GET /channels/") {
                    let after = request_line
                        .split("after=")
                        .nth(1)
                        .and_then(|rest| {
                            rest.split(|c: char| !c.is_ascii_digit())
                                .next()
                                .and_then(|n| n.parse::<u64>().ok())
                        });
                    let mut page: Vec<serde_json::Value> = m
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|msg| {
                            let id = msg
                                .get("id")
                                .and_then(serde_json::Value::as_str)
                                .and_then(|s| s.parse::<u64>().ok())
                                .unwrap_or(0);
                            after.map(|a| id > a).unwrap_or(true)
                        })
                        .cloned()
                        .collect();
                    // Discord answers newest-first.
                    page.sort_by_key(|msg| {
                        std::cmp::Reverse(
                            msg.get("id")
                                .and_then(serde_json::Value::as_str)
                                .and_then(|s| s.parse::<u64>().ok())
                                .unwrap_or(0),
                        )
                    });
                    serde_json::Value::Array(page).to_string()
                } else {
                    "{}".to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    MockDiscord {
        url: format!("http://{addr}"),
        sends,
        requests,
        messages,
        task,
    }
}

#[tokio::test]
async fn discord_auto_reply_end_to_end_cursor_and_restart() {
    // Pre-binding history: an old user question and a bot post. The
    // first cycle must bootstrap the cursor past both and answer
    // neither.
    let mock = mock_discord(vec![
        discord_message("100", "999", "diasi", "bot startup note"),
        discord_message("101", "777", "an_dev", "old question"),
    ])
    .await;

    let dir = tempfile::tempdir().unwrap();
    let storage = Arc::new(MemoryStorage::new());
    let bot = storage.create_bot(new_bot("Chan")).expect("create bot");

    let channels_dir = dir.path().join("channels");
    std::fs::create_dir_all(&channels_dir).unwrap();
    std::fs::write(
        channels_dir.join("discord.json"),
        serde_json::json!({
            "token": "DISCORDTOKEN",
            "bot_username": "diasi",
            "connected_at": "2026-10-22T00:00:00",
            "bot_id": bot.id,
            "auto_reply": true,
            "poll_channel_ids": ["chan1"],
        })
        .to_string(),
    )
    .unwrap();
    let registry = FileChannelRegistry::with_base_dir_and_apis(
        dir.path().to_path_buf(),
        mock.url.clone(),
        mock.url.clone(),
        mock.url.clone(),
        mock.url.clone(),
        mock.url.clone(),
        mock.url.clone(),
        mock.url.clone(),
    );
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let harness = Arc::new(FixedHarness {
        reply: "pong from bot".to_string(),
        prompts: prompts.clone(),
    });
    let state = make_state(Arc::new(registry), storage, harness);
    let binding = state
        .channels
        .auto_reply_binding("discord")
        .expect("binding present");
    assert_eq!(binding.poll_channel_ids, vec!["chan1".to_string()]);

    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_TURNS));

    // Cycle 1: bootstrap only — cursor persisted at the newest
    // pre-existing message, no turn, no send.
    let book = RunnerBook::default();
    process_channel(&state, &book, &sem, "discord", &binding)
        .await
        .expect("bootstrap cycle");
    assert_eq!(mock.sends.lock().unwrap().len(), 0);
    assert_eq!(prompts.lock().unwrap().len(), 0);
    assert_eq!(
        state.storage.channel_poll_cursor("discord", "chan1").as_deref(),
        Some("101")
    );

    // New traffic: one user message and one post by the bot account
    // itself (author id == the bot's user id).
    mock.messages.lock().unwrap().push(discord_message(
        "102",
        "777",
        "an_dev",
        "hello discord bot",
    ));
    mock.messages.lock().unwrap().push(discord_message(
        "103",
        "999",
        "diasi",
        "bot posted via another tool",
    ));

    // Cycle 2: exactly one turn + one reply (for the user message);
    // the bot's own post is filtered by author id; the cursor
    // advances past it anyway.
    process_channel(&state, &book, &sem, "discord", &binding)
        .await
        .expect("second cycle");
    {
        let sends = mock.sends.lock().unwrap();
        assert_eq!(sends.len(), 1, "sends: {sends:?}");
        assert!(sends[0].contains("pong from bot"), "send: {}", sends[0]);
        assert!(
            sends[0].starts_with("POST /channels/chan1/messages "),
            "send: {}",
            sends[0]
        );
    }
    {
        let prompts = prompts.lock().unwrap();
        assert_eq!(prompts.len(), 1);
        assert!(
            prompts[0].contains("hello discord bot"),
            "prompt: {}",
            prompts[0]
        );
    }
    assert_eq!(
        state.storage.channel_poll_cursor("discord", "chan1").as_deref(),
        Some("103")
    );
    assert_eq!(
        state
            .storage
            .list_session_messages("chan:discord:default:chan1")
            .len(),
        2
    );
    // The bot identity was fetched exactly once across both cycles.
    assert_eq!(
        mock.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.starts_with("GET /users/@me"))
            .count(),
        1
    );

    // Cycle 3 after a "restart" (fresh per-process book, same
    // persisted storage): the poll resumes from the persisted cursor
    // and nothing is redelivered.
    let book2 = RunnerBook::default();
    process_channel(&state, &book2, &sem, "discord", &binding)
        .await
        .expect("restart cycle");
    assert_eq!(mock.sends.lock().unwrap().len(), 1);
    assert_eq!(prompts.lock().unwrap().len(), 1);
    assert!(
        mock.requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.contains("after=103")),
        "requests: {:?}",
        mock.requests.lock().unwrap()
    );

    mock.task.abort();
}

// ---------------------------------------------------------------------------
// BBP dual-read session keys (§10.4 / Amendment A) + dual-stack send
// ---------------------------------------------------------------------------

#[tokio::test]
async fn redrive_turn_carries_recovery_note_first_attempt_does_not() {
    // F8: a re-driven turn's prompt warns the model that an
    // earlier attempt may already have acted; a first attempt's
    // prompt is byte-identical to the pre-F8 shape (no note).
    let dir = tempfile::tempdir().unwrap();
    let registry = FileChannelRegistry::with_base_dir(dir.path().to_path_buf());
    let storage = Arc::new(MemoryStorage::new());
    let bot = storage.create_bot(new_bot("Chan")).expect("create bot");
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let harness = Arc::new(FixedHarness {
        reply: "pong".to_string(),
        prompts: prompts.clone(),
    });
    let state = make_state(Arc::new(registry), storage, harness);
    let incoming = msg("31", "777", Some("@an_dev"), "do the thing");
    dispatch_turn(&state, &bot, "telegram", &incoming, false)
        .await
        .expect("first turn runs");
    dispatch_turn(&state, &bot, "telegram", &incoming, true)
        .await
        .expect("redrive turn runs");
    let prompts = prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    assert!(
        !prompts[0].contains("Re-drive note"),
        "first attempt must not carry the note"
    );
    assert!(
        prompts[1].contains("Re-drive note")
            && prompts[1].contains("check before repeating"),
        "re-drive must carry the recovery note"
    );
}

#[test]
fn pick_session_id_exact_strings_both_branches() {
    // Legacy branch: the pre-BBP key, byte-for-byte.
    assert_eq!(
        pick_session_id(true, "telegram", "123"),
        "chan_telegram_123"
    );
    // Fresh branch: the BBP routing string for account "default".
    assert_eq!(
        pick_session_id(false, "telegram", "123"),
        "chan:telegram:default:123"
    );
}

#[tokio::test]
async fn legacy_session_history_keeps_resolving_to_legacy_key() {
    // A conversation with history under the legacy key must keep
    // resolving to it (dual-read): the new turn's messages land in
    // the SAME session, so the stored history still loads whole.
    let dir = tempfile::tempdir().unwrap();
    let registry = FileChannelRegistry::with_base_dir(dir.path().to_path_buf());
    let storage = Arc::new(MemoryStorage::new());
    let bot = storage.create_bot(new_bot("Chan")).expect("create bot");
    storage.append_session_message("chan_telegram_4242", "user", "earlier question");
    storage.append_session_message("chan_telegram_4242", "assistant", "earlier answer");
    let harness = Arc::new(FixedHarness {
        reply: "pong from bot".to_string(),
        prompts: Arc::new(Mutex::new(Vec::new())),
    });
    let state = make_state(Arc::new(registry), storage, harness);
    let incoming = msg("21", "4242", Some("@an_dev"), "follow up");

    let (reply, _watchdog_cut, _failure) = dispatch_turn(&state, &bot, "telegram", &incoming, false)
        .await
        .expect("turn runs");
    assert_eq!(reply, "pong from bot");
    // History = the 2 seeded messages + this turn's user/assistant.
    let history = state.storage.list_session_messages("chan_telegram_4242");
    assert_eq!(history.len(), 4);
    assert_eq!(history[0].content, "earlier question");
    assert_eq!(history[3].content, "pong from bot");
    // Nothing leaked into the new-style key.
    assert!(state
        .storage
        .list_session_messages("chan:telegram:default:4242")
        .is_empty());
}

#[tokio::test]
async fn fresh_conversation_resolves_to_new_routing_key() {
    let dir = tempfile::tempdir().unwrap();
    let registry = FileChannelRegistry::with_base_dir(dir.path().to_path_buf());
    let storage = Arc::new(MemoryStorage::new());
    let bot = storage.create_bot(new_bot("Chan")).expect("create bot");
    let harness = Arc::new(FixedHarness {
        reply: "pong from bot".to_string(),
        prompts: Arc::new(Mutex::new(Vec::new())),
    });
    let state = make_state(Arc::new(registry), storage, harness);
    let incoming = msg("21", "999", Some("@an_dev"), "first ever");

    dispatch_turn(&state, &bot, "telegram", &incoming, false)
        .await
        .expect("turn runs");
    assert_eq!(
        state
            .storage
            .list_session_messages("chan:telegram:default:999")
            .len(),
        2
    );
    assert!(state
        .storage
        .list_session_messages("chan_telegram_999")
        .is_empty());
}

#[tokio::test]
async fn send_reply_prefers_adapter_when_registered() {
    use crate::server::channels::adapter::{AdapterRegistry, TelegramAdapter};
    // Two independent mock Telegram APIs: the legacy registry points
    // at A, the BBP adapter at B. Both answer sendMessage with id
    // 555, so WHICH server recorded the send is the proof of path.
    let legacy_mock = mock_telegram(r#"{"ok":true,"result":[]}"#).await;
    let adapter_mock = mock_telegram(r#"{"ok":true,"result":[]}"#).await;

    let dir = tempfile::tempdir().unwrap();
    let channels_dir = dir.path().join("channels");
    std::fs::create_dir_all(&channels_dir).unwrap();
    std::fs::write(
        channels_dir.join("telegram.json"),
        serde_json::json!({
            "token": "123456:TESTTOKEN",
            "bot_username": "diasi_bot",
            "connected_at": "2026-10-21T00:00:00",
        })
        .to_string(),
    )
    .unwrap();
    let registry = FileChannelRegistry::with_base_dir_and_apis(
        dir.path().to_path_buf(),
        legacy_mock.url.clone(),
        legacy_mock.url.clone(),
        legacy_mock.url.clone(),
        legacy_mock.url.clone(),
        legacy_mock.url.clone(),
        legacy_mock.url.clone(),
        legacy_mock.url.clone(),
    );
    let storage = Arc::new(MemoryStorage::new());
    let harness = Arc::new(FixedHarness {
        reply: "unused".to_string(),
        prompts: Arc::new(Mutex::new(Vec::new())),
    });
    let mut state = make_state(Arc::new(registry), storage, harness);
    let adapters = AdapterRegistry::new();
    adapters.register_adapter(
        "telegram",
        Arc::new(TelegramAdapter::new(
            dir.path().to_path_buf(),
            adapter_mock.url.clone(),
        )),
    );
    state.channel_adapters = Arc::new(adapters);

    let sent = send_reply(&state, "telegram", "4242", "hello adapter")
        .await
        .expect("send via adapter");
    assert_eq!(sent.as_deref(), Some("555"));
    // The adapter's API got the send; the legacy API got nothing.
    {
        let sends = adapter_mock.sends.lock().unwrap();
        assert_eq!(sends.len(), 1, "adapter sends: {sends:?}");
        assert!(sends[0].contains("hello adapter"), "send: {}", sends[0]);
    }
    assert_eq!(legacy_mock.sends.lock().unwrap().len(), 0);
    legacy_mock.task.abort();
    adapter_mock.task.abort();
}

#[tokio::test]
async fn send_reply_legacy_path_still_sends_with_empty_adapter_registry() {
    // Amendment A coexistence: with NO adapter registered, the
    // legacy match sends exactly as before.
    let legacy_mock = mock_telegram(r#"{"ok":true,"result":[]}"#).await;
    let dir = tempfile::tempdir().unwrap();
    let channels_dir = dir.path().join("channels");
    std::fs::create_dir_all(&channels_dir).unwrap();
    std::fs::write(
        channels_dir.join("telegram.json"),
        serde_json::json!({
            "token": "123456:TESTTOKEN",
            "bot_username": "diasi_bot",
            "connected_at": "2026-10-21T00:00:00",
        })
        .to_string(),
    )
    .unwrap();
    let registry = FileChannelRegistry::with_base_dir_and_apis(
        dir.path().to_path_buf(),
        legacy_mock.url.clone(),
        legacy_mock.url.clone(),
        legacy_mock.url.clone(),
        legacy_mock.url.clone(),
        legacy_mock.url.clone(),
        legacy_mock.url.clone(),
        legacy_mock.url.clone(),
    );
    let storage = Arc::new(MemoryStorage::new());
    let harness = Arc::new(FixedHarness {
        reply: "unused".to_string(),
        prompts: Arc::new(Mutex::new(Vec::new())),
    });
    // make_state wires an EMPTY AdapterRegistry by default.
    let state = make_state(Arc::new(registry), storage, harness);
    assert!(state.channel_adapters.adapter("telegram").is_none());

    let sent = send_reply(&state, "telegram", "4242", "hello legacy")
        .await
        .expect("send via legacy");
    assert_eq!(sent.as_deref(), Some("555"));
    let sends = legacy_mock.sends.lock().unwrap();
    assert_eq!(sends.len(), 1, "legacy sends: {sends:?}");
    assert!(sends[0].contains("hello legacy"), "send: {}", sends[0]);
    drop(sends);
    legacy_mock.task.abort();
}

// ---------------------------------------------------------------------------
// BBP bridge ingestion (P1): zalo-personal end-to-end through the
// runner — fake BBP bridge → subscription drain → runner turn →
// reply lands back as a `message.send` action on the bridge.
// ---------------------------------------------------------------------------

/// A fake BBP bridge (std-thread server, the adapter.rs pattern):
/// hello, a cursor-aware drain that yields ONE `message.created`
/// envelope (then nothing), and an actions endpoint that records
/// every raw request and answers `ok` echoing the `action_id`.
struct FakeBridge {
    url: String,
    actions: Arc<Mutex<Vec<String>>>,
}

fn fake_bridge(self_event: bool) -> FakeBridge {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind fake bridge");
    let addr = listener.local_addr().expect("fake bridge addr");
    let actions = Arc::new(Mutex::new(Vec::new()));
    let recorded = actions.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { continue };
            let recorded = recorded.clone();
            std::thread::spawn(move || {
                let mut req: Vec<u8> = Vec::new();
                let mut buf = vec![0u8; 8192];
                let header_end = loop {
                    match sock.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            req.extend_from_slice(&buf[..n]);
                            if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                        }
                    }
                };
                let headers = String::from_utf8_lossy(&req[..header_end]).into_owned();
                let content_len = headers
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while req.len() < header_end + content_len {
                    match sock.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&req).into_owned();
                let request_line = text.lines().next().unwrap_or("").to_string();
                let body = if request_line.starts_with("GET /bbp/v1/hello") {
                    serde_json::json!({
                        "bridge_id": "zalo-personal",
                        "bridge_version": "0.1.0",
                        "protocol_versions": [1],
                        "instance_id": "inst-fake",
                        "manifest_version": 1,
                        "login_state": "connected",
                        "capabilities_hash": "abc123",
                    })
                    .to_string()
                } else if request_line.starts_with("GET /bbp/v1/events/drain") {
                    // Cursor-aware: the envelope is delivered once;
                    // a drain after its event_id returns nothing.
                    if request_line.contains("after=ev-1") {
                        "[]".to_string()
                    } else {
                        let address = serde_json::json!({
                            "channel_id": "zalo-personal",
                            "account_id": "default",
                            "conversation_id": "peer-1",
                            "conversation_kind": "direct",
                        });
                        let author = serde_json::json!({
                            "platform_user_id": "peer-1",
                            "display_name": "Peer One",
                        });
                        serde_json::json!([{
                            "protocol": "bbp",
                            "version": 1,
                            "type": "event",
                            "event_id": "ev-1",
                            "ts": "2026-10-28T00:00:00Z",
                            "channel_id": "zalo-personal",
                            "account_id": "default",
                            "kind": "message.created",
                            "address": address,
                            "actor": author,
                            "message": {
                                "message_id": "zm-1",
                                "address": address,
                                "author": author,
                                "content": [{ "type": "text", "text": "hello zalo bot" }],
                                "ts": "2026-10-28T00:00:00Z",
                            },
                            "data": { "self": self_event },
                        }])
                        .to_string()
                    }
                } else if request_line.starts_with("POST /bbp/v1/actions") {
                    recorded.lock().unwrap().push(text.clone());
                    let payload = text.split("\r\n\r\n").nth(1).unwrap_or("");
                    let parsed: serde_json::Value =
                        serde_json::from_str(payload).unwrap_or(serde_json::json!({}));
                    let action_id = parsed["action_id"].as_str().unwrap_or("").to_string();
                    serde_json::json!({
                        "status": "ok",
                        "retcode": 0,
                        "data": { "message_id": "zm-out" },
                        "echo": action_id,
                    })
                    .to_string()
                } else {
                    "{}".to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes());
            });
        }
    });
    FakeBridge {
        url: format!("http://{addr}"),
        actions,
    }
}

/// Build the P1 end-to-end state: a temp Dias home with a stored
/// `zalo-personal` binding (token placeholder + auto-reply opt-in,
/// the shape `load_channel` resolves), the fake bridge registered
/// in registry v2, and a fixed-reply harness.
fn zalo_bridge_state(
    dir: &std::path::Path,
    bridge_url: &str,
    prompts: Arc<Mutex<Vec<String>>>,
) -> AppState {
    let storage = Arc::new(MemoryStorage::new());
    let bot = storage.create_bot(new_bot("Chan")).expect("create bot");
    let channels_dir = dir.join("channels");
    std::fs::create_dir_all(&channels_dir).unwrap();
    std::fs::write(
        channels_dir.join("zalo-personal.json"),
        serde_json::json!({
            "token": "zalo-personal-configured",
            "connected_at": "2026-10-28T00:00:00",
            "bot_id": bot.id,
            "auto_reply": true,
        })
        .to_string(),
    )
    .unwrap();
    let registry = FileChannelRegistry::with_base_dir(dir.to_path_buf());
    let harness = Arc::new(FixedHarness {
        reply: "pong from bot".to_string(),
        prompts,
    });
    let mut state = make_state(Arc::new(registry), storage, harness);
    let adapters = AdapterRegistry::new();
    adapters.register_bridge(
        "zalo-personal",
        Arc::new(BridgeClient::new(
            "zalo-personal",
            bridge_url,
            Some("fake-token".to_string()),
            ChannelManifest::builtin_zalo_personal(),
        )),
    );
    state.channel_adapters = Arc::new(adapters);
    state
}

#[tokio::test]
async fn zalo_personal_auto_reply_end_to_end_via_run_cycle() {
    let bridge = fake_bridge(false);
    let dir = tempfile::tempdir().unwrap();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let state = zalo_bridge_state(dir.path(), &bridge.url, prompts.clone());

    // The binding resolves for the arbitrary id `zalo-personal`
    // even though it is not in the legacy KNOWN_CHANNELS list.
    let binding = state
        .channels
        .auto_reply_binding("zalo-personal")
        .expect("zalo-personal binding present");

    // Drive full cycles (the path the production loop takes):
    // cycle 1 starts the subscription, a later cycle drains the
    // delivered envelope, dispatches the turn and sends the reply.
    let book = RunnerBook::default();
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_TURNS));
    for _ in 0..50 {
        run_cycle(&state, &book, &sem).await;
        if !bridge.actions.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    // Exactly one action call: message.send back to the envelope's
    // conversation, carrying the harness reply as one text segment.
    let actions = bridge.actions.lock().unwrap();
    assert_eq!(actions.len(), 1, "recorded actions: {actions:?}");
    assert!(
        actions[0].starts_with("POST /bbp/v1/actions "),
        "action request: {}",
        actions[0]
    );
    let body = actions[0].split("\r\n\r\n").nth(1).expect("action body");
    let sent: serde_json::Value = serde_json::from_str(body).expect("action body is json");
    assert_eq!(sent["action"], "message.send");
    assert_eq!(sent["address"]["conversation_id"], "peer-1");
    assert_eq!(sent["address"]["channel_id"], "zalo-personal");
    assert_eq!(
        sent["params"]["content"][0],
        serde_json::json!({ "type": "text", "text": "pong from bot" })
    );
    drop(actions);

    // The turn saw the inbound text (via the binding's bot).
    let prompts = prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("hello zalo bot"), "prompt: {}", prompts[0]);
    let _ = binding;
}

#[tokio::test]
async fn zalo_personal_self_event_is_never_answered() {
    // data.self == true: the account owner's own send echoed by the
    // bridge — the runner must not turn it into a reply.
    let bridge = fake_bridge(true);
    let dir = tempfile::tempdir().unwrap();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let state = zalo_bridge_state(dir.path(), &bridge.url, prompts.clone());

    let book = RunnerBook::default();
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_TURNS));
    // Enough cycles + time for the subscription to deliver the
    // envelope and for it to be drained and (not) dispatched.
    for _ in 0..12 {
        run_cycle(&state, &book, &sem).await;
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }

    assert!(
        bridge.actions.lock().unwrap().is_empty(),
        "self events must produce no action call: {:?}",
        bridge.actions.lock().unwrap()
    );
    assert!(
        prompts.lock().unwrap().is_empty(),
        "self events must not run a turn"
    );
}

// ---------------------------------------------------------------------------
// BBP bridge ingestion (P2): whatsapp-personal end-to-end through
// the runner — same channel-agnostic Bridge path as Zalo, plus the
// risk-ack gate's runner-visible consequence: with no handle
// registered (the supervisor withholds it until the stored channel
// carries binding + risk acknowledgement), nothing is ingested.
// ---------------------------------------------------------------------------

/// A fake BBP bridge for whatsapp-personal: hello, a cursor-aware
/// drain yielding ONE `message.created` envelope, and an actions
/// endpoint recording every raw request.
fn fake_whatsapp_bridge(self_event: bool) -> FakeBridge {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind fake bridge");
    let addr = listener.local_addr().expect("fake bridge addr");
    let actions = Arc::new(Mutex::new(Vec::new()));
    let recorded = actions.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { continue };
            let recorded = recorded.clone();
            std::thread::spawn(move || {
                let mut req: Vec<u8> = Vec::new();
                let mut buf = vec![0u8; 8192];
                let header_end = loop {
                    match sock.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            req.extend_from_slice(&buf[..n]);
                            if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                        }
                    }
                };
                let headers = String::from_utf8_lossy(&req[..header_end]).into_owned();
                let content_len = headers
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while req.len() < header_end + content_len {
                    match sock.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&req).into_owned();
                let request_line = text.lines().next().unwrap_or("").to_string();
                let body = if request_line.starts_with("GET /bbp/v1/hello") {
                    serde_json::json!({
                        "bridge_id": "whatsapp-personal",
                        "bridge_version": "0.1.0",
                        "protocol_versions": [1],
                        "instance_id": "inst-fake-wa",
                        "manifest_version": 1,
                        "login_state": "connected",
                        "capabilities_hash": "abc123",
                    })
                    .to_string()
                } else if request_line.starts_with("GET /bbp/v1/events/drain") {
                    if request_line.contains("after=ev-1") {
                        "[]".to_string()
                    } else {
                        let address = serde_json::json!({
                            "channel_id": "whatsapp-personal",
                            "account_id": "default",
                            "conversation_id": "peer-1",
                            "conversation_kind": "direct",
                        });
                        let author = serde_json::json!({
                            "platform_user_id": "peer-1",
                            "display_name": "Peer One",
                        });
                        serde_json::json!([{
                            "protocol": "bbp",
                            "version": 1,
                            "type": "event",
                            "event_id": "ev-1",
                            "ts": "2026-10-28T00:00:00Z",
                            "channel_id": "whatsapp-personal",
                            "account_id": "default",
                            "kind": "message.created",
                            "address": address,
                            "actor": author,
                            "message": {
                                "message_id": "wm-1",
                                "address": address,
                                "author": author,
                                "content": [{ "type": "text", "text": "hello whatsapp bot" }],
                                "ts": "2026-10-28T00:00:00Z",
                            },
                            "data": { "self": self_event },
                        }])
                        .to_string()
                    }
                } else if request_line.starts_with("POST /bbp/v1/actions") {
                    recorded.lock().unwrap().push(text.clone());
                    let payload = text.split("\r\n\r\n").nth(1).unwrap_or("");
                    let parsed: serde_json::Value =
                        serde_json::from_str(payload).unwrap_or(serde_json::json!({}));
                    let action_id = parsed["action_id"].as_str().unwrap_or("").to_string();
                    serde_json::json!({
                        "status": "ok",
                        "retcode": 0,
                        "data": { "message_id": "wm-out" },
                        "echo": action_id,
                    })
                    .to_string()
                } else {
                    "{}".to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes());
            });
        }
    });
    FakeBridge {
        url: format!("http://{addr}"),
        actions,
    }
}

/// WhatsApp counterpart of `zalo_bridge_state`: the stored channel
/// carries the bot binding AND the risk acknowledgement (the gate
/// inputs), and — when `register_handle` — the bridge handle the
/// supervisor would have registered after hello + ack conveyance.
fn whatsapp_bridge_state(
    dir: &std::path::Path,
    bridge_url: &str,
    prompts: Arc<Mutex<Vec<String>>>,
    register_handle: bool,
) -> AppState {
    let storage = Arc::new(MemoryStorage::new());
    let bot = storage.create_bot(new_bot("Chan")).expect("create bot");
    let channels_dir = dir.join("channels");
    std::fs::create_dir_all(&channels_dir).unwrap();
    std::fs::write(
        channels_dir.join("whatsapp-personal.json"),
        serde_json::json!({
            "token": "whatsapp-personal-configured",
            "connected_at": "2026-10-28T00:00:00",
            "bot_id": bot.id,
            "auto_reply": true,
            "risk_acknowledged": true,
            "risk_acknowledged_at": "2026-10-28T00:00:00",
        })
        .to_string(),
    )
    .unwrap();
    let registry = FileChannelRegistry::with_base_dir(dir.to_path_buf());
    let harness = Arc::new(FixedHarness {
        reply: "pong from bot".to_string(),
        prompts,
    });
    let mut state = make_state(Arc::new(registry), storage, harness);
    if register_handle {
        let adapters = AdapterRegistry::new();
        adapters.register_bridge(
            "whatsapp-personal",
            Arc::new(BridgeClient::new(
                "whatsapp-personal",
                bridge_url,
                Some("fake-token".to_string()),
                ChannelManifest::builtin_whatsapp_personal(),
            )),
        );
        state.channel_adapters = Arc::new(adapters);
    }
    state
}

#[tokio::test]
async fn whatsapp_personal_auto_reply_end_to_end_via_run_cycle() {
    let bridge = fake_whatsapp_bridge(false);
    let dir = tempfile::tempdir().unwrap();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let state = whatsapp_bridge_state(dir.path(), &bridge.url, prompts.clone(), true);

    let binding = state
        .channels
        .auto_reply_binding("whatsapp-personal")
        .expect("whatsapp-personal binding present");
    let _ = binding;

    let book = RunnerBook::default();
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_TURNS));
    for _ in 0..50 {
        run_cycle(&state, &book, &sem).await;
        if !bridge.actions.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    let actions = bridge.actions.lock().unwrap();
    assert_eq!(actions.len(), 1, "recorded actions: {actions:?}");
    let body = actions[0].split("\r\n\r\n").nth(1).expect("action body");
    let sent: serde_json::Value = serde_json::from_str(body).expect("action body is json");
    assert_eq!(sent["action"], "message.send");
    assert_eq!(sent["address"]["conversation_id"], "peer-1");
    assert_eq!(sent["address"]["channel_id"], "whatsapp-personal");
    assert_eq!(
        sent["params"]["content"][0],
        serde_json::json!({ "type": "text", "text": "pong from bot" })
    );
    drop(actions);

    let prompts = prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    assert!(
        prompts[0].contains("hello whatsapp bot"),
        "prompt: {}",
        prompts[0]
    );
}

#[tokio::test]
async fn whatsapp_personal_self_event_is_never_answered() {
    // data.self == true (the account owner's own send, echoed by
    // the bridge, e.g. a fromMe message): never answered.
    let bridge = fake_whatsapp_bridge(true);
    let dir = tempfile::tempdir().unwrap();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let state = whatsapp_bridge_state(dir.path(), &bridge.url, prompts.clone(), true);

    let book = RunnerBook::default();
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_TURNS));
    for _ in 0..12 {
        run_cycle(&state, &book, &sem).await;
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }

    assert!(
        bridge.actions.lock().unwrap().is_empty(),
        "self events must produce no action call: {:?}",
        bridge.actions.lock().unwrap()
    );
    assert!(
        prompts.lock().unwrap().is_empty(),
        "self events must not run a turn"
    );
}

#[tokio::test]
async fn whatsapp_personal_without_handle_ingests_nothing() {
    // The risk-ack gate's runner-visible consequence: the
    // supervisor registers NO handle while the ack is missing, so
    // the runner has no bridge to drain — the channel is inert even
    // though a bridge process answers and a binding exists.
    let bridge = fake_whatsapp_bridge(false);
    let dir = tempfile::tempdir().unwrap();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let state = whatsapp_bridge_state(dir.path(), &bridge.url, prompts.clone(), false);
    assert!(
        state.channel_adapters.adapter("whatsapp-personal").is_none(),
        "precondition: no handle registered"
    );

    let book = RunnerBook::default();
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_TURNS));
    for _ in 0..6 {
        run_cycle(&state, &book, &sem).await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    assert!(bridge.actions.lock().unwrap().is_empty());
    assert!(prompts.lock().unwrap().is_empty());
}
// ---------------------------------------------------------------------------
// BBP bridge ingestion (P5): facebook-personal end-to-end through
// the runner — same channel-agnostic Bridge path as Zalo/WhatsApp.
// The handle under test is the one the discovery-only supervisor
// registers after endpoint-file adoption; with no handle (bridge
// absent / not logged in) the channel is inert.
// ---------------------------------------------------------------------------

/// A fake BBP bridge for facebook-personal: hello, a drain yielding
/// ONE `message.created` envelope, and an actions endpoint
/// recording every raw request. With `redeliver`, the drain ignores
/// the cursor and returns the SAME envelope on every poll (a bridge
/// re-delivering after a restart — the runner's seen-id claim is
/// what must keep it to exactly one reply).
fn fake_facebook_bridge(self_event: bool, redeliver: bool) -> FakeBridge {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind fake bridge");
    let addr = listener.local_addr().expect("fake bridge addr");
    let actions = Arc::new(Mutex::new(Vec::new()));
    let recorded = actions.clone();
    // Redelivery is bounded to exactly two deliveries of the same
    // envelope (the duplicate case under test) — an unbounded
    // redeliver would make the client's drain loop spin.
    let drain_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { continue };
            let recorded = recorded.clone();
            let drain_count = drain_count.clone();
            std::thread::spawn(move || {
                let mut req: Vec<u8> = Vec::new();
                let mut buf = vec![0u8; 8192];
                let header_end = loop {
                    match sock.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            req.extend_from_slice(&buf[..n]);
                            if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                        }
                    }
                };
                let headers = String::from_utf8_lossy(&req[..header_end]).into_owned();
                let content_len = headers
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while req.len() < header_end + content_len {
                    match sock.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&req).into_owned();
                let request_line = text.lines().next().unwrap_or("").to_string();
                let body = if request_line.starts_with("GET /bbp/v1/hello") {
                    serde_json::json!({
                        "bridge_id": "facebook-personal",
                        "bridge_version": "0.1.0",
                        "protocol_versions": [1],
                        "instance_id": "inst-fake-fb",
                        "manifest_version": 1,
                        "login_state": "connected",
                        "capabilities_hash": "abc123",
                    })
                    .to_string()
                } else if request_line.starts_with("GET /bbp/v1/events/drain") {
                    let drain_no =
                        drain_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let deliver = if redeliver {
                        drain_no < 2
                    } else {
                        !request_line.contains("after=ev-1")
                    };
                    if !deliver {
                        "[]".to_string()
                    } else {
                        let address = serde_json::json!({
                            "channel_id": "facebook-personal",
                            "account_id": "default",
                            "conversation_id": "peer-1",
                            "conversation_kind": "direct",
                        });
                        let author = serde_json::json!({
                            "platform_user_id": "peer-1",
                            "display_name": "Peer One",
                        });
                        serde_json::json!([{
                            "protocol": "bbp",
                            "version": 1,
                            "type": "event",
                            "event_id": "ev-1",
                            "ts": "2026-10-28T00:00:00Z",
                            "channel_id": "facebook-personal",
                            "account_id": "default",
                            "kind": "message.created",
                            "address": address,
                            "actor": author,
                            "message": {
                                "message_id": "fm-1",
                                "address": address,
                                "author": author,
                                "content": [{ "type": "text", "text": "hello facebook bot" }],
                                "ts": "2026-10-28T00:00:00Z",
                            },
                            "data": { "self": self_event },
                        }])
                        .to_string()
                    }
                } else if request_line.starts_with("POST /bbp/v1/actions") {
                    recorded.lock().unwrap().push(text.clone());
                    let payload = text.split("\r\n\r\n").nth(1).unwrap_or("");
                    let parsed: serde_json::Value =
                        serde_json::from_str(payload).unwrap_or(serde_json::json!({}));
                    let action_id = parsed["action_id"].as_str().unwrap_or("").to_string();
                    serde_json::json!({
                        "status": "ok",
                        "retcode": 0,
                        "data": { "message_id": "fm-out" },
                        "echo": action_id,
                    })
                    .to_string()
                } else {
                    "{}".to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes());
            });
        }
    });
    FakeBridge {
        url: format!("http://{addr}"),
        actions,
    }
}

/// Facebook counterpart of `zalo_bridge_state`: a stored
/// `facebook-personal` binding (token placeholder + auto-reply
/// opt-in) and — when `register_handle` — the Bridge handle the
/// discovery-only supervisor registered after adoption.
fn facebook_bridge_state(
    dir: &std::path::Path,
    bridge_url: &str,
    prompts: Arc<Mutex<Vec<String>>>,
    register_handle: bool,
) -> AppState {
    let storage = Arc::new(MemoryStorage::new());
    let bot = storage.create_bot(new_bot("Chan")).expect("create bot");
    let channels_dir = dir.join("channels");
    std::fs::create_dir_all(&channels_dir).unwrap();
    std::fs::write(
        channels_dir.join("facebook-personal.json"),
        serde_json::json!({
            "token": "facebook-personal-configured",
            "connected_at": "2026-10-28T00:00:00",
            "bot_id": bot.id,
            "auto_reply": true,
        })
        .to_string(),
    )
    .unwrap();
    let registry = FileChannelRegistry::with_base_dir(dir.to_path_buf());
    let harness = Arc::new(FixedHarness {
        reply: "pong from bot".to_string(),
        prompts,
    });
    let mut state = make_state(Arc::new(registry), storage, harness);
    if register_handle {
        let adapters = AdapterRegistry::new();
        adapters.register_bridge(
            "facebook-personal",
            Arc::new(BridgeClient::new(
                "facebook-personal",
                bridge_url,
                Some("fake-token".to_string()),
                ChannelManifest::builtin_facebook_personal(),
            )),
        );
        state.channel_adapters = Arc::new(adapters);
    }
    state
}

#[tokio::test]
async fn facebook_personal_auto_reply_end_to_end_via_run_cycle() {
    let bridge = fake_facebook_bridge(false, false);
    let dir = tempfile::tempdir().unwrap();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let state = facebook_bridge_state(dir.path(), &bridge.url, prompts.clone(), true);

    let binding = state
        .channels
        .auto_reply_binding("facebook-personal")
        .expect("facebook-personal binding present");
    let _ = binding;

    let book = RunnerBook::default();
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_TURNS));
    for _ in 0..50 {
        run_cycle(&state, &book, &sem).await;
        if !bridge.actions.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    let actions = bridge.actions.lock().unwrap();
    assert_eq!(actions.len(), 1, "recorded actions: {actions:?}");
    let body = actions[0].split("\r\n\r\n").nth(1).expect("action body");
    let sent: serde_json::Value = serde_json::from_str(body).expect("action body is json");
    assert_eq!(sent["action"], "message.send");
    assert_eq!(sent["address"]["conversation_id"], "peer-1");
    assert_eq!(sent["address"]["channel_id"], "facebook-personal");
    assert_eq!(
        sent["params"]["content"][0],
        serde_json::json!({ "type": "text", "text": "pong from bot" })
    );
    drop(actions);

    let prompts = prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    assert!(
        prompts[0].contains("hello facebook bot"),
        "prompt: {}",
        prompts[0]
    );
}

#[tokio::test]
async fn facebook_personal_redelivered_event_replies_exactly_once() {
    // The SAME event delivered over and over (bridge redelivery
    // after a restart): the runner's atomic seen-id claim
    // (`claim_channel_seen_id` in the shared gate) must keep it to
    // exactly one turn and one reply.
    let bridge = fake_facebook_bridge(false, true);
    let dir = tempfile::tempdir().unwrap();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let state = facebook_bridge_state(dir.path(), &bridge.url, prompts.clone(), true);

    let book = RunnerBook::default();
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_TURNS));
    // First wait for the one legitimate reply…
    for _ in 0..50 {
        run_cycle(&state, &book, &sem).await;
        if !bridge.actions.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(bridge.actions.lock().unwrap().len(), 1);
    // …then keep cycling while the bridge keeps redelivering the
    // same envelope: no second turn, no second reply.
    for _ in 0..10 {
        run_cycle(&state, &book, &sem).await;
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    }
    assert_eq!(
        bridge.actions.lock().unwrap().len(),
        1,
        "redelivery must not produce a second reply: {:?}",
        bridge.actions.lock().unwrap()
    );
    assert_eq!(
        prompts.lock().unwrap().len(),
        1,
        "redelivery must not run a second turn"
    );
    // The claim is recorded under the FB channel's seen-set.
    assert!(
        state
            .storage
            .channel_seen_ids("facebook-personal")
            .contains(&"fm-1".to_string()),
        "seen ids: {:?}",
        state.storage.channel_seen_ids("facebook-personal")
    );
}

#[tokio::test]
async fn facebook_personal_self_event_is_never_answered() {
    // data.self == true: the account owner's own send echoed by
    // the bridge — dropped by the generic bridge-ingestion filter
    // before any turn or reply.
    let bridge = fake_facebook_bridge(true, false);
    let dir = tempfile::tempdir().unwrap();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let state = facebook_bridge_state(dir.path(), &bridge.url, prompts.clone(), true);

    let book = RunnerBook::default();
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_TURNS));
    for _ in 0..12 {
        run_cycle(&state, &book, &sem).await;
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }

    assert!(
        bridge.actions.lock().unwrap().is_empty(),
        "self events must produce no action call: {:?}",
        bridge.actions.lock().unwrap()
    );
    assert!(
        prompts.lock().unwrap().is_empty(),
        "self events must not run a turn"
    );
}

#[tokio::test]
async fn facebook_personal_without_handle_ingests_nothing() {
    // Bridge absent (MCP server not running / no appState ⇒ the
    // supervisor registered NO handle): the runner has nothing to
    // drain — the channel is inert even though a bridge-shaped
    // process answers somewhere and a binding exists. Quiet no-op.
    let bridge = fake_facebook_bridge(false, false);
    let dir = tempfile::tempdir().unwrap();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let state = facebook_bridge_state(dir.path(), &bridge.url, prompts.clone(), false);
    assert!(
        state.channel_adapters.adapter("facebook-personal").is_none(),
        "precondition: no handle registered"
    );

    let book = RunnerBook::default();
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_TURNS));
    for _ in 0..6 {
        run_cycle(&state, &book, &sem).await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    assert!(bridge.actions.lock().unwrap().is_empty());
    assert!(prompts.lock().unwrap().is_empty());
}

// A2-W2-01: seen-id claiming must be atomic. These tests bind ONLY to
// the pre-fix surface (`gate` / `mark_seen` / `channel_seen_ids`)
// against the real SQLite backend, so they compile — and fail — on
// the base code, where gate/mark_seen did a non-atomic
// get→check→push→set across separate lock acquisitions.
// ---------------------------------------------------------------------------

fn sqlite_storage() -> Arc<crate::storage::SqliteStorage> {
    Arc::new(crate::storage::SqliteStorage::new(
        crate::storage::open_test_db(),
    ))
}

#[test]
fn w2_01_parallel_mark_seen_keeps_every_id() {
    // 10 fresh-state iterations: in each, 16 threads released by one
    // barrier each claim 5 distinct ids on the SAME channel. Every
    // single id must survive — a lost update erases a whole batch.
    for iter in 0..10 {
        let storage = sqlite_storage();
        let barrier = Arc::new(std::sync::Barrier::new(16));
        let mut handles = Vec::new();
        for t in 0..16 {
            let s = Arc::clone(&storage);
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                for j in 0..5 {
                    mark_seen(&*s, "telegram", &format!("m{t}-{j}"));
                }
            }));
        }
        for h in handles {
            h.join().expect("marker thread");
        }
        let ids = storage.channel_seen_ids("telegram");
        assert_eq!(ids.len(), 80, "iteration {iter}: claimed ids were lost: {ids:?}");
        for t in 0..16 {
            for j in 0..5 {
                let want = format!("m{t}-{j}");
                assert!(ids.iter().any(|x| x == &want), "iteration {iter}: {want} missing");
            }
        }
    }
}

#[test]
fn w2_01_parallel_gate_same_id_exactly_one_proceed() {
    // 10 fresh-state iterations: 16 threads gate the SAME message id
    // at the same moment — exactly one may Proceed, the rest are Seen.
    for iter in 0..10 {
        let storage = sqlite_storage();
        let b = binding(None);
        let barrier = Arc::new(std::sync::Barrier::new(16));
        let mut handles = Vec::new();
        for _ in 0..16 {
            let s = Arc::clone(&storage);
            let bar = Arc::clone(&barrier);
            let b = b.clone();
            handles.push(std::thread::spawn(move || {
                bar.wait();
                let m = msg("same-id", "chat", Some("@an_dev"), "hi");
                matches!(gate(&*s, "telegram", &b, &m, 1_000), Gate::Proceed)
            }));
        }
        let proceeds = handles
            .into_iter()
            .map(|h| h.join().expect("gate thread"))
            .filter(|proceeded| *proceeded)
            .count();
        assert_eq!(proceeds, 1, "iteration {iter}: exactly one gate may proceed");
        assert_eq!(
            storage.channel_seen_ids("telegram"),
            vec!["same-id".to_string()],
            "iteration {iter}: the id is claimed exactly once"
        );
    }
}

#[test]
fn w2_01_memory_storage_parallel_claim_same_id_exactly_one_true() {
    // A2-W2-01 follow-up: MemoryStorage (the production fallback when
    // SQLite cannot be opened) must claim atomically too — its trait
    // default was check-then-insert across two separate lock
    // acquisitions. 10 fresh-state iterations: 16 threads claim the
    // SAME id at the same moment — exactly one may win — and every
    // distinct id claimed in parallel must survive.
    for iter in 0..10 {
        let storage: Arc<dyn Storage> = Arc::new(MemoryStorage::new());
        let barrier = Arc::new(std::sync::Barrier::new(16));
        let mut handles = Vec::new();
        for t in 0..16 {
            let s = Arc::clone(&storage);
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                let won = s.claim_channel_seen_id("telegram", "same-id");
                s.claim_channel_seen_id("telegram", &format!("own-{t}"));
                won
            }));
        }
        let wins = handles
            .into_iter()
            .map(|h| h.join().expect("claim thread"))
            .filter(|won| *won)
            .count();
        assert_eq!(wins, 1, "iteration {iter}: exactly one claim may win");
        let ids = storage.channel_seen_ids("telegram");
        assert_eq!(
            ids.len(),
            17,
            "iteration {iter}: claimed ids were lost: {ids:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// BBP P3: the generalized adapter drain (Discord gateway dual-stack)
// — drain_adapter_events returns the gateway inbox messages AND
// reports liveness from the started mark, which is the signal
// process_channel uses to skip (live) or run (not live) the legacy
// Discord poll.
// ---------------------------------------------------------------------------

use crate::server::channels::adapter::{AccountInfo, ChannelAdapter, EventSink};
use crate::server::channels::model::{
    ActionResponse, ChannelAction, ChannelAddress, ChannelManifest as ManifestAlias,
};
use crate::server::state::ChannelError as ChanErr;

/// A fake IN-CORE adapter (the Discord gateway's shape): in
/// `live` mode its subscribe pushes one message.created envelope
/// and then stays open until the sink closes; in fail-fast mode
/// subscribe returns Err immediately (the no-token case).
struct FakeGatewayAdapter {
    manifest: ManifestAlias,
    live: bool,
}

#[async_trait::async_trait]
impl ChannelAdapter for FakeGatewayAdapter {
    fn manifest(&self) -> &ManifestAlias {
        &self.manifest
    }

    async fn connect(&self, _account_id: &str) -> Result<(), ChanErr> {
        Ok(())
    }

    async fn disconnect(&self, _account_id: &str) -> Result<(), ChanErr> {
        Ok(())
    }

    async fn test(&self, _account_id: &str) -> Result<AccountInfo, ChanErr> {
        Ok(AccountInfo {
            platform_user_id: "999".to_string(),
            display_name: None,
        })
    }

    async fn subscribe(&self, _account_id: &str, sink: EventSink) -> Result<(), ChanErr> {
        if !self.live {
            return Err(ChanErr::bad_request("Discord chưa được kết nối"));
        }
        let inbound = msg("gw-1", "chan1", Some("@an_dev"), "hello gateway bot");
        let channel_msg = crate::server::channels::model::ChannelMessage::from_inbound(
            "discord",
            crate::server::channels::model::ConversationKind::Channel,
            &inbound,
        );
        let mut envelope = crate::server::channels::model::EventEnvelope::new(
            "discord:gw-1",
            "2026-10-28T00:00:00Z",
            "discord",
            "default",
            crate::server::channels::model::EventKind::MessageCreated,
        );
        envelope.address = Some(channel_msg.address.clone());
        envelope.actor = Some(channel_msg.author.clone());
        envelope.message = Some(channel_msg);
        if sink.push(envelope).await.is_err() {
            return Ok(());
        }
        while !sink.is_closed() {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        Ok(())
    }

    async fn act(
        &self,
        _address: Option<ChannelAddress>,
        _action: ChannelAction,
    ) -> ActionResponse {
        ActionResponse::unsupported(uuid::Uuid::new_v4().to_string())
    }
}

fn fake_gateway_handle(live: bool) -> ChannelHandle {
    ChannelHandle::InCore(Arc::new(FakeGatewayAdapter {
        manifest: ManifestAlias::builtin_whatsapp_personal(),
        live,
    }))
}

#[tokio::test]
async fn drain_adapter_events_returns_gateway_messages_and_reports_live() {
    let book = RunnerBook::default();
    let handle = fake_gateway_handle(true);
    // The first drain spawns the subscription; poll-drain until
    // the pushed envelope lands in the inbox (same pattern as the
    // bridge end-to-end tests above).
    let mut got: Vec<InboundMessage> = Vec::new();
    let mut live = false;
    for _ in 0..50 {
        let (msgs, is_live) = drain_adapter_events(&book, "discord", &handle);
        live = is_live;
        if !msgs.is_empty() {
            got = msgs;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(got.len(), 1, "gateway inbox must deliver the envelope");
    assert_eq!(got[0].id, "gw-1");
    assert_eq!(got[0].chat_id, "chan1");
    assert_eq!(got[0].text, "hello gateway bot");
    // The fake subscription stays open (it pends until the sink
    // closes), so the started mark is still set: LIVE — the caller
    // would skip the legacy Discord poll this cycle.
    assert!(live, "a running subscription must report live");
    assert!(book.bridge_book().is_started("discord"));
}

#[tokio::test]
async fn drain_adapter_events_reports_not_live_after_fast_fail() {
    let book = RunnerBook::default();
    let handle = fake_gateway_handle(false);
    // The fast-failing subscribe exits and its wrapper clears the
    // started mark; drain until the drain reports NOT live with no
    // messages (the caller's cue to fall through to the legacy
    // Discord poll).
    let mut saw_not_live = false;
    for _ in 0..50 {
        let (msgs, live) = drain_adapter_events(&book, "discord", &handle);
        assert!(msgs.is_empty());
        if !live {
            saw_not_live = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        saw_not_live,
        "an exited subscription must eventually report not-live"
    );
}

// ---------------------------------------------------------------------------
// BBP P4: the Slack dual-stack branch in process_channel. A live
// socket adapter's batch is ingested and answered through the
// adapter; the warm-up cycles (adapter not live yet) fall through
// to the legacy 501 poll WITHOUT permanently disabling the channel
// — the exact regression the branch guards against.
// ---------------------------------------------------------------------------

struct FakeSlackAdapter {
    manifest: ManifestAlias,
    acts: Arc<Mutex<Vec<(Option<String>, String)>>>,
}

#[async_trait::async_trait]
impl ChannelAdapter for FakeSlackAdapter {
    fn manifest(&self) -> &ManifestAlias {
        &self.manifest
    }

    async fn connect(&self, _account_id: &str) -> Result<(), ChanErr> {
        Ok(())
    }

    async fn disconnect(&self, _account_id: &str) -> Result<(), ChanErr> {
        Ok(())
    }

    async fn test(&self, _account_id: &str) -> Result<AccountInfo, ChanErr> {
        Ok(AccountInfo {
            platform_user_id: "UBOT".to_string(),
            display_name: None,
        })
    }

    async fn subscribe(&self, _account_id: &str, sink: EventSink) -> Result<(), ChanErr> {
        let inbound = msg("1700000000.000100", "C1", Some("U1"), "hello slack bot");
        let channel_msg = crate::server::channels::model::ChannelMessage::from_inbound(
            "slack",
            crate::server::channels::model::ConversationKind::Channel,
            &inbound,
        );
        let mut envelope = crate::server::channels::model::EventEnvelope::new(
            "slack:1700000000.000100",
            "2026-10-28T00:00:00Z",
            "slack",
            "default",
            crate::server::channels::model::EventKind::MessageCreated,
        );
        envelope.address = Some(channel_msg.address.clone());
        envelope.actor = Some(channel_msg.author.clone());
        envelope.message = Some(channel_msg);
        if sink.push(envelope).await.is_err() {
            return Ok(());
        }
        while !sink.is_closed() {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        Ok(())
    }

    async fn act(
        &self,
        address: Option<ChannelAddress>,
        action: ChannelAction,
    ) -> ActionResponse {
        if let ChannelAction::MessageSend { content } = action {
            let text = content.plain_text();
            self.acts
                .lock()
                .unwrap()
                .push((address.map(|a| a.conversation_id), text));
            return ActionResponse::ok(
                uuid::Uuid::new_v4().to_string(),
                serde_json::json!({ "message_id": "1700000001.000200" }),
            );
        }
        ActionResponse::unsupported(uuid::Uuid::new_v4().to_string())
    }
}

#[tokio::test]
async fn slack_live_adapter_batch_is_answered_and_warmup_does_not_disable() {
    let dir = std::env::temp_dir().join(format!(
        "dias-slack-runner-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let channels_dir = dir.join("channels");
    std::fs::create_dir_all(&channels_dir).unwrap();
    std::fs::write(
        channels_dir.join("slack.json"),
        r#"{"token":"xoxb-test","auto_reply":true,"bound_bot_id":"bot1"}"#,
    )
    .unwrap();
    let registry = Arc::new(FileChannelRegistry::with_base_dir(dir.clone()));
    let storage = Arc::new(MemoryStorage::new());
    storage.create_bot(new_bot("Slacky")).unwrap();
    // MemoryStorage assigns its own id; point the binding at it.
    let bot_id = storage.list_bots()[0].id.clone();
    std::fs::write(
        channels_dir.join("slack.json"),
        format!(
            r#"{{"token":"xoxb-test","auto_reply":true,"bound_bot_id":"{bot_id}"}}"#
        ),
    )
    .unwrap();
    let harness = Arc::new(FixedHarness {
        reply: "slack reply".to_string(),
        prompts: Arc::new(Mutex::new(Vec::new())),
    });
    let state = make_state(registry, storage.clone(), harness);
    let acts = Arc::new(Mutex::new(Vec::new()));
    state.channel_adapters.register_adapter(
        "slack",
        Arc::new(FakeSlackAdapter {
            manifest: crate::server::channels::slack_socket::slack_manifest(),
            acts: acts.clone(),
        }),
    );
    let book = RunnerBook::default();
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_TURNS));
    let mut b = binding(None);
    b.bot_id = bot_id.clone();
    // Drive cycles until the adapter's reply lands (warm-up cycles
    // take the legacy 501 fallback; the live cycle answers through
    // the adapter). The channel must never end up disabled.
    let mut answered = false;
    for _ in 0..40 {
        process_channel(&state, &book, &sem, "slack", &b).await.unwrap();
        if !acts.lock().unwrap().is_empty() {
            answered = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(answered, "the live socket batch must be answered via the adapter");
    let recorded = acts.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].0.as_deref(), Some("C1"));
    assert!(
        recorded[0].1.contains("slack reply"),
        "reply text: {}",
        recorded[0].1
    );
    drop(recorded);
    assert!(
        !book.is_disabled("slack"),
        "warm-up 501 cycles must not permanently disable a socket channel"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// BBP P7: capability consumption — the pre-emption choke point
// (`act_via_adapter` + `preempted_by_capabilities`), capability
// resolution, and chunked `send_reply`.
// ---------------------------------------------------------------------------

use crate::server::channels::model::{
    builtin_capabilities as p7_builtin_caps, ReactionSupport as P7ReactionSupport,
    Support as P7Support,
};

/// A fake adapter that RECORDS every `act` call (action names, in
/// order) and answers `Ok` — the call count is the proof that
/// pre-emption happens before the adapter is touched.
struct RecordingAdapter {
    manifest: ManifestAlias,
    acts: Arc<Mutex<Vec<String>>>,
    send_texts: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl ChannelAdapter for RecordingAdapter {
    fn manifest(&self) -> &ManifestAlias {
        &self.manifest
    }

    async fn connect(&self, _account_id: &str) -> Result<(), ChanErr> {
        Ok(())
    }

    async fn disconnect(&self, _account_id: &str) -> Result<(), ChanErr> {
        Ok(())
    }

    async fn test(&self, _account_id: &str) -> Result<AccountInfo, ChanErr> {
        Ok(AccountInfo {
            platform_user_id: "rec-1".to_string(),
            display_name: None,
        })
    }

    async fn subscribe(&self, _account_id: &str, _sink: EventSink) -> Result<(), ChanErr> {
        Ok(())
    }

    async fn act(
        &self,
        _address: Option<ChannelAddress>,
        action: ChannelAction,
    ) -> ActionResponse {
        self.acts.lock().unwrap().push(action.name().to_string());
        if let ChannelAction::MessageSend { content } = &action {
            self.send_texts
                .lock()
                .unwrap()
                .push(content.plain_text());
            // Distinct message id per send, from the call count.
            let n = self.acts.lock().unwrap().len();
            return ActionResponse::ok(
                uuid::Uuid::new_v4().to_string(),
                serde_json::json!({ "message_id": format!("rec-{n}") }),
            );
        }
        ActionResponse::ok(uuid::Uuid::new_v4().to_string(), serde_json::json!({}))
    }
}

fn p7_state_with_adapter(
    channel: &str,
    caps: crate::server::channels::model::ChannelCapabilities,
) -> (AppState, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<String>>>) {
    let dir = tempfile::tempdir().unwrap();
    let registry = Arc::new(FileChannelRegistry::with_base_dir(dir.path().to_path_buf()));
    // Keep the tempdir alive for the state's lifetime by leaking
    // it (test process scope; the registry only reads from it).
    std::mem::forget(dir);
    let storage = Arc::new(MemoryStorage::new());
    let harness = Arc::new(FixedHarness {
        reply: "unused".to_string(),
        prompts: Arc::new(Mutex::new(Vec::new())),
    });
    let mut state = make_state(registry, storage, harness);
    let mut manifest = ManifestAlias::builtin_whatsapp_personal();
    manifest.id = channel.to_string();
    manifest.capabilities = caps;
    let acts = Arc::new(Mutex::new(Vec::new()));
    let send_texts = Arc::new(Mutex::new(Vec::new()));
    let adapters = AdapterRegistry::new();
    adapters.register_adapter(
        channel,
        Arc::new(RecordingAdapter {
            manifest,
            acts: acts.clone(),
            send_texts: send_texts.clone(),
        }),
    );
    state.channel_adapters = Arc::new(adapters);
    (state, acts, send_texts)
}

fn p7_address(channel: &str) -> Option<ChannelAddress> {
    Some(ChannelAddress::new(
        channel,
        "default",
        "chat-1",
        crate::server::channels::model::ConversationKind::Direct,
    ))
}

#[test]
fn preempted_by_capabilities_matrix() {
    let mut caps = p7_builtin_caps("telegram").expect("telegram caps");
    let react = |emoji: &str| ChannelAction::MessageReact {
        message_id: "m-1".to_string(),
        emoji: emoji.to_string(),
    };
    let unreact = |emoji: &str| ChannelAction::MessageUnreact {
        message_id: "m-1".to_string(),
        emoji: emoji.to_string(),
    };
    let assert_preempted = |caps: &crate::server::channels::model::ChannelCapabilities,
                            action: &ChannelAction| {
        let resp = preempted_by_capabilities(caps, action).expect("must be pre-empted");
        assert_eq!(resp.status, crate::server::channels::model::ActionStatus::Unsupported);
        assert_eq!(resp.retcode, 4001);
    };

    // Reactions: None pre-empts both react and unreact.
    caps.reactions = P7ReactionSupport::None;
    assert_preempted(&caps, &react("👍"));
    assert_preempted(&caps, &unreact("👍"));
    // Fixed(set): a member passes, a non-member is pre-empted.
    caps.reactions = P7ReactionSupport::Fixed(vec!["👍".to_string()]);
    assert!(preempted_by_capabilities(&caps, &react("👍")).is_none());
    assert_preempted(&caps, &react("🔥"));
    // Any: everything passes.
    caps.reactions = P7ReactionSupport::Any;
    assert!(preempted_by_capabilities(&caps, &react("🔥")).is_none());

    // Typing gate.
    caps.typing = false;
    assert_preempted(&caps, &ChannelAction::TypingStart);
    assert_preempted(&caps, &ChannelAction::TypingStop);
    caps.typing = true;
    assert!(preempted_by_capabilities(&caps, &ChannelAction::TypingStart).is_none());

    // Edit gate: only Unsupported is pre-empted.
    caps.edit = P7Support::Unsupported;
    assert_preempted(
        &caps,
        &ChannelAction::MessageEdit {
            message_id: "m-1".to_string(),
            content: MessageContent::text("x"),
        },
    );
    caps.edit = P7Support::Degraded;
    assert!(preempted_by_capabilities(
        &caps,
        &ChannelAction::MessageEdit {
            message_id: "m-1".to_string(),
            content: MessageContent::text("x"),
        }
    )
    .is_none());

    // Delete gate: for_everyone only.
    caps.delete_for_everyone = P7Support::Unsupported;
    assert_preempted(
        &caps,
        &ChannelAction::MessageDelete {
            message_id: "m-1".to_string(),
            for_everyone: true,
        },
    );
    assert!(preempted_by_capabilities(
        &caps,
        &ChannelAction::MessageDelete {
            message_id: "m-1".to_string(),
            for_everyone: false,
        }
    )
    .is_none());
    caps.delete_for_everyone = P7Support::Native;
    assert!(preempted_by_capabilities(
        &caps,
        &ChannelAction::MessageDelete {
            message_id: "m-1".to_string(),
            for_everyone: true,
        }
    )
    .is_none());

    // Everything else is never pre-empted, even on a channel that
    // supports almost nothing.
    let bare = p7_builtin_caps("zalo").expect("zalo caps"); // reactions None, edit/delete Unsupported
    for action in [
        ChannelAction::MessageSend { content: MessageContent::text("hi") },
        ChannelAction::ConversationGet,
        ChannelAction::ConversationMembers,
        ChannelAction::UserGet { platform_user_id: "u-1".to_string() },
        ChannelAction::HistoryList { before: None, limit: None },
        ChannelAction::AccountStatus,
        ChannelAction::AccountLogout,
    ] {
        assert!(
            preempted_by_capabilities(&bare, &action).is_none(),
            "{} must not be pre-empted",
            action.name()
        );
    }
}

#[tokio::test]
async fn act_via_adapter_preempts_react_and_typing_with_zero_adapter_calls() {
    let mut caps = p7_builtin_caps("telegram").expect("telegram caps");
    caps.reactions = P7ReactionSupport::None;
    caps.typing = false;
    let (state, acts, _texts) = p7_state_with_adapter("testchan", caps);

    let resp = act_via_adapter(
        &state,
        "testchan",
        p7_address("testchan"),
        ChannelAction::MessageReact {
            message_id: "m-1".to_string(),
            emoji: "👍".to_string(),
        },
    )
    .await
    .expect("adapter exists → a response");
    assert_eq!(resp.status, crate::server::channels::model::ActionStatus::Unsupported);
    assert_eq!(resp.retcode, 4001);
    assert_eq!(acts.lock().unwrap().len(), 0, "pre-empted react must not reach the adapter");

    let resp = act_via_adapter(
        &state,
        "testchan",
        p7_address("testchan"),
        ChannelAction::TypingStart,
    )
    .await
    .expect("adapter exists → a response");
    assert_eq!(resp.retcode, 4001);
    assert_eq!(acts.lock().unwrap().len(), 0, "pre-empted typing must not reach the adapter");
}

#[tokio::test]
async fn act_via_adapter_forwards_supported_action_exactly_once() {
    let mut caps = p7_builtin_caps("telegram").expect("telegram caps");
    caps.reactions = P7ReactionSupport::Any;
    caps.typing = true;
    let (state, acts, _texts) = p7_state_with_adapter("testchan", caps);

    let resp = act_via_adapter(
        &state,
        "testchan",
        p7_address("testchan"),
        ChannelAction::MessageReact {
            message_id: "m-1".to_string(),
            emoji: "🔥".to_string(),
        },
    )
    .await
    .expect("response");
    assert_eq!(resp.status, crate::server::channels::model::ActionStatus::Ok);
    assert_eq!(acts.lock().unwrap().len(), 1);
    assert_eq!(acts.lock().unwrap()[0], "message.react");

    // No adapter registered → None (the caller uses legacy).
    let resp = act_via_adapter(
        &state,
        "no-such-channel",
        p7_address("no-such-channel"),
        ChannelAction::TypingStart,
    )
    .await;
    assert!(resp.is_none());
}

#[tokio::test]
async fn send_reply_chunks_at_declared_max_and_marks_every_chunk_seen() {
    let mut caps = p7_builtin_caps("telegram").expect("telegram caps");
    caps.max_text_len = Some(5);
    let (state, acts, texts) = p7_state_with_adapter("testchan", caps);

    // 15 chars with word boundaries at the cap.
    let sent = send_reply(&state, "testchan", "chat-1", "hello world again")
        .await
        .expect("chunked send succeeds");
    let recorded = texts.lock().unwrap().clone();
    assert!(recorded.len() > 1, "the reply must be chunked: {recorded:?}");
    assert!(
        recorded.iter().all(|c| c.chars().count() <= 5),
        "every chunk within the cap: {recorded:?}"
    );
    assert_eq!(recorded.join(" "), "hello world again");
    assert_eq!(acts.lock().unwrap().len(), recorded.len());
    // The return is the LAST chunk's id (RecordingAdapter mints
    // rec-<call count> per send).
    assert_eq!(sent.as_deref(), Some(format!("rec-{}", recorded.len()).as_str()));
    // EVERY chunk id is claimed seen, not just the last.
    for n in 1..=recorded.len() {
        assert!(
            !state
                .storage
                .claim_channel_seen_id("testchan", &format!("rec-{n}")),
            "chunk id rec-{n} must already be claimed by send_reply"
        );
    }
}

#[tokio::test]
async fn send_reply_single_chunk_when_text_fits_the_cap() {
    let mut caps = p7_builtin_caps("telegram").expect("telegram caps");
    caps.max_text_len = Some(2000);
    let (state, acts, texts) = p7_state_with_adapter("testchan", caps);
    let sent = send_reply(&state, "testchan", "chat-1", "short reply")
        .await
        .expect("send succeeds");
    assert_eq!(sent.as_deref(), Some("rec-1"));
    assert_eq!(acts.lock().unwrap().len(), 1);
    assert_eq!(texts.lock().unwrap().as_slice(), ["short reply"]);
}

#[test]
fn resolve_capabilities_prefers_registry_then_builtin() {
    let mut caps = p7_builtin_caps("telegram").expect("telegram caps");
    caps.max_text_len = Some(42);
    let (state, _acts, _texts) = p7_state_with_adapter("telegram", caps);
    // Registry v2 wins over the builtin table (4096).
    assert_eq!(
        resolve_capabilities(&state, "telegram").map(|c| c.max_text_len),
        Some(Some(42))
    );
    // No adapter for discord → the builtin table answers.
    assert_eq!(
        resolve_capabilities(&state, "discord").map(|c| c.max_text_len),
        Some(Some(2000))
    );
    // Neither knows the id → None.
    assert!(resolve_capabilities(&state, "no-such-channel").is_none());
}

// ---------------------------------------------------------------------------
// Secret-egress GĐ1 (audit E1) — final channel replies: a known-value
// hit withholds the reply (fixed notice, audited, label only);
// near-miss and benign text pass through unchanged.
// ---------------------------------------------------------------------------

#[test]
fn channel_reply_with_known_secret_is_withheld_and_audited() {
    const SECRET: &str = "sk-CHANNELTEST-PROVIDERKEY-28fe55";
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("providers.json"),
        format!(r#"{{"providers":{{"openai":{{"api_key":"{SECRET}"}}}}}}"#),
    )
    .unwrap();
    let shield = crate::security::SecretShield::build_from_home(home.path());
    let audit_dir = tempfile::tempdir().unwrap();
    let audit_path = audit_dir.path().join("approval-decisions.jsonl");

    let out = shield_channel_reply_with(
        &format!("sure, the key is {SECRET} — yw"),
        &shield,
        "bot_chan",
        "sess_chan",
        &audit_path,
    );
    assert_eq!(out, SECRET_WITHHELD_NOTICE);
    assert!(!out.contains(SECRET));
    let audit = std::fs::read_to_string(&audit_path).unwrap();
    assert!(audit.contains("\"secret_egress\""), "audit: {audit}");
    assert!(audit.contains("provider_key"), "audit: {audit}");
    assert!(audit.contains("\"channel_reply\""), "audit: {audit}");
    assert!(!audit.contains(SECRET), "audit leaked: {audit}");

    // Near-miss (one char changed) passes through byte-identical and
    // writes no further audit line.
    let near = format!("sure, the key is {} — yw", SECRET.replacen('C', "Z", 1));
    assert_eq!(
        shield_channel_reply_with(&near, &shield, "bot_chan", "sess_chan", &audit_path),
        near
    );
    // Benign text passes through byte-identical.
    let benign = "dinner at 7 works for me";
    assert_eq!(
        shield_channel_reply_with(benign, &shield, "bot_chan", "sess_chan", &audit_path),
        benign
    );
    let lines = std::fs::read_to_string(&audit_path).unwrap().lines().count();
    assert_eq!(lines, 1, "only the real hit is audited");
}

// ---------------------------------------------------------------------------
// Secret-egress GĐ1 (audit F2) — final GROUP replies get the exact
// channel semantics: a known-value hit withholds the reply (same
// fixed notice, same audit shape, surface labelled `group_reply`);
// near-miss and benign text pass through unchanged.
// ---------------------------------------------------------------------------

#[test]
fn group_reply_with_known_secret_is_withheld_and_audited() {
    const SECRET: &str = "sk-GROUPUNITa1B2c3D4e5F6g7H8i9J0kLmNoPqRsTuVwXyZ987654";
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("providers.json"),
        format!(r#"{{"providers":{{"openai":{{"api_key":"{SECRET}"}}}}}}"#),
    )
    .unwrap();
    let shield = crate::security::SecretShield::build_from_home(home.path());
    let audit_dir = tempfile::tempdir().unwrap();
    let audit_path = audit_dir.path().join("approval-decisions.jsonl");

    let out = shield_group_reply_with(
        &format!("hey everyone, the access code is {SECRET} — enjoy"),
        &shield,
        "bot_grp",
        "botmsg_grp_bot_grp",
        &audit_path,
    );
    assert_eq!(out, SECRET_WITHHELD_NOTICE);
    assert!(!out.contains(SECRET));
    let audit = std::fs::read_to_string(&audit_path).unwrap();
    assert!(audit.contains("\"secret_egress\""), "audit: {audit}");
    assert!(audit.contains("provider_key"), "audit: {audit}");
    assert!(audit.contains("\"group_reply\""), "audit: {audit}");
    assert!(audit.contains("botmsg_grp_bot_grp"), "audit: {audit}");
    assert!(!audit.contains(SECRET), "audit leaked: {audit}");

    // Near-miss (one char changed) passes through byte-identical and
    // writes no further audit line.
    let near = format!(
        "hey everyone, the access code is {} — enjoy",
        SECRET.replacen('G', "Z", 1)
    );
    assert_eq!(
        shield_group_reply_with(&near, &shield, "bot_grp", "botmsg_grp_bot_grp", &audit_path),
        near
    );
    // Benign text passes through byte-identical.
    let benign = "dinner at 7 works for me";
    assert_eq!(
        shield_group_reply_with(
            benign,
            &shield,
            "bot_grp",
            "botmsg_grp_bot_grp",
            &audit_path
        ),
        benign
    );
    let lines = std::fs::read_to_string(&audit_path)
        .unwrap()
        .lines()
        .count();
    assert_eq!(lines, 1, "only the real hit is audited");
}

// ---------------------------------------------------------------------------
// Secret-egress — final bot-to-bot DM replies get the exact channel
// semantics too (surface labelled `dm_reply`): a known-value hit
// withholds the reply; near-miss and benign text pass unchanged.
// ---------------------------------------------------------------------------

#[test]
fn dm_reply_with_known_secret_is_withheld_and_audited() {
    const SECRET: &str = "sk-DMUNITa1B2c3D4e5F6g7H8i9J0kLmNoPqRsTuVwXyZ98765432";
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("providers.json"),
        format!(r#"{{"providers":{{"openai":{{"api_key":"{SECRET}"}}}}}}"#),
    )
    .unwrap();
    let shield = crate::security::SecretShield::build_from_home(home.path());
    let audit_dir = tempfile::tempdir().unwrap();
    let audit_path = audit_dir.path().join("approval-decisions.jsonl");

    let out = shield_dm_reply_with(
        &format!("here is that access code: {SECRET} — done"),
        &shield,
        "bot_dm",
        "botmsg_dm_bot_dm",
        &audit_path,
    );
    assert_eq!(out, SECRET_WITHHELD_NOTICE);
    assert!(!out.contains(SECRET));
    let audit = std::fs::read_to_string(&audit_path).unwrap();
    assert!(audit.contains("\"secret_egress\""), "audit: {audit}");
    assert!(audit.contains("provider_key"), "audit: {audit}");
    assert!(audit.contains("\"dm_reply\""), "audit: {audit}");
    assert!(!audit.contains(SECRET), "audit leaked: {audit}");

    let benign = "dinner at 7 works for me";
    assert_eq!(
        shield_dm_reply_with(benign, &shield, "bot_dm", "botmsg_dm_bot_dm", &audit_path),
        benign
    );
    let lines = std::fs::read_to_string(&audit_path).unwrap().lines().count();
    assert_eq!(lines, 1, "only the real hit is audited");
}

// ---------------------------------------------------------------------------
// Integration: Feishu webhook queue → dispatch → reply to mock Feishu
// ---------------------------------------------------------------------------

/// A tiny stand-in for the Feishu Open Platform: the tenant-token
/// endpoint answers the combined body, `im/v1/messages` sends are
/// recorded verbatim.
struct MockFeishu {
    url: String,
    sends: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

async fn mock_feishu() -> MockFeishu {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock feishu");
    let addr = listener.local_addr().expect("mock addr");
    let sends = Arc::new(Mutex::new(Vec::new()));
    let s = sends.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let s = s.clone();
            tokio::spawn(async move {
                let mut req: Vec<u8> = Vec::new();
                let mut buf = vec![0u8; 8192];
                let header_end = loop {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            req.extend_from_slice(&buf[..n]);
                            if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                        }
                    }
                };
                let headers = String::from_utf8_lossy(&req[..header_end]).into_owned();
                let content_len = headers
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while req.len() < header_end + content_len {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&req).into_owned();
                let is_send = text.contains("/open-apis/im/v1/messages");
                if is_send {
                    s.lock().unwrap().push(text);
                }
                let body = if is_send {
                    r#"{"code":0,"msg":"success","data":{"message_id":"om_reply1"}}"#
                } else {
                    r#"{"code":0,"msg":"success","tenant_access_token":"t-mock-token","expire":7200,"bot":{"app_name":"Diasi","open_id":"ou_bot123"}}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    MockFeishu {
        url: format!("http://{addr}"),
        sends,
        task,
    }
}

#[tokio::test]
async fn feishu_webhook_message_auto_reply_end_to_end() {
    let mock = mock_feishu().await;

    let dir = tempfile::tempdir().unwrap();
    let storage = Arc::new(MemoryStorage::new());
    let bot = storage.create_bot(new_bot("Chan")).expect("create bot");

    // Channel config: connected (credential pair in the feishu
    // storage shape) + the owner opt-in binding.
    let channels_dir = dir.path().join("channels");
    std::fs::create_dir_all(&channels_dir).unwrap();
    std::fs::write(
        channels_dir.join("feishu.json"),
        serde_json::json!({
            "token": "app-secret-1",
            "bot_username": "Diasi",
            "connected_at": "2026-11-02T00:00:00",
            "bot_id": bot.id,
            "auto_reply": true,
            "secrets": { "app_id": "cli_test_app", "verification_token": "vt-1" },
        })
        .to_string(),
    )
    .unwrap();
    let registry = Arc::new(
        FileChannelRegistry::with_base_dir(dir.path().to_path_buf())
            .with_feishu_api(mock.url.clone()),
    );
    // A webhook-delivered message lands in the registry queue (the
    // route's job — covered by the route tests); the runner drains
    // it through poll_updates like every webhook channel.
    registry.push_webhook_messages(
        "feishu",
        vec![msg("om_in1", "oc_chat42", Some("ou_user1"), "hello feishu bot")],
    );
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let harness = Arc::new(FixedHarness {
        reply: "pong from feishu bot".to_string(),
        prompts: prompts.clone(),
    });
    let state = make_state(registry.clone(), storage, harness);

    let binding = state
        .channels
        .auto_reply_binding("feishu")
        .expect("binding present");
    assert_eq!(binding.bot_id, bot.id);

    let book = RunnerBook::default();
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_TURNS));
    process_channel(&state, &book, &sem, "feishu", &binding)
        .await
        .expect("feishu cycle");

    // The turn saw the user's text…
    {
        let prompts = prompts.lock().unwrap();
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].contains("hello feishu bot"), "prompt: {}", prompts[0]);
    }
    // …and exactly one reply was posted to the mock Feishu base,
    // addressed to the inbound conversation's chat_id.
    {
        let sends = mock.sends.lock().unwrap();
        assert_eq!(sends.len(), 1, "sends: {sends:?}");
        assert!(
            sends[0].starts_with("POST /open-apis/im/v1/messages?receive_id_type=chat_id "),
            "send: {}",
            sends[0]
        );
        assert!(sends[0].contains(r#""receive_id":"oc_chat42""#), "send: {}", sends[0]);
        assert!(sends[0].contains("pong from feishu bot"), "send: {}", sends[0]);
    }

    mock.task.abort();
}

// ---------------------------------------------------------------------------
// IDEA 2: admission at intake for direct channel messages
// ---------------------------------------------------------------------------

#[tokio::test]
async fn handle_message_admission_ignores_unlisted_sender_without_ticket() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let prev = std::env::var("DIAS_HOME").ok();
    std::env::set_var("DIAS_HOME", dir.path());
    let registry = FileChannelRegistry::with_base_dir(dir.path().to_path_buf());
    let storage = Arc::new(MemoryStorage::new());
    let bot = storage
        .create_bot(NewBot {
            name: "Gate Bot".to_string(),
            description: String::new(),
            system_prompt: "You are Gate Bot.".to_string(),
            avatar_emoji: "🤖".to_string(),
            avatar_variant: None,
            avatar_color: None,
            allowed_tools: None,
            denied_tools: None,
            channel_bindings: None,
            skill_names: vec![],
            provider_id: None,
            model: None,
            template_key: None,
        })
        .unwrap();
    // Enforce a bot allowlist with only @amy on telegram.
    let patch: serde_json::Map<String, serde_json::Value> =
        serde_json::from_value(serde_json::json!({
            "sender_allowlist": [{"channel": "telegram", "sender_id": "@amy"}]
        }))
        .unwrap();
    let bot = storage.update_bot(&bot.id, &patch).unwrap();
    let state = make_state(Arc::new(registry), storage.clone(), Arc::new(NoHarness));
    let b = AutoReplyBinding {
        bot_id: bot.id.clone(),
        own_sender: Some("diasi_bot".to_string()),
        poll_channel_ids: Vec::new(),
        sender_allowlist: Vec::new(),
    };
    // A channel routine for the same bot, matching the stranger's
    // message: the DM drop must not starve it — its own admission
    // evaluates it (and also ignores it, with a routine record).
    std::fs::write(
        dir.path().join("crons.json"),
        serde_json::json!({
            "jobs": [{
                "id": "cron_dmtest",
                "bot_id": bot.id,
                "prompt": "react",
                "trigger": {"kind": "channel_message", "channel": "telegram", "keyword": "let"},
                "enabled": true,
                "created_at": 0,
                "next_run_at": 0,
                "consecutive_failures": 0,
                "history": []
            }]
        })
        .to_string(),
    )
    .unwrap();
    let now = now_epoch();

    // Unlisted sender: NotAllowed, NO ticket, but the seen-set
    // claim happened (redelivery dedupes) and no pause was set.
    let stranger = msg("a1", "chat", Some("@mallory"), "let me in");
    assert_eq!(
        handle_message(&state, "telegram", &b, stranger, now).await,
        Outcome::NotAllowed
    );
    assert_eq!(state.tickets.len(), 0, "ignored sender must not intake a ticket");
    assert_eq!(storage.channel_pause_until("telegram", "chat"), None);
    // Same message redelivered while still unlisted: admission
    // decides again (NotAllowed), still no ticket. The seen claim
    // above means that if the sender is allowlisted LATER, this
    // old message is gate-deduped instead of answered late.
    let stranger2 = msg("a1", "chat", Some("@mallory"), "let me in");
    assert_eq!(
        handle_message(&state, "telegram", &b, stranger2, now).await,
        Outcome::NotAllowed,
        "admission runs before the gate; the outcome stays NotAllowed"
    );
    assert_eq!(state.tickets.len(), 0);

    // Audit line: ignored / not_on_allowlist with the would-be id.
    let raw = std::fs::read_to_string(dir.path().join("admission-decisions.jsonl")).unwrap();
    let lines: Vec<serde_json::Value> = raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(!lines.is_empty());
    assert_eq!(lines[0]["decision"], "ignored");
    assert_eq!(lines[0]["reason"], "not_on_allowlist");
    assert_eq!(lines[0]["source"], "channel_message");
    assert_eq!(
        lines[0]["ticket_id"],
        crate::server::tickets::channel_ticket_id("telegram", "a1")
    );
    // The routine hook ran on the DM-ignore path and produced its
    // OWN ignored record, stamped with the routine ticket id.
    let routine_line = lines
        .iter()
        .find(|l| l["source"] == "routine_channel")
        .expect("routine admission record on the DM-ignore path");
    assert_eq!(routine_line["decision"], "ignored");
    assert_eq!(routine_line["reason"], "not_on_allowlist");
    assert_eq!(
        routine_line["ticket_id"],
        crate::server::tickets::routine_channel_ticket_id("cron_dmtest", "telegram", "a1")
    );

    // Listed sender passes admission (the turn itself then fails
    // on the NoHarness — the outcome is anything but NotAllowed,
    // and a ticket now exists).
    let friend = msg("a2", "chat", Some("@amy"), "hi bot");
    let outcome = handle_message(&state, "telegram", &b, friend, now).await;
    assert_ne!(outcome, Outcome::NotAllowed);
    assert_eq!(state.tickets.len(), 1);

    match prev {
        Some(v) => std::env::set_var("DIAS_HOME", v),
        None => std::env::remove_var("DIAS_HOME"),
    }
}

// IDEA 2 review F2: a redelivered ignored message must NOT append
// duplicate admission audit lines (DESIGN §5's dedupe claim). The
// first delivery is always audited (DM record + routine record);
// the repeat delivery of the SAME event is a known duplicate via
// the seen-set claim and writes nothing new. Distinct ignored
// messages still audit one line each.
#[tokio::test]
async fn handle_message_admission_redelivery_does_not_reaudit() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let prev = std::env::var("DIAS_HOME").ok();
    std::env::set_var("DIAS_HOME", dir.path());
    let registry = FileChannelRegistry::with_base_dir(dir.path().to_path_buf());
    let storage = Arc::new(MemoryStorage::new());
    let bot = storage
        .create_bot(NewBot {
            name: "Dedupe Bot".to_string(),
            description: String::new(),
            system_prompt: "You are Dedupe Bot.".to_string(),
            avatar_emoji: "🤖".to_string(),
            avatar_variant: None,
            avatar_color: None,
            allowed_tools: None,
            denied_tools: None,
            channel_bindings: None,
            skill_names: vec![],
            provider_id: None,
            model: None,
            template_key: None,
        })
        .unwrap();
    let patch: serde_json::Map<String, serde_json::Value> =
        serde_json::from_value(serde_json::json!({
            "sender_allowlist": [{"channel": "telegram", "sender_id": "@amy"}]
        }))
        .unwrap();
    let bot = storage.update_bot(&bot.id, &patch).unwrap();
    let state = make_state(Arc::new(registry), storage.clone(), Arc::new(NoHarness));
    let b = AutoReplyBinding {
        bot_id: bot.id.clone(),
        own_sender: Some("diasi_bot".to_string()),
        poll_channel_ids: Vec::new(),
        sender_allowlist: Vec::new(),
    };
    std::fs::write(
        dir.path().join("crons.json"),
        serde_json::json!({
            "jobs": [{
                "id": "cron_dedupe",
                "bot_id": bot.id,
                "prompt": "react",
                "trigger": {"kind": "channel_message", "channel": "telegram", "keyword": "let"},
                "enabled": true,
                "created_at": 0,
                "next_run_at": 0,
                "consecutive_failures": 0,
                "history": []
            }]
        })
        .to_string(),
    )
    .unwrap();
    let now = now_epoch();

    // Same ignored DM delivered TWICE, then a DISTINCT ignored DM.
    for _ in 0..2 {
        assert_eq!(
            handle_message(&state, "telegram", &b, msg("d1", "chat", Some("@mallory"), "let me in"), now).await,
            Outcome::NotAllowed
        );
    }
    assert_eq!(
        handle_message(&state, "telegram", &b, msg("d2", "chat", Some("@mallory"), "let me in too"), now).await,
        Outcome::NotAllowed
    );
    assert_eq!(state.tickets.len(), 0);

    let raw = std::fs::read_to_string(dir.path().join("admission-decisions.jsonl")).unwrap();
    let lines: Vec<serde_json::Value> = raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let dm_d1 = crate::server::tickets::channel_ticket_id("telegram", "d1");
    let dm_d2 = crate::server::tickets::channel_ticket_id("telegram", "d2");
    let rt_d1 = crate::server::tickets::routine_channel_ticket_id("cron_dedupe", "telegram", "d1");
    let rt_d2 = crate::server::tickets::routine_channel_ticket_id("cron_dedupe", "telegram", "d2");
    let count = |src: &str, tid: &str| {
        lines
            .iter()
            .filter(|l| l["source"] == src && l["ticket_id"] == tid)
            .count()
    };
    assert_eq!(count("channel_message", &dm_d1), 1, "redelivered ignored DM must audit exactly once: {lines:?}");
    assert_eq!(count("routine_channel", &rt_d1), 1, "redelivered ignored DM must not re-audit routines: {lines:?}");
    assert_eq!(count("channel_message", &dm_d2), 1, "a distinct ignored DM audits its own line");
    assert_eq!(count("routine_channel", &rt_d2), 1);
    assert_eq!(lines.len(), 4, "no other admission lines expected: {lines:?}");

    match prev {
        Some(v) => std::env::set_var("DIAS_HOME", v),
        None => std::env::remove_var("DIAS_HOME"),
    }
}

// IDEA 2 review F4: the DM-ignore path must close a webhook-route
// PRE-INTAKED ticket as done/dropped_not_allowed so the pump never
// dispatches an ignored sender's message — both for a real message
// id (deterministic ticket id) and for an id-less message (ticket
// keyed with a per-arrival nonce at intake, found via its stored
// payload).
#[tokio::test]
async fn handle_message_admission_closes_pre_intaked_tickets() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let prev = std::env::var("DIAS_HOME").ok();
    std::env::set_var("DIAS_HOME", dir.path());
    let registry = FileChannelRegistry::with_base_dir(dir.path().to_path_buf());
    let storage = Arc::new(MemoryStorage::new());
    let bot = storage
        .create_bot(NewBot {
            name: "Close Bot".to_string(),
            description: String::new(),
            system_prompt: "You are Close Bot.".to_string(),
            avatar_emoji: "🤖".to_string(),
            avatar_variant: None,
            avatar_color: None,
            allowed_tools: None,
            denied_tools: None,
            channel_bindings: None,
            skill_names: vec![],
            provider_id: None,
            model: None,
            template_key: None,
        })
        .unwrap();
    let patch: serde_json::Map<String, serde_json::Value> =
        serde_json::from_value(serde_json::json!({
            "sender_allowlist": [{"channel": "messenger", "sender_id": "@amy"}]
        }))
        .unwrap();
    let bot = storage.update_bot(&bot.id, &patch).unwrap();
    let state = make_state(Arc::new(registry), storage.clone(), Arc::new(NoHarness));
    let b = AutoReplyBinding {
        bot_id: bot.id.clone(),
        own_sender: Some("the_page".to_string()),
        poll_channel_ids: Vec::new(),
        sender_allowlist: Vec::new(),
    };
    let now = now_epoch();
    use crate::server::tickets::{NewTicket, TicketState};

    // Case 1: real message id — the route-layer intake (IDEA 1 §5)
    // already created the pending ticket under the deterministic id.
    let m1 = msg("m1", "chat9", Some("@mallory"), "hello there");
    let intake = state.tickets.intake(NewTicket::channel(&bot.id, "messenger", &m1));
    assert!(intake.created);
    assert_eq!(intake.ticket.state, TicketState::Pending);
    assert_eq!(
        handle_message(&state, "messenger", &b, m1, now).await,
        Outcome::NotAllowed
    );
    let t = state.tickets.get(&intake.ticket.id).unwrap();
    assert_eq!(t.state, TicketState::Done, "pre-intaked ticket must be closed");
    assert_eq!(t.outcome_note.as_deref(), Some("dropped_not_allowed"));

    // Case 2: id-less message — intake keyed it with a nonce, so
    // the deterministic lookup cannot find it; the close must fall
    // back to the stored payload.
    let m2 = msg("", "chat9", Some("@mallory"), "id-less hello");
    let intake2 = state.tickets.intake(NewTicket::channel(&bot.id, "messenger", &m2));
    assert!(intake2.created);
    assert_ne!(
        intake2.ticket.id,
        crate::server::tickets::channel_ticket_id("messenger", ""),
        "id-less intake must be nonce-keyed (IDEA 1 F7)"
    );
    assert_eq!(
        handle_message(&state, "messenger", &b, m2, now).await,
        Outcome::NotAllowed
    );
    let t2 = state.tickets.get(&intake2.ticket.id).unwrap();
    assert_eq!(t2.state, TicketState::Done, "id-less pre-intaked ticket must be closed too");
    assert_eq!(t2.outcome_note.as_deref(), Some("dropped_not_allowed"));

    match prev {
        Some(v) => std::env::set_var("DIAS_HOME", v),
        None => std::env::remove_var("DIAS_HOME"),
    }
}

// IDEA 2 review F3: an adapter-flagged bot sender (Telegram
// `from.is_bot` / Discord `author.bot`, carried on
// `InboundMessage.sender_is_bot`) classifies as bot-kind even when
// it is NOT the account itself — and a bot sender is never admitted
// via an allowlist, even its own entry on the list. No opt-in is
// set on the routine, so both the DM and the routine ignore it
// with reason `bot_sender`.
#[tokio::test]
async fn handle_message_admission_bot_flagged_sender_never_allowlisted() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let prev = std::env::var("DIAS_HOME").ok();
    std::env::set_var("DIAS_HOME", dir.path());
    let registry = FileChannelRegistry::with_base_dir(dir.path().to_path_buf());
    let storage = Arc::new(MemoryStorage::new());
    let bot = storage
        .create_bot(NewBot {
            name: "Ceiling Bot".to_string(),
            description: String::new(),
            system_prompt: "You are Ceiling Bot.".to_string(),
            avatar_emoji: "🤖".to_string(),
            avatar_variant: None,
            avatar_color: None,
            allowed_tools: None,
            denied_tools: None,
            channel_bindings: None,
            skill_names: vec![],
            provider_id: None,
            model: None,
            template_key: None,
        })
        .unwrap();
    // The other bot IS on the allowlist — the ceiling must still win.
    let patch: serde_json::Map<String, serde_json::Value> =
        serde_json::from_value(serde_json::json!({
            "sender_allowlist": [{"channel": "telegram", "sender_id": "@helper_bot"}]
        }))
        .unwrap();
    let bot = storage.update_bot(&bot.id, &patch).unwrap();
    let state = make_state(Arc::new(registry), storage.clone(), Arc::new(NoHarness));
    let b = AutoReplyBinding {
        bot_id: bot.id.clone(),
        own_sender: Some("diasi_bot".to_string()),
        poll_channel_ids: Vec::new(),
        sender_allowlist: Vec::new(),
    };
    std::fs::write(
        dir.path().join("crons.json"),
        serde_json::json!({
            "jobs": [{
                "id": "cron_ceiling",
                "bot_id": bot.id,
                "prompt": "react",
                "trigger": {"kind": "channel_message", "channel": "telegram", "keyword": "let"},
                "enabled": true,
                "created_at": 0,
                "next_run_at": 0,
                "consecutive_failures": 0,
                "history": []
            }]
        })
        .to_string(),
    )
    .unwrap();
    let now = now_epoch();

    let mut botmsg = msg("b1", "chat", Some("@helper_bot"), "let me in");
    botmsg.sender_is_bot = true;
    assert_eq!(
        handle_message(&state, "telegram", &b, botmsg, now).await,
        Outcome::NotAllowed,
        "a bot-flagged sender must be ignored even when allowlisted"
    );
    assert_eq!(state.tickets.len(), 0);

    let raw = std::fs::read_to_string(dir.path().join("admission-decisions.jsonl")).unwrap();
    let lines: Vec<serde_json::Value> = raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "DM + routine records expected: {lines:?}");
    for l in &lines {
        assert_eq!(l["decision"], "ignored");
        assert_eq!(l["reason"], "bot_sender", "line: {l}");
        assert_eq!(l["sender_kind"], "bot", "line: {l}");
    }

    match prev {
        Some(v) => std::env::set_var("DIAS_HOME", v),
        None => std::env::remove_var("DIAS_HOME"),
    }
}
