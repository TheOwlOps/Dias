use super::*;

// -- structured kind/object on status events ------------------

fn payload_of(phase: &str, detail: Option<&str>) -> Value {
    let p = match detail {
        Some(d) => crate::harness::TurnPhase::with_detail(phase, d),
        None => crate::harness::TurnPhase::new(phase),
    };
    phase_payload(&p)
}

#[test]
fn status_event_file_tool_has_kind_compute_and_no_object() {
    let v = payload_of("tool_call", Some("read_file \u{b7} /home/son/private/notes.txt"));
    assert_eq!(v["phase"], "tool_call");
    assert_eq!(v["kind"], "compute", "payload: {v}");
    // The filesystem path in the detail must NOT be promoted
    // into a structured `object` key — the key is absent.
    assert!(v.get("object").is_none(), "payload: {v}");
}

#[test]
fn status_event_web_fetch_object_is_exactly_the_host() {
    let v = payload_of(
        "searching",
        Some("web_fetch \u{b7} https://user:secret@Example.COM:8443/private/path?q=token"),
    );
    assert_eq!(v["kind"], "fetch", "payload: {v}");
    let object = v["object"].as_str().expect("object present");
    // Host only: no userinfo, port, path, or query survives.
    assert_eq!(object, "example.com");
    assert!(
        !object.contains('/') && !object.contains('?') && !object.contains(':')
            && !object.contains('@'),
        "object must be a bare host: {object}"
    );
}

#[test]
fn status_event_path_or_query_text_never_leaks_into_object() {
    // Even for a fetch-kind tool, a non-URL summary (a filesystem
    // path here) yields NO object key at all.
    let v = payload_of("tool_call", Some("web_fetch \u{b7} /home/son/private/file.txt"));
    assert_eq!(v["kind"], "fetch", "payload: {v}");
    assert!(v.get("object").is_none(), "payload: {v}");
    // A search query's text (even one containing a path) is never
    // promoted to an object either.
    let v = payload_of("searching", Some("web_search \u{b7} giá vàng /home/son hôm nay"));
    assert_eq!(v["kind"], "search", "payload: {v}");
    assert!(v.get("object").is_none(), "payload: {v}");
}

#[test]
fn status_event_kind_mapping_and_browse_host() {
    let v = payload_of(
        "tool_call",
        Some("browser_open \u{b7} https://sub.example.org:443/x"),
    );
    assert_eq!(v["kind"], "browse", "payload: {v}");
    assert_eq!(v["object"], "sub.example.org", "payload: {v}");
    // tool_result details carry only the tool name: the kind
    // still resolves, but with no arg summary there is no object.
    let v = payload_of("tool_result", Some("deep_research"));
    assert_eq!(v["kind"], "search", "payload: {v}");
    assert!(v.get("object").is_none(), "payload: {v}");
    let v = payload_of("tool_result", Some("web_search:error"));
    assert_eq!(v["kind"], "search", "payload: {v}");
    // Non-tool phases are `other`, with no object.
    let v = payload_of("thinking", None);
    assert_eq!(v["kind"], "other", "payload: {v}");
    assert!(v.get("object").is_none(), "payload: {v}");
}

#[test]
fn friendly_error_code_assist_license_wall_is_explained() {
    let msg = friendly_turn_error(
        "chitchat turn failed: stream failed: LLM API error (HTTP 403): \
         HTTP 403 Forbidden from gemini-oauth for model 'gemini-3.8-flash': \
         { \"error\": { \"code\": 403, \"message\": \"You do not have a valid \
         license of this product. Please contact your administrator\" } }",
    );
    assert!(msg.contains("Code Assist"), "got: {msg}");
    assert!(msg.contains("Antigravity"), "got: {msg}");
    // The raw provider JSON must not leak into the friendly message.
    assert!(!msg.contains("\"error\""), "got: {msg}");
}

#[test]
fn friendly_error_401_mentions_api_key() {
    let msg = friendly_turn_error("LLM API error (HTTP 401): invalid api key");
    assert!(msg.contains("API key"), "got: {msg}");
    assert!(msg.contains("Settings"), "got: {msg}");
}

#[test]
fn friendly_error_404_mentions_model() {
    let msg = friendly_turn_error("LLM API error (HTTP 404): model does not exist");
    assert!(msg.contains("Model"), "got: {msg}");
}

#[test]
fn friendly_error_429_mentions_rate_limit() {
    let msg = friendly_turn_error("LLM API error (HTTP 429): rate limit exceeded");
    assert!(msg.contains("giới hạn tốc độ"), "got: {msg}");
}

#[test]
fn friendly_error_timeout() {
    let msg = friendly_turn_error("request timed out");
    assert!(msg.contains("timeout"), "got: {msg}");
}

#[test]
fn friendly_llm_auth_dead_names_provider_and_next_step() {
    use crate::harness::types::{LlmError, LlmErrorKind};
    let err = LlmError {
        kind: LlmErrorKind::AuthDead,
        status: Some(403),
        retry_after: None,
        quota_reset_at: None,
        provider: Some("gemini-oauth".to_string()),
        raw: "service has been disabled in this account".to_string(),
    };
    let msg = friendly_llm_turn_error("LLM call failed: service disabled", &err);
    assert!(msg.contains("gemini-oauth"), "got: {msg}");
    assert!(msg.contains("vô hiệu hoá"), "got: {msg}");
    assert!(msg.contains("Settings → Providers"), "got: {msg}");
}

#[test]
fn friendly_llm_quota_includes_reset_clock() {
    use crate::harness::types::{LlmError, LlmErrorKind};
    let reset = chrono::Utc::now().timestamp() + 3600;
    let err = LlmError {
        kind: LlmErrorKind::QuotaExhausted,
        status: Some(429),
        retry_after: None,
        quota_reset_at: Some(reset),
        provider: Some("antigravity".to_string()),
        raw: "quota exceeded".to_string(),
    };
    let msg = friendly_llm_turn_error("LLM call failed: quota exceeded", &err);
    assert!(msg.contains("hết quota"), "got: {msg}");
    assert!(msg.contains("Quota reset lúc"), "got: {msg}");
}

#[test]
fn friendly_llm_other_kinds_delegate_to_string_rules() {
    use crate::harness::types::{LlmError, LlmErrorKind};
    let err = LlmError {
        kind: LlmErrorKind::ModelNotFound,
        status: Some(404),
        retry_after: None,
        quota_reset_at: None,
        provider: Some("openai".to_string()),
        raw: "model does not exist".to_string(),
    };
    let msg = friendly_llm_turn_error("LLM API error (HTTP 404): model does not exist", &err);
    assert!(msg.contains("Model không tồn tại"), "got: {msg}");
}

#[test]
fn friendly_error_unknown_keeps_detail() {
    let msg = friendly_turn_error("something weird happened");
    assert!(msg.contains("something weird happened"), "got: {msg}");
}

#[test]
fn friendly_error_truncates_long_detail() {
    let long = "x".repeat(1000);
    let msg = friendly_turn_error(&long);
    assert!(msg.len() < 600, "too long: {}", msg.len());
}

// -- detached DM turns: disconnect + cancel (switch-session fix) --

/// Harness double for the detach tests: marks that it started,
/// reports one phase, waits `delay`, then answers with a canned
/// reply.
struct SlowReplyHarness {
    started: Arc<std::sync::atomic::AtomicBool>,
    delay: std::time::Duration,
    reply: String,
}

impl crate::server::Harness for SlowReplyHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(
        &self,
        req: TurnRequest,
    ) -> crate::server::BoxFuture<'_, Result<TurnResult, TurnError>> {
        let started = self.started.clone();
        let delay = self.delay;
        let reply = self.reply.clone();
        let progress = req.progress.clone();
        Box::pin(async move {
            started.store(true, std::sync::atomic::Ordering::SeqCst);
            if let Some(tx) = &progress {
                let _ = tx.send(crate::harness::TurnPhase::new("thinking"));
            }
            tokio::time::sleep(delay).await;
            Ok(TurnResult {
                reply,
                strategy: "react".to_string(),
                errors: serde_json::Map::new(),
            })
        })
    }
}

fn sse_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::ACCEPT,
        axum::http::HeaderValue::from_static("text/event-stream"),
    );
    headers
}

fn chat_body(session_id: &str, prompt: &str) -> serde_json::Map<String, Value> {
    let mut map = serde_json::Map::new();
    map.insert("prompt".to_string(), json!(prompt));
    map.insert("session_id".to_string(), json!(session_id));
    map
}

/// A DM turn must survive its SSE stream being dropped mid-turn
/// (webview teardown, network reset): the reply still lands in
/// the session history, exactly once. On the pre-fix tree the
/// turn future lived inside the stream, so dropping the stream
/// killed the turn and this test's persistence wait times out.
#[tokio::test]
async fn chat_sse_turn_survives_client_disconnect_and_persists_once() {
    use futures_util::StreamExt;
    let _home = TempHome::set().await;
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let state = test_state(Arc::new(SlowReplyHarness {
        started: started.clone(),
        delay: std::time::Duration::from_millis(400),
        reply: "reply that must survive".to_string(),
    }));
    let resp = chat(
        State(state.clone()),
        sse_headers(),
        JsonBody(chat_body("dm-disconnect-sse", "chào em")),
    )
    .await
    .unwrap();
    // Consume stream chunks until the turn has actually started,
    // then drop the whole response — the dead-client case.
    let mut stream = resp.into_body().into_data_stream();
    for _ in 0..40 {
        if started.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            stream.next(),
        )
        .await;
    }
    assert!(
        started.load(std::sync::atomic::Ordering::SeqCst),
        "turn must have started before the disconnect"
    );
    drop(stream);
    // The detached turn completes on its own and persists its
    // reply exactly once.
    let mut assistants: Vec<crate::server::state::SessionMessage> = Vec::new();
    for _ in 0..100 {
        assistants = state
            .storage
            .list_session_messages("dm-disconnect-sse")
            .into_iter()
            .filter(|m| m.role == "assistant")
            .collect();
        if !assistants.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(assistants.len(), 1, "assistant reply persisted exactly once");
    assert_eq!(assistants[0].content, "reply that must survive");
    // And the turn's pool slot is released once the task winds
    // down (the pool is the turn's admission state since P1).
    let mut released = false;
    for _ in 0..40 {
        if !state.pool.has_active("chat:dm-disconnect-sse") {
            released = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(released, "pool slot released after the detached turn");
}

/// Harness double whose turn runs until its cancel signal fires,
/// then ends as a stopped turn (empty reply + `cancelled` error)
/// — the real ReAct loop's stop behavior.
struct CancellableHarness {
    started: Arc<std::sync::atomic::AtomicBool>,
}

impl crate::server::Harness for CancellableHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(
        &self,
        _req: TurnRequest,
    ) -> crate::server::BoxFuture<'_, Result<TurnResult, TurnError>> {
        let started = self.started.clone();
        Box::pin(async move {
            started.store(true, std::sync::atomic::Ordering::SeqCst);
            let begin = std::time::Instant::now();
            loop {
                if crate::harness::cancel::is_cancelled() {
                    let mut errors = serde_json::Map::new();
                    errors.insert(
                        "cancelled".to_string(),
                        json!("user stopped"),
                    );
                    return Ok(TurnResult {
                        reply: String::new(),
                        strategy: "react".to_string(),
                        errors,
                    });
                }
                if begin.elapsed() > std::time::Duration::from_secs(10) {
                    return Ok(TurnResult {
                        reply: "never cancelled".to_string(),
                        strategy: "react".to_string(),
                        errors: serde_json::Map::new(),
                    });
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
    }
}

/// POST /api/turns/cancel must still stop a DM turn after the
/// detach refactor — crucially, even after the SSE stream that
/// started the turn has been dropped (the registration lives in
/// the turn task now, not in the stream). On the pre-fix tree
/// dropping the stream unregisters the signal, so the cancel
/// request below answers `false` and the test fails.
#[tokio::test]
async fn chat_sse_turn_stays_cancellable_after_client_disconnect() {
    use futures_util::StreamExt;
    let _home = TempHome::set().await;
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let state = test_state(Arc::new(CancellableHarness {
        started: started.clone(),
    }));
    let resp = chat(
        State(state.clone()),
        sse_headers(),
        JsonBody(chat_body("dm-cancel-sse", "viết dài giúp em")),
    )
    .await
    .unwrap();
    let mut stream = resp.into_body().into_data_stream();
    for _ in 0..40 {
        if started.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            stream.next(),
        )
        .await;
    }
    assert!(
        started.load(std::sync::atomic::Ordering::SeqCst),
        "turn must have started before the disconnect"
    );
    // The client goes away; the turn keeps running in its task.
    drop(stream);
    // The exact call the cancel route makes for a session_id
    // (since the TurnPool: fire every live signal of the
    // conversation — here exactly the one running turn).
    assert_eq!(
        crate::harness::cancel::request_cancel_all("chat:dm-cancel-sse"),
        1,
        "cancel must reach the detached turn after disconnect"
    );
    // The turn winds down promptly: its pool slot frees,
    // registration is gone, and the stopped-empty turn persists
    // no reply (the user message remains, exactly once). (The
    // pool is the turn's admission state since P1 — the old
    // TurnLocks probe is no longer the turn's barrier.)
    let mut released = false;
    for _ in 0..60 {
        if !state.pool.has_active("chat:dm-cancel-sse") {
            released = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(released, "cancelled turn must release its pool slot");
    assert_eq!(
        crate::harness::cancel::request_cancel_all("chat:dm-cancel-sse"),
        0,
        "registration removed after the cancelled turn"
    );
    let history = state.storage.list_session_messages("dm-cancel-sse");
    assert_eq!(
        history.iter().filter(|m| m.role == "user").count(),
        1,
        "user message persisted exactly once"
    );
    assert_eq!(
        history.iter().filter(|m| m.role == "assistant").count(),
        0,
        "stopped-empty turn persists no assistant reply"
    );
}

/// Bug A9: a Stop requested IMMEDIATELY at stream start — before
/// the spawned turn task has registered its cancel signal — must
/// still stop the turn. The cancel route finds the turn lock
/// already held by the handler and records a pending cancel,
/// which the task's registration consumes. On the pre-fix tree
/// the same call answered `{cancelled: false}` (no registration
/// existed yet) and the turn ran to its 10s timeout.
#[tokio::test]
async fn chat_cancel_requested_at_stream_start_is_honored() {
    let _home = TempHome::set().await;
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let state = test_state(Arc::new(CancellableHarness {
        started: started.clone(),
    }));
    let resp = chat(
        State(state.clone()),
        sse_headers(),
        JsonBody(chat_body("dm-cancel-start", "viết dài giúp em")),
    )
    .await
    .unwrap();
    // Do NOT wait for the turn to start: fire the exact cancel
    // route call the desktop Stop button makes, right now. The
    // handler already took the session's turn lock, so the route
    // must accept the cancel (live signal or pending) — never a
    // false "nothing was cancelled".
    let mut body = serde_json::Map::new();
    body.insert(
        "session_id".to_string(),
        Value::String("dm-cancel-start".to_string()),
    );
    let axum::Json(v) =
        crate::server::routes::bots::cancel_turn(State(state.clone()), JsonBody(body)).await;
    assert_eq!(
        v["cancelled"],
        json!(true),
        "cancel at stream start must be honored"
    );
    drop(resp);
    // The turn winds down promptly (it would otherwise run 10s):
    // its pool slot frees well inside that budget.
    let mut released = false;
    for _ in 0..60 {
        if !state.pool.has_active("chat:dm-cancel-start") {
            released = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(released, "turn cancelled at stream start must release its pool slot promptly");
    assert!(
        crate::harness::cancel::request_cancel_all("chat:dm-cancel-start") == 0,
        "registration removed after the cancelled turn"
    );
}

// -- parallel turns (TurnPool P1) --------------------------------

/// Harness double that answers with the marker token found in
/// its prompt, after a delay — so two parallel turns can prove
/// they ran at the same time and that each reply pairs with its
/// own question.
struct MarkerHarness {
    delay: std::time::Duration,
}

impl crate::server::Harness for MarkerHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(
        &self,
        req: TurnRequest,
    ) -> crate::server::BoxFuture<'_, Result<TurnResult, TurnError>> {
        let delay = self.delay;
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            // The turn's OWN question is the prompt's tail (the
            // history block prepended at snapshot time may name
            // the sibling's marker — parallel snapshots include
            // sibling user messages by design).
            let marker = ["PARONE", "PARTWO"]
                .iter()
                .find(|m| req.prompt.ends_with(**m))
                .copied()
                .unwrap_or("NONE");
            Ok(TurnResult {
                reply: format!("answer for {marker}"),
                strategy: "react".to_string(),
                errors: serde_json::Map::new(),
            })
        })
    }
}

/// Parallel-chat Drill A (route level): two messages sent while
/// the first turn is still running are BOTH answered — no 429 —
/// concurrently (elapsed « 2× one turn), each reply paired to
/// its own question by `turn_id`, with distinct turn_ids and
/// seqs 1+2, and the history holding both user messages in
/// arrival order.
#[tokio::test]
async fn chat_two_parallel_turns_both_answer_with_turn_identity() {
    let _home = TempHome::set().await;
    let state = test_state(Arc::new(MarkerHarness {
        delay: std::time::Duration::from_millis(300),
    }));
    let run = |prompt: &'static str| {
        let state = state.clone();
        tokio::spawn(async move {
            let resp = chat(
                State(state),
                HeaderMap::new(),
                JsonBody(chat_body("dm-parallel", prompt)),
            )
            .await
            .expect("chat must not 429 a parallel turn");
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        })
    };
    let begin = std::time::Instant::now();
    let h1 = run("question PARONE");
    let h2 = run("question PARTWO");
    let (b1, b2) = (h1.await.unwrap(), h2.await.unwrap());
    let elapsed = begin.elapsed();
    assert!(
        elapsed < std::time::Duration::from_millis(550),
        "two 300ms turns must overlap, took {elapsed:?}"
    );
    // Each reply answers its OWN question and carries its turn
    // identity; reply_to points at the same turn.
    assert_eq!(b1["reply"], json!("answer for PARONE"), "body: {b1}");
    assert_eq!(b2["reply"], json!("answer for PARTWO"), "body: {b2}");
    let (t1, t2) = (b1["turn_id"].as_str().unwrap(), b2["turn_id"].as_str().unwrap());
    assert_ne!(t1, t2, "each turn gets its own turn_id");
    assert_eq!(b1["reply_to"], json!(t1));
    assert_eq!(b2["reply_to"], json!(t2));
    let mut seqs = vec![b1["seq"].as_u64().unwrap(), b2["seq"].as_u64().unwrap()];
    seqs.sort_unstable();
    assert_eq!(seqs, vec![1, 2], "seqs are per-conversation arrival numbers");
    // History: both user messages in seq (arrival) order, both
    // replies persisted.
    let history = state.storage.list_session_messages("dm-parallel");
    let users: Vec<&str> = history
        .iter()
        .filter(|m| m.role == "user")
        .map(|m| m.content.as_str())
        .collect();
    assert_eq!(users.len(), 2, "history: {history:?}");
    let first_prompt = if b1["seq"] == json!(1) { "question PARONE" } else { "question PARTWO" };
    assert_eq!(users[0], first_prompt, "user messages stored in seq order");
    assert_eq!(
        history.iter().filter(|m| m.role == "assistant").count(),
        2,
        "both replies persisted"
    );
    // Pool drained after both turns.
    assert!(!state.pool.has_active("chat:dm-parallel"));
}

/// Parallel-chat Drill D (route level): `POST /api/turns/cancel`
/// with a `turn_id` — learned from the turn's first SSE status
/// event — stops that turn; an unknown turn_id cancels nothing.
#[tokio::test]
async fn chat_cancel_by_turn_id_stops_that_turn() {
    use futures_util::StreamExt;
    let _home = TempHome::set().await;
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let state = test_state(Arc::new(CancellableHarness {
        started: started.clone(),
    }));
    let resp = chat(
        State(state.clone()),
        sse_headers(),
        JsonBody(chat_body("dm-cancel-turn", "viết dài giúp em")),
    )
    .await
    .unwrap();
    // Read the stream until the first status event reveals the
    // turn_id, then drop the stream (turn keeps running).
    let mut stream = resp.into_body().into_data_stream();
    let mut buf = String::new();
    for _ in 0..60 {
        if buf.contains("turn_id") {
            break;
        }
        match tokio::time::timeout(std::time::Duration::from_millis(50), stream.next()).await {
            Ok(Some(Ok(bytes))) => buf.push_str(&String::from_utf8_lossy(&bytes)),
            _ => break,
        }
    }
    let turn_id = buf
        .split("\"turn_id\":\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("first status event carries turn_id")
        .to_string();
    assert_eq!(turn_id.len(), 36, "turn_id is a uuid: {turn_id}");
    drop(stream);
    // Unknown turn_id cancels nothing.
    let mut bogus = serde_json::Map::new();
    bogus.insert("turn_id".to_string(), json!("no-such-turn"));
    let axum::Json(v) =
        crate::server::routes::bots::cancel_turn(State(state.clone()), JsonBody(bogus)).await;
    assert_eq!(v["cancelled"], json!(false));
    // The real turn_id stops exactly this turn.
    let mut body = serde_json::Map::new();
    body.insert("turn_id".to_string(), json!(turn_id.clone()));
    let axum::Json(v) =
        crate::server::routes::bots::cancel_turn(State(state.clone()), JsonBody(body)).await;
    assert_eq!(v["cancelled"], json!(true), "cancel by turn_id must land");
    assert_eq!(v["turn_id"], json!(turn_id));
    // The pool drains promptly (the harness turn would otherwise
    // run 10s) and the stopped-empty turn persists no reply.
    let mut drained = false;
    for _ in 0..60 {
        if !state.pool.has_active("chat:dm-cancel-turn") {
            drained = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(drained, "cancelled turn must release its pool slot");
    let history = state.storage.list_session_messages("dm-cancel-turn");
    assert_eq!(
        history.iter().filter(|m| m.role == "assistant").count(),
        0,
        "stopped-empty turn persists no assistant reply"
    );
}
