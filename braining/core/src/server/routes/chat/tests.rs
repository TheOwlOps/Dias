use super::*;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex as StdMutex};

mod context;
mod events;

// -- plan re-injection into /api/chat turns ---------------------------

/// RAII guard: point `$DIAS_HOME` at a fresh temp dir (restored
/// on drop), serialized through the process-global env lock.
struct TempHome {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    _dir: tempfile::TempDir,
    prev: Option<String>,
}

impl TempHome {
    async fn set() -> Self {
        let guard = crate::connectors::TEST_ENV_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let prev = std::env::var("DIAS_HOME").ok();
        std::env::set_var("DIAS_HOME", dir.path());
        Self { _guard: guard, _dir: dir, prev }
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var("DIAS_HOME", v),
            None => std::env::remove_var("DIAS_HOME"),
        }
    }
}

/// Harness double: configured, records every turn prompt it is
/// handed, answers with a canned reply.
struct PromptCaptureHarness {
    prompts: Arc<StdMutex<Vec<String>>>,
}

impl crate::server::Harness for PromptCaptureHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(
        &self,
        req: TurnRequest,
    ) -> crate::server::BoxFuture<'_, Result<TurnResult, TurnError>> {
        self.prompts.lock().unwrap().push(req.prompt.clone());
        Box::pin(async move {
            Ok(TurnResult {
                reply: "canned reply".to_string(),
                strategy: "react".to_string(),
                errors: serde_json::Map::new(),
            })
        })
    }
}

fn test_state(harness: Arc<dyn crate::server::Harness>) -> AppState {
    AppState {
        harness,
        tools: Arc::new(crate::server::defaults::EmptyToolRegistry),
        providers: Arc::new(crate::server::defaults::StaticProviderRegistry::default()),
        storage: Arc::new(crate::server::defaults::MemoryStorage::new()),
        updater: Arc::new(crate::server::defaults::GithubUpdater::new("test")),
        channels: Arc::new(crate::server::channels::FileChannelRegistry::new()),
        channel_adapters: Arc::new(crate::server::channels::adapter::AdapterRegistry::default()),
        version: "test".to_string(),
        start: std::time::Instant::now(),
        skills_dir: None,
        log: Arc::new(StdMutex::new(VecDeque::new())),
        turn: Arc::new(crate::server::state::TurnLocks::new()),
        pool: Arc::new(crate::server::state::TurnPool::new()),
        daemon_wired: false,
        api_port: 18080,
        instance_id: "test-instance".to_string(),
        mcp: dias_mcp::McpManager::new(),
        tickets: Arc::new(crate::server::tickets::TicketStore::in_memory()),
    }
}

fn save_session_plan(session_id: &str, steps: &[(&str, &str)]) {
    let raw: Vec<Value> = steps
        .iter()
        .map(|(t, s)| json!({"text": t, "status": s}))
        .collect();
    let steps = crate::tools::plan::normalize_steps(&Value::Array(raw)).unwrap();
    let path = crate::server::state::dias_home_dir().join("plans.json");
    crate::tools::plan::save_plan_at(&path, session_id, steps).unwrap();
}

fn new_computer_test_bot(
    state: &AppState,
    name: &str,
    denied: Option<Vec<String>>,
) -> crate::server::state::Bot {
    state
        .storage
        .create_bot(crate::server::state::NewBot {
            name: name.to_string(),
            description: String::new(),
            system_prompt: format!("You are {name}."),
            avatar_emoji: "🤖".to_string(),
            avatar_variant: None,
            avatar_color: None,
            allowed_tools: None,
            denied_tools: denied,
            channel_bindings: None,
            skill_names: Vec::new(),
            provider_id: None,
            model: None,
            template_key: None,
        })
        .unwrap()
}

async fn run_chat_turn(state: &AppState, session_id: &str, prompt: &str) {
    let mut map = serde_json::Map::new();
    map.insert("prompt".to_string(), json!(prompt));
    map.insert("session_id".to_string(), json!(session_id));
    match chat(State(state.clone()), HeaderMap::new(), JsonBody(map)).await {
        Ok(_) => {}
        Err(e) => panic!("chat turn failed: {}", e.message()),
    }
}

#[tokio::test]
async fn chat_turn_prompt_reinjects_open_plan() {
    let _home = TempHome::set().await;
    let prompts = Arc::new(StdMutex::new(Vec::new()));
    let state = test_state(Arc::new(PromptCaptureHarness { prompts: prompts.clone() }));
    save_session_plan(
        "chat-plan-sess",
        &[
            ("VIỆC ĐÃ XONG ZZZ", "done"),
            ("VIỆC ĐANG DỞ QWE", "in_progress"),
        ],
    );
    run_chat_turn(&state, "chat-plan-sess", "tiếp tục đi em").await;
    let prompts = prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    let prompt = &prompts[0];
    assert!(prompt.starts_with("## Kế hoạch đang mở của phiên này"), "prompt: {prompt}");
    assert!(prompt.contains("VIỆC ĐANG DỞ QWE"), "prompt: {prompt}");
    assert!(!prompt.contains("VIỆC ĐÃ XONG ZZZ"), "prompt: {prompt}");
    assert!(prompt.ends_with("tiếp tục đi em"), "prompt: {prompt}");
}

fn load_session_plan(session_id: &str) -> crate::tools::plan::SessionPlan {
    let path = crate::server::state::dias_home_dir().join("plans.json");
    crate::tools::plan::load_plan_at(&path, session_id).expect("plan stored")
}

#[tokio::test]
async fn chat_json_turn_end_settles_open_plan_steps() {
    let _home = TempHome::set().await;
    let prompts = Arc::new(StdMutex::new(Vec::new()));
    let state = test_state(Arc::new(PromptCaptureHarness { prompts }));
    save_session_plan(
        "chat-settle-json",
        &[
            ("BƯỚC ĐÃ XONG", "done"),
            ("BƯỚC ĐANG DỞ", "in_progress"),
            ("BƯỚC CHƯA LÀM", "pending"),
            ("BƯỚC KẸT SẴN", "blocked"),
        ],
    );
    run_chat_turn(&state, "chat-settle-json", "làm tiếp đi").await;
    let plan = load_session_plan("chat-settle-json");
    let by_text = |t: &str| plan.steps.iter().find(|s| s.text == t).unwrap();
    assert_eq!(by_text("BƯỚC ĐÃ XONG").status, "done");
    for t in ["BƯỚC ĐANG DỞ", "BƯỚC CHƯA LÀM"] {
        assert_eq!(by_text(t).status, "blocked", "step {t}");
        assert_eq!(
            by_text(t).error.as_deref(),
            Some(crate::tools::plan::SETTLE_ERROR),
            "step {t}"
        );
    }
    // Already blocked before the turn: untouched, no settle error.
    assert_eq!(by_text("BƯỚC KẸT SẴN").status, "blocked");
    assert_eq!(by_text("BƯỚC KẸT SẴN").error, None);
}

#[tokio::test]
async fn chat_sse_turn_end_settles_open_plan_steps() {
    let _home = TempHome::set().await;
    let prompts = Arc::new(StdMutex::new(Vec::new()));
    let state = test_state(Arc::new(PromptCaptureHarness { prompts }));
    save_session_plan(
        "chat-settle-sse",
        &[("BƯỚC ĐANG DỞ SSE", "in_progress"), ("BƯỚC XONG SSE", "done")],
    );
    let mut map = serde_json::Map::new();
    map.insert("prompt".to_string(), json!("làm tiếp đi"));
    map.insert("session_id".to_string(), json!("chat-settle-sse"));
    let mut headers = HeaderMap::new();
    headers.insert(
        header::ACCEPT,
        axum::http::HeaderValue::from_static("text/event-stream"),
    );
    let resp = chat(State(state.clone()), headers, JsonBody(map))
        .await
        .unwrap();
    // Consume the whole stream so the turn future is polled to Ready.
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(!bytes.is_empty());
    let plan = load_session_plan("chat-settle-sse");
    let doing = plan
        .steps
        .iter()
        .find(|s| s.text == "BƯỚC ĐANG DỞ SSE")
        .unwrap();
    assert_eq!(doing.status, "blocked");
    assert_eq!(
        doing.error.as_deref(),
        Some(crate::tools::plan::SETTLE_ERROR)
    );
    let done = plan.steps.iter().find(|s| s.text == "BƯỚC XONG SSE").unwrap();
    assert_eq!(done.status, "done");
}

#[tokio::test]
async fn chat_turn_prompt_unchanged_without_open_plan() {
    let _home = TempHome::set().await;
    let prompts = Arc::new(StdMutex::new(Vec::new()));
    let state = test_state(Arc::new(PromptCaptureHarness { prompts: prompts.clone() }));
    run_chat_turn(&state, "chat-fresh-sess", "chào em").await;
    let prompts = prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    // No plan, no history: the prompt reaches the harness verbatim.
    assert_eq!(prompts[0], "chào em");
}

// -- video attachments on /api/chat turns ------------------------

/// Base64 of `b"hello-video-bytes"`.
const VIDEO_PAYLOAD_B64: &str = "aGVsbG8tdmlkZW8tYnl0ZXM=";
const VIDEO_PAYLOAD: &[u8] = b"hello-video-bytes";

fn video_attachment_item() -> Value {
    json!({
        "mime": "video/mp4",
        "data_base64": VIDEO_PAYLOAD_B64,
        "name": "clip.mp4",
    })
}

fn stored_uploads() -> Vec<std::path::PathBuf> {
    let dir = crate::server::attachments::uploads_dir();
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("uploads dir {} unreadable: {e}", dir.display()))
        .flatten()
        .map(|e| e.path())
        .collect();
    files.sort();
    files
}

#[tokio::test]
async fn chat_turn_with_video_stores_upload_and_appends_reference() {
    let _home = TempHome::set().await;
    let prompts = Arc::new(StdMutex::new(Vec::new()));
    let state = test_state(Arc::new(PromptCaptureHarness { prompts: prompts.clone() }));
    let mut map = serde_json::Map::new();
    map.insert("prompt".to_string(), json!("xem video này giúp anh"));
    map.insert("session_id".to_string(), json!("chat-video-sess"));
    map.insert("images".to_string(), json!([video_attachment_item()]));
    chat(State(state.clone()), HeaderMap::new(), JsonBody(map))
        .await
        .unwrap_or_else(|e| panic!("chat turn with video failed: {}", e.message()));

    // The video was decoded and stored under $DIAS_HOME/uploads/
    // with the mime-derived extension and the exact payload bytes.
    let files = stored_uploads();
    assert_eq!(files.len(), 1, "uploads: {files:?}");
    assert_eq!(files[0].extension().and_then(|e| e.to_str()), Some("mp4"));
    assert_eq!(std::fs::read(&files[0]).unwrap(), VIDEO_PAYLOAD);

    // The harness prompt carries the reference line at its end so
    // the bot can analyse the video by path.
    let expected_line = crate::server::attachments::video_reference_line(&files[0]);
    let prompts = prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    let prompt = &prompts[0];
    assert!(prompt.contains("[video attached: "), "prompt: {prompt}");
    assert!(prompt.contains("video_analyze"), "prompt: {prompt}");
    assert!(prompt.ends_with(&expected_line), "prompt: {prompt}");
}

#[tokio::test]
async fn chat_turn_video_only_without_prompt_uses_reference_line() {
    let _home = TempHome::set().await;
    let prompts = Arc::new(StdMutex::new(Vec::new()));
    let state = test_state(Arc::new(PromptCaptureHarness { prompts: prompts.clone() }));
    let mut map = serde_json::Map::new();
    map.insert("session_id".to_string(), json!("chat-video-only-sess"));
    map.insert("images".to_string(), json!([video_attachment_item()]));
    chat(State(state.clone()), HeaderMap::new(), JsonBody(map))
        .await
        .unwrap_or_else(|e| panic!("video-only chat turn failed: {}", e.message()));

    let files = stored_uploads();
    assert_eq!(files.len(), 1, "uploads: {files:?}");
    let expected_line = crate::server::attachments::video_reference_line(&files[0]);
    let prompts = prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    // No prompt text at all: the turn's prompt IS the reference line.
    assert_eq!(prompts[0], expected_line);
}

#[tokio::test]
async fn chat_turn_rejects_unknown_attachment_mime() {
    let _home = TempHome::set().await;
    let prompts = Arc::new(StdMutex::new(Vec::new()));
    let state = test_state(Arc::new(PromptCaptureHarness { prompts }));
    let mut map = serde_json::Map::new();
    map.insert("prompt".to_string(), json!("xem giúp anh"));
    map.insert("session_id".to_string(), json!("chat-bad-mime-sess"));
    map.insert(
        "images".to_string(),
        json!([{"mime": "application/x-msdownload", "data_base64": "aGVsbG8="}]),
    );
    let err = chat(State(state.clone()), HeaderMap::new(), JsonBody(map))
        .await
        .err()
        .expect("unknown attachment mime must be rejected");
    assert!(
        err.message().contains("must be one of"),
        "error: {}",
        err.message()
    );
}

// -- retrieval sources / counts on turn responses ----------------

/// Harness double that performs a STUB `web_search` execution
/// inside the turn: it feeds a canned search-result value through
/// the exact recording helper `WebSearch::execute` calls on every
/// Ok return, so the route's retrieval plumbing (collector scope,
/// dedupe, response fields) is exercised end to end without the
/// network. The canned result repeats one URL on purpose — the
/// response must dedupe it, first title wins.
struct StubSearchHarness;

impl crate::server::Harness for StubSearchHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(
        &self,
        _req: TurnRequest,
    ) -> crate::server::BoxFuture<'_, Result<TurnResult, TurnError>> {
        Box::pin(async move {
            crate::tools::retrieval::record_search_result(&json!({
                "query": "stub query",
                "results": [
                    { "title": "Hit A", "url": "https://a.example/" },
                    { "title": "Hit A duplicate", "url": "https://a.example/" },
                    { "title": "Hit B", "url": "https://b.example/2" },
                ],
                "count": 3,
            }));
            Ok(TurnResult {
                reply: "đã tra cứu".to_string(),
                strategy: "react".to_string(),
                errors: serde_json::Map::new(),
            })
        })
    }
}

fn expected_stub_sources() -> Value {
    json!([
        { "title": "Hit A", "url": "https://a.example/" },
        { "title": "Hit B", "url": "https://b.example/2" },
    ])
}

#[tokio::test]
async fn chat_json_response_carries_sources_and_retrieval_counts() {
    let _home = TempHome::set().await;
    let state = test_state(Arc::new(StubSearchHarness));
    let mut map = serde_json::Map::new();
    map.insert("prompt".to_string(), json!("tra cứu giúp em"));
    map.insert("session_id".to_string(), json!("chat-sources-json"));
    let resp = chat(State(state), HeaderMap::new(), JsonBody(map))
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    // One stub search execution: searched=1, no fetches; the
    // duplicate URL is deduped (first-seen title/order kept).
    assert_eq!(body["sources"], expected_stub_sources(), "body: {body}");
    assert_eq!(
        body["retrieval"],
        json!({ "searched": 1, "fetched": 0 }),
        "body: {body}"
    );
}

#[tokio::test]
async fn chat_json_response_without_tools_has_empty_sources_and_zero_counts() {
    let _home = TempHome::set().await;
    let prompts = Arc::new(StdMutex::new(Vec::new()));
    let state = test_state(Arc::new(PromptCaptureHarness { prompts }));
    let mut map = serde_json::Map::new();
    map.insert("prompt".to_string(), json!("chào em"));
    map.insert("session_id".to_string(), json!("chat-sources-none"));
    let resp = chat(State(state), HeaderMap::new(), JsonBody(map))
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    // A no-retrieval turn still carries both fields, empty/zero —
    // never absent, never parsed out of the reply text.
    assert_eq!(body["sources"], json!([]), "body: {body}");
    assert_eq!(
        body["retrieval"],
        json!({ "searched": 0, "fetched": 0 }),
        "body: {body}"
    );
}

#[tokio::test]
async fn chat_sse_done_event_carries_sources_and_retrieval_counts() {
    let _home = TempHome::set().await;
    let state = test_state(Arc::new(StubSearchHarness));
    let mut map = serde_json::Map::new();
    map.insert("prompt".to_string(), json!("tra cứu giúp em"));
    map.insert("session_id".to_string(), json!("chat-sources-sse"));
    let mut headers = HeaderMap::new();
    headers.insert(
        header::ACCEPT,
        axum::http::HeaderValue::from_static("text/event-stream"),
    );
    let resp = chat(State(state), headers, JsonBody(map)).await.unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let raw = String::from_utf8(bytes.to_vec()).unwrap();
    // The terminal `done` event carries both fields, same values
    // as the JSON path.
    let done_tail = raw
        .split("event: done")
        .nth(1)
        .unwrap_or_else(|| panic!("stream has no done event: {raw}"));
    let data_line = done_tail
        .lines()
        .find(|l| l.starts_with("data: "))
        .expect("done event has a data line");
    let payload: Value =
        serde_json::from_str(data_line.strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(payload["sources"], expected_stub_sources(), "done: {payload}");
    assert_eq!(
        payload["retrieval"],
        json!({ "searched": 1, "fetched": 0 }),
        "done: {payload}"
    );
}

// -- DM reply cleaning (research-pack leak) ------------------------

/// A bot reply polluted with a fenced ```json dump AND a bare
/// JSON dump (both must go), wrapped in normal prose, plus a
/// short inline JSON snippet that must survive.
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

impl crate::server::Harness for DumpHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(
        &self,
        _req: TurnRequest,
    ) -> crate::server::BoxFuture<'_, Result<TurnResult, TurnError>> {
        Box::pin(async move {
            Ok(TurnResult {
                reply: dump_reply(),
                strategy: "react".to_string(),
                errors: serde_json::Map::new(),
            })
        })
    }
}

#[test]
fn clean_dm_reply_strips_dumps_but_keeps_prose_and_short_json() {
    assert_cleaned(&clean_dm_reply(&dump_reply()));
    // Plain conversational text passes through untouched.
    let plain = "Chào anh! Hôm nay anh thế nào rồi?";
    assert_eq!(clean_dm_reply(plain), plain);
}

#[tokio::test]
async fn chat_json_reply_is_cleaned_before_persist_and_return() {
    let _home = TempHome::set().await;
    let state = test_state(Arc::new(DumpHarness));
    let mut map = serde_json::Map::new();
    map.insert("prompt".to_string(), json!("tra cứu giúp em"));
    map.insert("session_id".to_string(), json!("dm-dump-json"));
    let resp = chat(State(state.clone()), HeaderMap::new(), JsonBody(map))
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_cleaned(body["reply"].as_str().unwrap());
    // The persisted assistant message is the same cleaned text.
    let history = state.storage.list_session_messages("dm-dump-json");
    let assistant = history
        .iter()
        .find(|m| m.role == "assistant")
        .expect("assistant reply persisted");
    assert_cleaned(&assistant.content);
    assert_eq!(assistant.content, body["reply"].as_str().unwrap());
}

#[tokio::test]
async fn chat_sse_reply_is_cleaned_before_persist_and_emit() {
    let _home = TempHome::set().await;
    let state = test_state(Arc::new(DumpHarness));
    let mut map = serde_json::Map::new();
    map.insert("prompt".to_string(), json!("tra cứu giúp em"));
    map.insert("session_id".to_string(), json!("dm-dump-sse"));
    let mut headers = HeaderMap::new();
    headers.insert(
        header::ACCEPT,
        axum::http::HeaderValue::from_static("text/event-stream"),
    );
    let resp = chat(State(state.clone()), headers, JsonBody(map))
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let raw = String::from_utf8(bytes.to_vec()).unwrap();
    // The emitted `message` event carries the cleaned text.
    assert!(raw.contains("event: message"), "stream: {raw}");
    assert!(raw.contains("Kết luận: chọn phương án A nhé."), "stream: {raw}");
    assert!(!raw.contains("fenced-dump-marker"), "stream: {raw}");
    assert!(!raw.contains("Result 0"), "stream: {raw}");
    // And the persisted assistant message matches it.
    let history = state.storage.list_session_messages("dm-dump-sse");
    let assistant = history
        .iter()
        .find(|m| m.role == "assistant")
        .expect("assistant reply persisted");
    assert_cleaned(&assistant.content);
}

// -- session isolation (A2-W3-02) --------------------------------

fn assert_session_rejected(session_id: &str, bot_id: Option<&str>) {
    let err = validate_chat_session(session_id, bot_id)
        .expect_err(&format!("session {session_id:?} must be rejected"));
    assert_eq!(err.status(), axum::http::StatusCode::BAD_REQUEST);
    assert_eq!(err.message(), "session_id must belong to this bot");
}

#[test]
fn validate_chat_session_accepts_own_botmsg_session() {
    assert!(validate_chat_session("botmsg_bot-a", Some("bot-a")).is_ok());
}

#[test]
fn validate_chat_session_accepts_own_botmsg_variant() {
    assert!(validate_chat_session("botmsg_bot-a_x", Some("bot-a")).is_ok());
    assert!(
        validate_chat_session("botmsg_bot-a_resumed-2", Some("bot-a")).is_ok()
    );
}

#[test]
fn validate_chat_session_rejects_other_bots_session() {
    assert_session_rejected("botmsg_bot-b", Some("bot-a"));
    assert_session_rejected("botmsg_bot-b_x", Some("bot-a"));
}

#[test]
fn validate_chat_session_rejects_group_dm_session() {
    // Group-DM sessions are `botmsg_<group_id>_<bot_id>` — even when
    // the trailing bot is the requesting bot, they are not this
    // bot's 1:1 session and do not belong to /api/chat.
    assert_session_rejected("botmsg_group-1_bot-a", Some("bot-a"));
}

#[test]
fn validate_chat_session_rejects_global_dm_session() {
    assert_session_rejected("botmsg_dm_bot-a", Some("bot-a"));
}

#[test]
fn validate_chat_session_rejects_cron_session() {
    assert_session_rejected("cron_job-1", Some("bot-a"));
    assert_session_rejected("cron_job-1", None);
}

#[test]
fn validate_chat_session_rejects_channel_session() {
    // Channel conversations (`chan_<channel>_<chat_id>`) are driven
    // by channel_runner, never by /api/chat.
    assert_session_rejected("chan_zalo_12345", Some("bot-a"));
    assert_session_rejected("chan_zalo_12345", None);
}

#[test]
fn validate_chat_session_rejects_derived_scratch_sessions() {
    // Server-derived scratch sessions (compaction / memory
    // extraction sub-turns) are not client-addressable.
    assert_session_rejected("compact_session_123", Some("bot-a"));
    assert_session_rejected("memextract_botmsg_bot-a", Some("bot-a"));
}

#[test]
fn validate_chat_session_rejects_botmsg_without_bot_id() {
    assert_session_rejected("botmsg_bot-a", None);
    assert_session_rejected("botmsg_bot-a", Some(""));
}

#[test]
fn validate_chat_session_rejection_carries_machine_readable_code() {
    // The desktop maps this code to a localized human message
    // instead of showing the raw string (the v0.4.0 incident: the
    // guard's 400 rendered as a "backend is not running" banner).
    // The human `message()` asserted above stays exactly as-is.
    let err = validate_chat_session("botmsg_bot-b", Some("bot-a")).unwrap_err();
    assert_eq!(err.code(), Some("session_bot_mismatch"));
    let err = validate_chat_session("botmsg_bot-a", None).unwrap_err();
    assert_eq!(err.code(), Some("session_bot_mismatch"));
    let err = validate_chat_session("cron_job-1", None).unwrap_err();
    assert_eq!(err.code(), Some("session_bot_mismatch"));
}

#[test]
fn validate_chat_session_accepts_plain_session_ids() {
    assert!(validate_chat_session("session_123", Some("bot-a")).is_ok());
    assert!(validate_chat_session("session_123", None).is_ok());
    assert!(validate_chat_session("client-generated-id", None).is_ok());
}

// -- session scoping (cross-bot isolation) --------------------

#[test]
fn scoped_session_id_scopes_plain_ids_per_bot_only() {
    // Bot-less chat keeps its own namespace, unchanged.
    assert_eq!(scoped_session_id("dm", None), "dm");
    assert_eq!(scoped_session_id("dm", Some("")), "dm");
    // A plain id with a bot is scoped to that bot.
    assert_eq!(scoped_session_id("dm", Some("bot-a")), "botchat_bot-a_dm");
    assert_eq!(scoped_session_id("dm", Some("bot-b")), "botchat_bot-b_dm");
    // Already bot-namespaced (desktop) ids are unchanged.
    assert_eq!(
        scoped_session_id("botmsg_bot-a", Some("bot-a")),
        "botmsg_bot-a"
    );
    assert_eq!(
        scoped_session_id("botmsg_bot-a_new", Some("bot-a")),
        "botmsg_bot-a_new"
    );
    // Echoing a returned scoped id back does not double-scope.
    assert_eq!(
        scoped_session_id("botchat_bot-a_dm", Some("bot-a")),
        "botchat_bot-a_dm"
    );
}

#[test]
fn validate_chat_session_guards_scoped_botchat_ids() {
    assert!(validate_chat_session("botchat_bot-a_dm", Some("bot-a")).is_ok());
    assert_session_rejected("botchat_bot-b_dm", Some("bot-a"));
    assert_session_rejected("botchat_bot-a_dm", None);
    assert_session_rejected("botchat_bot-a_dm", Some(""));
}

async fn run_chat_turn_as(
    state: &AppState,
    session_id: &str,
    bot_id: Option<&str>,
    prompt: &str,
) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("prompt".to_string(), json!(prompt));
    map.insert("session_id".to_string(), json!(session_id));
    if let Some(bot_id) = bot_id {
        map.insert("bot_id".to_string(), json!(bot_id));
    }
    let resp = chat(State(state.clone()), HeaderMap::new(), JsonBody(map))
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

/// Regression for the cap 18-bot-dm harness defect: two bots
/// driven through /api/chat with the SAME plain session name
/// must never see each other's turns. On the pre-fix tree B's
/// plant turn was injected into A's history (and vice versa)
/// because history was keyed by the plain session id alone.
#[tokio::test]
async fn chat_same_plain_session_name_is_isolated_per_bot() {
    let _home = TempHome::set().await;
    let prompts = Arc::new(StdMutex::new(Vec::new()));
    let state = test_state(Arc::new(PromptCaptureHarness {
        prompts: prompts.clone(),
    }));
    let bot_a = new_computer_test_bot(&state, "Alpha", None);
    let bot_b = new_computer_test_bot(&state, "Bravo", None);

    // Interleaved plant turns under one shared session name.
    let resp_a = run_chat_turn_as(
        &state,
        "dm-shared",
        Some(&bot_a.id),
        "ALPHA-PLANT-4412",
    )
    .await;
    run_chat_turn_as(&state, "dm-shared", Some(&bot_b.id), "BRAVO-PLANT-9077").await;
    // The response carries the canonical scoped id for the bot.
    let scoped_a = format!("botchat_{}_dm-shared", bot_a.id);
    let scoped_b = format!("botchat_{}_dm-shared", bot_b.id);
    assert_eq!(resp_a["session_id"], json!(scoped_a), "resp: {resp_a}");
    // Follow-up turns for each bot.
    run_chat_turn_as(&state, "dm-shared", Some(&bot_a.id), "recall now").await;
    run_chat_turn_as(&state, "dm-shared", Some(&bot_b.id), "recall now").await;

    let guard = prompts.lock().unwrap();
    assert_eq!(guard.len(), 4);
    // B's first turn saw NO history at all (pre-fix it was
    // injected A's plant as shared history).
    assert_eq!(guard[1], "BRAVO-PLANT-9077", "prompt: {}", guard[1]);
    // A's follow-up sees only A's own plant.
    assert!(guard[2].contains("ALPHA-PLANT-4412"), "prompt: {}", guard[2]);
    assert!(!guard[2].contains("BRAVO-PLANT-9077"), "prompt: {}", guard[2]);
    // B's follow-up sees only B's own plant.
    assert!(guard[3].contains("BRAVO-PLANT-9077"), "prompt: {}", guard[3]);
    assert!(!guard[3].contains("ALPHA-PLANT-4412"), "prompt: {}", guard[3]);
    drop(guard);

    // Storage agrees: two scoped histories, nothing under the
    // shared plain name.
    assert_eq!(state.storage.list_session_messages(&scoped_a).len(), 4);
    assert_eq!(state.storage.list_session_messages(&scoped_b).len(), 4);
    assert!(state.storage.list_session_messages("dm-shared").is_empty());

    // Echoing the canonical scoped id back (what a client that
    // stores the returned id does) lands in the SAME history —
    // no double-scoping.
    run_chat_turn_as(&state, &scoped_a, Some(&bot_a.id), "echo turn").await;
    let guard = prompts.lock().unwrap();
    assert!(guard[4].contains("ALPHA-PLANT-4412"), "prompt: {}", guard[4]);
    assert!(!guard[4].contains("BRAVO-PLANT-9077"), "prompt: {}", guard[4]);
    drop(guard);
    assert_eq!(state.storage.list_session_messages(&scoped_a).len(), 6);
    assert!(state
        .storage
        .list_session_messages(&format!("botchat_{}_{scoped_a}", bot_a.id))
        .is_empty());

    // Bot-less chat on the same name is its own namespace: it
    // sees neither bot's turns, and its own turns accumulate
    // under the plain id as before.
    run_chat_turn_as(&state, "dm-shared", None, "botless hello").await;
    run_chat_turn_as(&state, "dm-shared", None, "botless again").await;
    let guard = prompts.lock().unwrap();
    assert_eq!(guard[5], "botless hello", "prompt: {}", guard[5]);
    assert!(guard[6].contains("botless hello"), "prompt: {}", guard[6]);
    assert!(!guard[6].contains("ALPHA-PLANT-4412"), "prompt: {}", guard[6]);
    assert!(!guard[6].contains("BRAVO-PLANT-9077"), "prompt: {}", guard[6]);
}

/// Amendment A: a history stored under a plain id BEFORE
/// scoping existed is claimed by the first bot that returns to
/// that session name — it stays readable for that bot (plan
/// included) — and is NOT readable by any other bot after.
#[tokio::test]
async fn chat_legacy_plain_history_is_claimed_by_first_bot_only() {
    let _home = TempHome::set().await;
    let prompts = Arc::new(StdMutex::new(Vec::new()));
    let state = test_state(Arc::new(PromptCaptureHarness {
        prompts: prompts.clone(),
    }));
    let bot_a = new_computer_test_bot(&state, "Heir", None);
    let bot_b = new_computer_test_bot(&state, "Stranger", None);
    // Pre-scoping history + plan under the plain session name.
    state
        .storage
        .append_session_message("legacy-dm", "user", "LEGACY-FACT-1234");
    state
        .storage
        .append_session_message("legacy-dm", "assistant", "noted");
    save_session_plan("legacy-dm", &[("LEGACY-PLAN-STEP", "in_progress")]);

    run_chat_turn_as(&state, "legacy-dm", Some(&bot_a.id), "continue please").await;
    run_chat_turn_as(&state, "legacy-dm", Some(&bot_b.id), "continue please").await;

    let prompts = prompts.lock().unwrap();
    // The claiming bot continues the legacy conversation,
    // history AND open plan included.
    assert!(prompts[0].contains("LEGACY-FACT-1234"), "prompt: {}", prompts[0]);
    assert!(prompts[0].contains("LEGACY-PLAN-STEP"), "prompt: {}", prompts[0]);
    // The second bot gets neither.
    assert!(!prompts[1].contains("LEGACY-FACT-1234"), "prompt: {}", prompts[1]);
    assert!(!prompts[1].contains("LEGACY-PLAN-STEP"), "prompt: {}", prompts[1]);
    drop(prompts);

    // The legacy rows moved (not copied): plain name is empty,
    // the claimer's scoped session holds them.
    assert!(state.storage.list_session_messages("legacy-dm").is_empty());
    let scoped_a = format!("botchat_{}_legacy-dm", bot_a.id);
    let msgs_a = state.storage.list_session_messages(&scoped_a);
    assert!(
        msgs_a.iter().any(|m| m.content.contains("LEGACY-FACT-1234")),
        "scoped history: {msgs_a:?}"
    );
    let scoped_b = format!("botchat_{}_legacy-dm", bot_b.id);
    assert!(state
        .storage
        .list_session_messages(&scoped_b)
        .iter()
        .all(|m| !m.content.contains("LEGACY-FACT-1234")));
}

/// Harness double with NO provider configured: if the session
/// guard did not fire first, `chat()` would answer 503 instead
/// of the expected 400.
struct UnconfiguredHarness;

impl crate::server::Harness for UnconfiguredHarness {
    fn is_configured(&self) -> bool {
        false
    }
    fn run_turn(
        &self,
        _req: TurnRequest,
    ) -> crate::server::BoxFuture<'_, Result<TurnResult, TurnError>> {
        Box::pin(async move { Err(TurnError::NotConfigured) })
    }
}

#[tokio::test]
async fn chat_rejects_foreign_botmsg_session_with_400_before_503() {
    let state = test_state(Arc::new(UnconfiguredHarness));
    let mut map = serde_json::Map::new();
    map.insert("prompt".to_string(), json!("hi"));
    map.insert("bot_id".to_string(), json!("bot-a"));
    map.insert("session_id".to_string(), json!("botmsg_bot-b"));
    let err = chat(State(state), HeaderMap::new(), JsonBody(map))
        .await
        .expect_err("foreign botmsg session must be rejected");
    assert_eq!(err.status(), axum::http::StatusCode::BAD_REQUEST);
    assert_eq!(err.message(), "session_id must belong to this bot");
}
