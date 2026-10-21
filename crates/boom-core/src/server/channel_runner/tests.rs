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
    channels::FileChannelRegistry,
    defaults::{
        EmptyToolRegistry, GithubUpdater, MemoryStorage, NoHarness, NoZalo,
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
    }
}

fn binding(own_sender: Option<&str>) -> AutoReplyBinding {
    AutoReplyBinding {
        bot_id: "bot1".to_string(),
        own_sender: own_sender.map(|s| s.to_string()),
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
        zalo: Arc::new(NoZalo),
        channels,
        version: "test".to_string(),
        start: Instant::now(),
        skills_dir: None,
        log: Arc::new(Mutex::new(VecDeque::new())),
        turn: Arc::new(crate::server::state::TurnLocks::new()),
        daemon_wired: false,
        api_port: 18080,
        instance_id: "test-instance".to_string(),
        mcp: crate::tools::mcp::McpManager::new(),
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
    let b = binding(Some("boomi_bot"));
    let now = 10_000;
    // The owner posts as the account → self-echo + pause.
    let own = msg("1", "chat", Some("@Boomi_Bot"), "I'll take it from here");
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
    let b = binding(Some("boomi_bot"));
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
    let m = msg("1", "c", Some("@Boomi_Bot"), "x");
    assert!(is_self_echo(&m, Some("boomi_bot")));
    assert!(is_self_echo(&m, Some("@boomi_bot")));
    assert!(!is_self_echo(&m, Some("other_bot")));
    assert!(!is_self_echo(&m, None));
    let anonymous = msg("2", "c", None, "x");
    assert!(!is_self_echo(&anonymous, Some("boomi_bot")));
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
    let b = binding(Some("boomi_bot"));
    let now = now_epoch();
    let own = msg("1", "chat", Some("@boomi_bot"), "taking over");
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
        r#"{"token":"123456:TESTTOKEN","bot_username":"boomi_bot","connected_at":"2026-10-21T00:00:00"}"#,
    )
    .unwrap();
    assert!(reg.auto_reply_binding("telegram").is_none());

    // auto_reply without a bot_id → still off.
    std::fs::write(
        &path,
        r#"{"token":"123456:TESTTOKEN","bot_username":"boomi_bot","connected_at":"2026-10-21T00:00:00","auto_reply":true}"#,
    )
    .unwrap();
    assert!(reg.auto_reply_binding("telegram").is_none());

    // Full opt-in → binding with the account's own sender label.
    std::fs::write(
        &path,
        r#"{"token":"123456:TESTTOKEN","bot_username":"boomi_bot","connected_at":"2026-10-21T00:00:00","bot_id":"bot_1","auto_reply":true}"#,
    )
    .unwrap();
    let b = reg.auto_reply_binding("telegram").expect("binding");
    assert_eq!(b.bot_id, "bot_1");
    assert_eq!(b.own_sender.as_deref(), Some("boomi_bot"));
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
            "bot_username": "boomi_bot",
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
    // The conversation persisted under the channel session key.
    assert_eq!(
        state
            .storage
            .list_session_messages("chan_telegram_4242")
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
