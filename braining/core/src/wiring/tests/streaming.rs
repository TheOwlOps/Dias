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
