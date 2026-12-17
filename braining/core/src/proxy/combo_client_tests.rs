//! Tests for the live combo wiring (ComboClient): fallback order,
//! no-fallback errors, cooldown skipping, round-robin rotation,
//! zero-content fallthrough, and stream fallback rules.
//!
//! Fake member keys are unique per test because the cooldown map is
//! process-global.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::StreamExt;

use crate::providers::{
    ChatRequest, ChatResponse, EventStream, LlmClient, ProviderError, StreamEvent,
};

use super::combo::{Combo, ComboMember};
use super::combo_client::ComboClient;

enum FakeComplete {
    Ok(String),
    Empty,
    Err(u16, String),
}

enum FakeEvent {
    Token(String),
    Fail(u16, String),
}

enum FakeStream {
    Fail(u16, String),
    Events(Vec<FakeEvent>),
}

struct FakeClient {
    complete_script: Mutex<VecDeque<FakeComplete>>,
    stream_script: Mutex<VecDeque<FakeStream>>,
    complete_calls: AtomicUsize,
    stream_calls: AtomicUsize,
}

impl FakeClient {
    fn new(complete_script: Vec<FakeComplete>, stream_script: Vec<FakeStream>) -> Self {
        Self {
            complete_script: Mutex::new(complete_script.into()),
            stream_script: Mutex::new(stream_script.into()),
            complete_calls: AtomicUsize::new(0),
            stream_calls: AtomicUsize::new(0),
        }
    }
}

fn api_err(status: u16, msg: &str) -> ProviderError {
    ProviderError::Api {
        retry_after: None,
        status,
        message: msg.to_string(),
    }
}

#[async_trait::async_trait]
impl LlmClient for FakeClient {
    async fn complete(&self, _req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        self.complete_calls.fetch_add(1, Ordering::SeqCst);
        let next = self
            .complete_script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(FakeComplete::Ok("default".to_string()));
        match next {
            FakeComplete::Ok(text) => Ok(ChatResponse {
                content: text,
                ..Default::default()
            }),
            FakeComplete::Empty => Ok(ChatResponse::default()),
            FakeComplete::Err(status, msg) => Err(api_err(status, &msg)),
        }
    }

    async fn stream(&self, _req: &ChatRequest) -> Result<EventStream, ProviderError> {
        self.stream_calls.fetch_add(1, Ordering::SeqCst);
        let next = self
            .stream_script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(FakeStream::Events(vec![FakeEvent::Token("s".to_string())]));
        match next {
            FakeStream::Fail(status, msg) => Err(api_err(status, &msg)),
            FakeStream::Events(events) => {
                let items: Vec<Result<String, ProviderError>> = events
                    .into_iter()
                    .map(|e| match e {
                        FakeEvent::Token(t) => {
                            Ok(StreamEvent::Token { text: t }.to_json_string())
                        }
                        FakeEvent::Fail(status, msg) => Err(api_err(status, &msg)),
                    })
                    .collect();
                Ok(Box::pin(futures_util::stream::iter(items)))
            }
        }
    }

    fn provider_id(&self) -> &'static str {
        "fake"
    }

    fn default_model(&self) -> &str {
        "fake-model"
    }
}

fn member(provider: &str, model: &str) -> ComboMember {
    ComboMember::new(provider, model)
}

fn combo_client(
    name: &str,
    strategy: &str,
    members: Vec<(ComboMember, Arc<FakeClient>)>,
) -> ComboClient {
    let combo = Combo {
        name: name.to_string(),
        members: members.iter().map(|(m, _)| m.clone()).collect(),
        strategy: strategy.to_string(),
    };
    let members = members
        .into_iter()
        .map(|(m, c)| (m, c as Arc<dyn LlmClient>))
        .collect();
    ComboClient::new(combo, members)
}

fn req() -> ChatRequest {
    ChatRequest::new("whatever", vec![])
}

#[tokio::test]
async fn complete_falls_back_on_rate_limit() {
    let m1 = Arc::new(FakeClient::new(
        vec![FakeComplete::Err(429, "rate limit".into())],
        vec![],
    ));
    let m2 = Arc::new(FakeClient::new(
        vec![FakeComplete::Ok("from-m2".into())],
        vec![],
    ));
    let client = combo_client(
        "t-fallback-429",
        "fallback",
        vec![
            (member("fb429a", "m1"), m1.clone()),
            (member("fb429b", "m2"), m2.clone()),
        ],
    );
    let resp = client.complete(&req()).await.expect("should fall back");
    assert_eq!(resp.content, "from-m2");
    assert_eq!(m1.complete_calls.load(Ordering::SeqCst), 1);
    assert_eq!(m2.complete_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn complete_does_not_fall_back_on_bad_request() {
    let m1 = Arc::new(FakeClient::new(
        vec![FakeComplete::Err(400, "invalid parameter".into())],
        vec![],
    ));
    let m2 = Arc::new(FakeClient::new(
        vec![FakeComplete::Ok("from-m2".into())],
        vec![],
    ));
    let client = combo_client(
        "t-nofallback-400",
        "fallback",
        vec![
            (member("nf400a", "m1"), m1.clone()),
            (member("nf400b", "m2"), m2.clone()),
        ],
    );
    let err = client.complete(&req()).await.expect_err("400 must surface");
    assert!(matches!(err, ProviderError::Api { status: 400, .. }));
    assert_eq!(m2.complete_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cooled_member_is_skipped_on_later_calls() {
    // m1 returns 401 (long cooldown), m2 serves. The next call must
    // skip m1 entirely.
    let m1 = Arc::new(FakeClient::new(
        vec![
            FakeComplete::Err(401, "invalid key".into()),
            FakeComplete::Ok("m1-again".into()),
        ],
        vec![],
    ));
    let m2 = Arc::new(FakeClient::new(
        vec![
            FakeComplete::Ok("m2-first".into()),
            FakeComplete::Ok("m2-second".into()),
        ],
        vec![],
    ));
    let client = combo_client(
        "t-cooldown",
        "fallback",
        vec![
            (member("cd401a", "m1"), m1.clone()),
            (member("cd401b", "m2"), m2.clone()),
        ],
    );
    let r1 = client.complete(&req()).await.expect("first call");
    assert_eq!(r1.content, "m2-first");
    let r2 = client.complete(&req()).await.expect("second call");
    assert_eq!(r2.content, "m2-second");
    assert_eq!(
        m1.complete_calls.load(Ordering::SeqCst),
        1,
        "cooled member must be skipped"
    );
}

#[tokio::test]
async fn zero_content_falls_through_to_next_member() {
    let m1 = Arc::new(FakeClient::new(vec![FakeComplete::Empty], vec![]));
    let m2 = Arc::new(FakeClient::new(
        vec![FakeComplete::Ok("real".into())],
        vec![],
    ));
    let client = combo_client(
        "t-zero",
        "fallback",
        vec![
            (member("zc0a", "m1"), m1.clone()),
            (member("zc0b", "m2"), m2.clone()),
        ],
    );
    let resp = client.complete(&req()).await.expect("zero content falls back");
    assert_eq!(resp.content, "real");
}

#[tokio::test]
async fn round_robin_rotates_the_starting_member() {
    let m1 = Arc::new(FakeClient::new(
        vec![FakeComplete::Ok("from-m1".into()), FakeComplete::Ok("from-m1".into())],
        vec![],
    ));
    let m2 = Arc::new(FakeClient::new(
        vec![FakeComplete::Ok("from-m2".into())],
        vec![],
    ));
    let client = combo_client(
        "t-round-robin-unique",
        "round_robin",
        vec![
            (member("rr0a", "m1"), m1.clone()),
            (member("rr0b", "m2"), m2.clone()),
        ],
    );
    let r1 = client.complete(&req()).await.unwrap();
    let r2 = client.complete(&req()).await.unwrap();
    assert_eq!(r1.content, "from-m1");
    assert_eq!(r2.content, "from-m2");
}

#[tokio::test]
async fn stream_falls_back_before_any_token() {
    let m1 = Arc::new(FakeClient::new(
        vec![],
        vec![FakeStream::Fail(503, "upstream down".into())],
    ));
    let m2 = Arc::new(FakeClient::new(
        vec![],
        vec![FakeStream::Events(vec![FakeEvent::Token("hi".into())])],
    ));
    let client = combo_client(
        "t-stream-fallback",
        "fallback",
        vec![
            (member("sf503a", "m1"), m1.clone()),
            (member("sf503b", "m2"), m2.clone()),
        ],
    );
    let mut stream = client.stream(&req()).await.expect("stream opens");
    let first = stream.next().await.expect("one event").expect("ok event");
    assert!(first.contains("hi"));
    assert_eq!(m2.stream_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn stream_error_after_token_does_not_fall_back() {
    let m1 = Arc::new(FakeClient::new(
        vec![],
        vec![FakeStream::Events(vec![
            FakeEvent::Token("partial".into()),
            FakeEvent::Fail(500, "mid-stream dias".into()),
        ])],
    ));
    let m2 = Arc::new(FakeClient::new(
        vec![],
        vec![FakeStream::Events(vec![FakeEvent::Token("m2".into())])],
    ));
    let client = combo_client(
        "t-stream-mid-error",
        "fallback",
        vec![
            (member("sme500a", "m1"), m1.clone()),
            (member("sme500b", "m2"), m2.clone()),
        ],
    );
    let mut stream = client.stream(&req()).await.expect("stream opens");
    let first = stream.next().await.unwrap().expect("token ok");
    assert!(first.contains("partial"));
    let second = stream.next().await.unwrap();
    assert!(second.is_err(), "mid-stream error must surface");
    assert_eq!(
        m2.stream_calls.load(Ordering::SeqCst),
        0,
        "no fallback after tokens were emitted"
    );
}
