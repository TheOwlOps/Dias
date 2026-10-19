use super::*;

struct TestHome {
    _lock: tokio::sync::MutexGuard<'static, ()>,
    _dir: tempfile::TempDir,
    old: Option<String>,
    old_client_id: Option<String>,
    old_client_secret: Option<String>,
}

impl TestHome {
    async fn new() -> Self {
        let lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let old = std::env::var("BOOM_HOME").ok();
        std::env::set_var("BOOM_HOME", dir.path());
        let old_client_id = std::env::var("BOOM_CANVA_CLIENT_ID").ok();
        let old_client_secret = std::env::var("BOOM_CANVA_CLIENT_SECRET").ok();
        std::env::set_var("BOOM_CANVA_CLIENT_ID", "test-client-id");
        std::env::set_var("BOOM_CANVA_CLIENT_SECRET", "test-client-secret");
        Self {
            _lock: lock,
            _dir: dir,
            old,
            old_client_id,
            old_client_secret,
        }
    }
}

impl Drop for TestHome {
    fn drop(&mut self) {
        match self.old.take() {
            Some(v) => std::env::set_var("BOOM_HOME", v),
            None => std::env::remove_var("BOOM_HOME"),
        }
        match self.old_client_id.take() {
            Some(v) => std::env::set_var("BOOM_CANVA_CLIENT_ID", v),
            None => std::env::remove_var("BOOM_CANVA_CLIENT_ID"),
        }
        match self.old_client_secret.take() {
            Some(v) => std::env::set_var("BOOM_CANVA_CLIENT_SECRET", v),
            None => std::env::remove_var("BOOM_CANVA_CLIENT_SECRET"),
        }
    }
}

/// Raw-TCP mock serving a sequence of canned responses, capturing raw
/// requests. `seq[i]` is the response for the i-th request.
async fn mock_seq(
    seq: Vec<(u16, &'static str)>,
) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock server");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut requests = Vec::new();
        for (status, body) in seq {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut req: Vec<u8> = Vec::new();
            let mut buf = vec![0u8; 8192];
            let mut content_len = 0usize;
            let mut header_done = false;
            loop {
                let n = sock.read(&mut buf).await.expect("read");
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                if !header_done {
                    if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_done = true;
                        let head = String::from_utf8_lossy(&req[..pos + 4]);
                        content_len = head
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.trim()
                                    .eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        let body_start = pos + 4;
                        if req.len() - body_start >= content_len {
                            break;
                        }
                    }
                } else {
                    let body_start = req
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                        .map(|p| p + 4)
                        .unwrap_or(req.len());
                    if req.len() - body_start >= content_len {
                        break;
                    }
                }
            }
            requests.push(String::from_utf8_lossy(&req).into_owned());
            let reason = match status {
                200 => "OK",
                400 => "Bad Request",
                401 => "Unauthorized",
                403 => "Forbidden",
                404 => "Not Found",
                _ => "Error",
            };
            let resp = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.expect("write");
        }
        requests
    });
    (format!("http://{addr}"), handle)
}

async fn save_test_token() -> TestHome {
    let home = TestHome::new().await;
    save_token(
        CONNECTOR_ID,
        &ConnectorToken {
            access_token: "canva-access-1".to_string(),
            refresh_token: Some("canva-refresh-1".to_string()),
            expires_at: Some(now_secs() + 3600),
            extra: serde_json::json!({}),
        },
    )
    .unwrap();
    home
}

const TOKEN_FIXTURE: &str = r#"{"access_token":"canva-access-2","token_type":"Bearer",
    "expires_in":3600,"refresh_token":"canva-refresh-2"}"#;

const DESIGNS_FIXTURE: &str = r#"{"items":[
  {"id":"DAGAbc123","title":"Pitch Deck","created_at":1760000000,"updated_at":1760000100,
   "thumbnail":{"width":100,"height":60,"url":"https://thumb.example/t.png"},
   "urls":{"edit_url":"https://www.canva.com/api/design/AAA/edit",
           "view_url":"https://www.canva.com/api/design/AAA/view"}}
],"continuation":"next-page"}"#;

const DESIGN_FIXTURE: &str = r#"{"id":"DAGNew1","title":"My Design","created_at":1760000200,
  "updated_at":1760000200,
  "urls":{"edit_url":"https://www.canva.com/api/design/BBB/edit",
          "view_url":"https://www.canva.com/api/design/BBB/view"}}"#;

#[test]
fn connector_identity() {
    let c = CanvaConnector::new();
    assert_eq!(c.id(), "canva");
    assert_eq!(c.name(), "Canva");
    assert_eq!(c.auth_kind(), "oauth2");
    assert!(!c.description().is_empty());
}

#[test]
fn pkce_helpers() {
    let v1 = generate_verifier();
    let v2 = generate_verifier();
    assert_ne!(v1, v2, "verifiers must be unique");
    assert!((43..=128).contains(&v1.len()), "len = {}", v1.len());
    let ch = code_challenge(&v1);
    assert_eq!(ch.len(), 43, "SHA256 base64url without padding is 43 chars");
    assert_eq!(ch, code_challenge(&v1), "challenge is deterministic");
    // RFC 7636 Appendix B example.
    assert_eq!(
        code_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

#[test]
fn auth_url_shape() {
    let url = build_auth_url("cid", "st", "chal");
    assert!(url.starts_with("https://www.canva.com/api/oauth/authorize?"));
    for part in [
        "response_type=code",
        "client_id=cid",
        "redirect_uri=",
        "scope=",
        "state=st",
        "code_challenge=chal",
        "code_challenge_method=S256",
    ] {
        assert!(url.contains(part), "missing {part} in {url}");
    }
    assert!(url.contains("design%3Acontent%3Aread") || url.contains("design:content:read"));
}

#[tokio::test]
async fn connect_url_stores_verifier_and_points_at_canva() {
    let _home = TestHome::new().await;
    let c = CanvaConnector::new();
    let url = c.connect_url().unwrap();
    assert!(url.starts_with("https://www.canva.com/api/oauth/authorize?"));
    assert!(url.contains("client_id=test-client-id"));
    assert!(!url.contains("test-client-secret"), "secret leaked in URL: {url}");
    let verifier = load_extra(CONNECTOR_ID, "pkce_verifier").expect("verifier stored");
    assert!((43..=128).contains(&verifier.len()));
    assert!(url.contains(&format!("code_challenge={}", code_challenge(&verifier))));
}

#[tokio::test]
async fn connect_url_fails_clearly_without_client_config() {
    let _home = TestHome::new().await;
    std::env::remove_var("BOOM_CANVA_CLIENT_ID");
    std::env::remove_var("BOOM_CANVA_CLIENT_SECRET");
    let c = CanvaConnector::new();
    let err = c.connect_url().unwrap_err();
    assert!(err.contains("BOOM_CANVA_CLIENT_ID"), "got: {err}");
    assert!(err.contains("BOOM_CANVA_CLIENT_SECRET"), "got: {err}");
}

#[test]
fn schemas_are_valid() {
    let mut reg = ToolRegistry::default();
    CanvaConnector::new().register_tools(&mut reg);
    for name in ["canva_designs", "canva_create", "canva_export"] {
        let tool = reg.get(name).unwrap_or_else(|| panic!("tool '{name}' missing"));
        assert!(!tool.description().is_empty());
        let schema = tool.schema();
        let obj = schema.as_object().expect("schema is object");
        assert_eq!(obj.get("type").and_then(|t| t.as_str()), Some("object"));
        let props = obj
            .get("properties")
            .and_then(|p| p.as_object())
            .expect("schema has properties");
        assert!(!props.is_empty());
        for req in obj
            .get("required")
            .and_then(|r| r.as_array())
            .cloned()
            .unwrap_or_default()
        {
            let key = req.as_str().expect("required entry is string");
            assert!(props.contains_key(key), "required '{key}' missing in {name}");
        }
    }
    assert_eq!(reg.tools_in_toolset("canva").len(), 3);
}

#[tokio::test]
async fn token_roundtrip_and_0600() {
    let _home = TestHome::new().await;
    assert!(!CanvaConnector::new().is_connected());
    let tok = ConnectorToken {
        access_token: "a".to_string(),
        refresh_token: Some("r".to_string()),
        expires_at: Some(now_secs() + 3600),
        extra: serde_json::json!({}),
    };
    save_token(CONNECTOR_ID, &tok).unwrap();
    assert!(CanvaConnector::new().is_connected());
    let loaded = load_token(CONNECTOR_ID).unwrap();
    assert_eq!(loaded.access_token, "a");
    assert_eq!(loaded.refresh_token.as_deref(), Some("r"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(super::super::token_path(CONNECTOR_ID))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "token file mode = {mode:o}");
    }
    // Expired tokens are not "connected".
    let mut expired = tok.clone();
    expired.expires_at = Some(1);
    save_token(CONNECTOR_ID, &expired).unwrap();
    assert!(!CanvaConnector::new().is_connected());
    delete_token(CONNECTOR_ID).unwrap();
    assert!(!CanvaConnector::new().is_connected());
    delete_token(CONNECTOR_ID).unwrap(); // idempotent
}

#[tokio::test]
async fn exchange_code_ok_stores_tokens() {
    let _home = TestHome::new().await;
    let (token_base, handle) = mock_seq(vec![(200, TOKEN_FIXTURE)]).await;
    save_extra(CONNECTOR_ID, "pkce_verifier", "test-verifier-123").unwrap();
    let mut c = CanvaConnector::with_endpoints(
        "http://127.0.0.1:9",
        &format!("{token_base}/oauth/token"),
    );
    c.exchange_code("auth-code-xyz").await.unwrap();
    assert!(c.is_connected());
    let tok = load_token(CONNECTOR_ID).unwrap();
    assert_eq!(tok.access_token, "canva-access-2");
    assert_eq!(tok.refresh_token.as_deref(), Some("canva-refresh-2"));
    assert!(tok.expires_at.unwrap() > now_secs() + 3500);

    let raw = &handle.await.unwrap()[0];
    assert!(raw.contains("POST /oauth/token "), "request: {raw}");
    assert!(raw.contains("grant_type=authorization_code"), "body: {raw}");
    assert!(raw.contains("code_verifier=test-verifier-123"), "body: {raw}");
    assert!(raw.contains("code=auth-code-xyz"), "code missing: {raw}");

    let dbg = format!("{:?}", c);
    assert!(!dbg.contains("canva-access-2"), "token leaked: {dbg}");
    assert!(dbg.contains("<redacted>"));
}

#[tokio::test]
async fn exchange_code_rejects_bad_code_without_saving() {
    let _home = TestHome::new().await;
    let (token_base, _h) = mock_seq(vec![(
        400,
        r#"{"error":"invalid_grant","error_description":"bad code"}"#,
    )])
    .await;
    save_extra(CONNECTOR_ID, "pkce_verifier", "v").unwrap();
    let mut c = CanvaConnector::with_endpoints(
        "http://127.0.0.1:9",
        &format!("{token_base}/oauth/token"),
    );
    let err = c.exchange_code("bad-code").await.unwrap_err();
    assert!(err.contains("400"), "got: {err}");
    assert!(err.contains("bad code"), "got: {err}");
    assert!(!err.contains("test-client-secret"), "secret leaked: {err}");
    assert!(!c.is_connected());
}

#[tokio::test]
async fn exchange_code_needs_verifier() {
    let _home = TestHome::new().await;
    let mut c = CanvaConnector::new();
    let err = c.exchange_code("some-code").await.unwrap_err();
    assert!(err.contains("verifier"), "got: {err}");
}

#[tokio::test]
async fn proactive_refresh_before_expiry() {
    let _home = TestHome::new().await;
    // Token expiring in 60s (< 300s skew) must be refreshed before use.
    let (token_base, _h) = mock_seq(vec![(200, TOKEN_FIXTURE)]).await;
    save_token(
        CONNECTOR_ID,
        &ConnectorToken {
            access_token: "old-access".to_string(),
            refresh_token: Some("old-refresh".to_string()),
            expires_at: Some(now_secs() + 60),
            extra: serde_json::json!({}),
        },
    )
    .unwrap();
    let (api_base, api_h) = mock_seq(vec![(200, DESIGNS_FIXTURE)]).await;
    let c = CanvaConnector::with_endpoints(&api_base, &format!("{token_base}/oauth/token"));
    let tool = DesignsTool::new(c);
    let out = tool.execute(serde_json::json!({})).await.unwrap();
    assert_eq!(out["count"], 1);
    // The API call used the refreshed token.
    let raw = &api_h.await.unwrap()[0];
    assert!(
        raw.to_lowercase().contains("authorization: bearer canva-access-2"),
        "auth: {raw}"
    );
    // And the refreshed token was persisted.
    assert_eq!(
        load_token(CONNECTOR_ID).unwrap().access_token,
        "canva-access-2"
    );
}

#[tokio::test]
async fn reactive_refresh_on_401() {
    let _home = save_test_token().await;
    let (token_base, _h) = mock_seq(vec![(200, TOKEN_FIXTURE)]).await;
    // First API call 401s, retry with the refreshed token succeeds.
    let (api_base, api_h) =
        mock_seq(vec![(401, r#"{"error":{"message":"expired"}}"#), (200, DESIGNS_FIXTURE)])
            .await;
    let c = CanvaConnector::with_endpoints(&api_base, &format!("{token_base}/oauth/token"));
    let tool = DesignsTool::new(c);
    let out = tool.execute(serde_json::json!({})).await.unwrap();
    assert_eq!(out["count"], 1);
    let raws = api_h.await.unwrap();
    assert_eq!(raws.len(), 2);
    assert!(
        raws[1].to_lowercase().contains("authorization: bearer canva-access-2"),
        "retry auth: {}",
        raws[1]
    );
}

#[tokio::test]
async fn not_connected_is_honest() {
    let _home = TestHome::new().await;
    let tool = DesignsTool::new(CanvaConnector::new());
    let err = tool.execute(serde_json::json!({})).await.unwrap_err();
    assert!(err.to_string().contains("not connected"), "got: {err}");
}

#[tokio::test]
async fn designs_lists_and_summarizes() {
    let _home = save_test_token().await;
    let (api_base, handle) = mock_seq(vec![(200, DESIGNS_FIXTURE)]).await;
    let c = CanvaConnector::with_endpoints(&api_base, "http://127.0.0.1:9");
    let tool = DesignsTool::new(c);
    let out = tool
        .execute(serde_json::json!({"continuation": "tok-1"}))
        .await
        .unwrap();
    assert_eq!(out["count"], 1);
    let d = &out["designs"][0];
    assert_eq!(d["id"], "DAGAbc123");
    assert_eq!(d["title"], "Pitch Deck");
    assert!(d["created_at"].as_str().unwrap().starts_with("2025-"));
    assert_eq!(
        d["edit_url"],
        "https://www.canva.com/api/design/AAA/edit"
    );
    assert_eq!(out["continuation"], "next-page");
    let raw = &handle.await.unwrap()[0];
    assert!(raw.contains("GET /designs?continuation=tok-1 "), "request: {raw}");
}

#[tokio::test]
async fn create_preset_posts_design_type() {
    let _home = save_test_token().await;
    let (api_base, handle) = mock_seq(vec![(200, DESIGN_FIXTURE)]).await;
    let c = CanvaConnector::with_endpoints(&api_base, "http://127.0.0.1:9");
    let tool = CreateTool::new(c);
    let out = tool
        .execute(serde_json::json!({"title": "My Design", "preset": "Doc"}))
        .await
        .unwrap();
    assert_eq!(out["design"]["id"], "DAGNew1");
    assert_eq!(out["design"]["title"], "My Design");
    let raw = &handle.await.unwrap()[0];
    assert!(raw.contains("POST /designs "), "request: {raw}");
    assert!(raw.contains(r#""type":"preset""#), "body: {raw}");
    assert!(raw.contains(r#""name":"Doc""#), "body: {raw}");
}

#[tokio::test]
async fn create_custom_validates_dimensions() {
    let _home = save_test_token().await;
    let c = CanvaConnector::with_endpoints("http://127.0.0.1:9", "http://127.0.0.1:9");
    let tool = CreateTool::new(c);
    let err = tool
        .execute(serde_json::json!({"title": "X", "kind": "custom"}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");
    let err = tool
        .execute(serde_json::json!({"title": "X", "kind": "nope"}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");
    let err = tool
        .execute(serde_json::json!({"title": "X", "kind": "template"}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("template_id"), "got: {err}");
}

#[tokio::test]
async fn create_from_template_runs_autofill_flow() {
    let _home = save_test_token().await;
    let autofill_done = r#"{"id":"job-1","status":"success",
        "result":{"designs":[{"id":"DAGFromTpl"}]}}"#;
    let (api_base, handle) = mock_seq(vec![
        (200, r#"{"id":"job-1","status":"in_progress"}"#),
        (200, autofill_done),
        (200, DESIGN_FIXTURE),
    ])
    .await;
    let c = CanvaConnector::with_endpoints(&api_base, "http://127.0.0.1:9");
    let tool = CreateTool::new(c);
    let out = tool
        .execute(serde_json::json!({
            "title": "Flyer",
            "kind": "template",
            "template_id": "tpl-1",
            "template_data": "{\"name\":\"Sale\"}",
        }))
        .await
        .unwrap();
    assert_eq!(out["design"]["id"], "DAGNew1");
    let raws = handle.await.unwrap();
    assert_eq!(raws.len(), 3);
    assert!(raws[0].contains("POST /autofills "), "req0: {}", raws[0]);
    assert!(raws[0].contains("brand_template_id"), "req0: {}", raws[0]);
    assert!(raws[1].contains("GET /autofills/job-1 "), "req1: {}", raws[1]);
    assert!(raws[2].contains("GET /designs/DAGFromTpl "), "req2: {}", raws[2]);
}

#[tokio::test]
async fn export_polls_until_success() {
    let _home = save_test_token().await;
    let (api_base, handle) = mock_seq(vec![
        (200, r#"{"id":"exp-1","status":"in_progress"}"#),
        (200, r#"{"id":"exp-1","status":"in_progress"}"#),
        (
            200,
            r#"{"id":"exp-1","status":"success","urls":["https://export.example/a.pdf"]}"#,
        ),
    ])
    .await;
    let c = CanvaConnector::with_endpoints(&api_base, "http://127.0.0.1:9");
    let tool = ExportTool::new(c);
    let out = tool
        .execute(serde_json::json!({"design_id": "DAGAbc123", "format": "pdf"}))
        .await
        .unwrap();
    assert_eq!(out["design_id"], "DAGAbc123");
    assert_eq!(out["format"], "pdf");
    assert_eq!(out["export_id"], "exp-1");
    assert_eq!(out["urls"], serde_json::json!(["https://export.example/a.pdf"]));
    let raws = handle.await.unwrap();
    assert_eq!(raws.len(), 3);
    assert!(raws[0].contains("POST /exports "), "req0: {}", raws[0]);
    assert!(raws[0].contains(r#""format":"pdf""#), "req0: {}", raws[0]);
}

#[tokio::test]
async fn export_validates_args() {
    let _home = save_test_token().await;
    let c = CanvaConnector::with_endpoints("http://127.0.0.1:9", "http://127.0.0.1:9");
    let tool = ExportTool::new(c);
    let err = tool
        .execute(serde_json::json!({"design_id": "DAGAbc123", "format": "exe"}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");
    let err = tool
        .execute(serde_json::json!({"design_id": "../x", "format": "pdf"}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");
}

#[tokio::test]
async fn failed_job_is_a_clear_error() {
    let _home = save_test_token().await;
    let (api_base, _h) = mock_seq(vec![
        (200, r#"{"id":"exp-9","status":"in_progress"}"#),
        (
            200,
            r#"{"id":"exp-9","status":"failed","error":{"message":"render exploded"}}"#,
        ),
    ])
    .await;
    let c = CanvaConnector::with_endpoints(&api_base, "http://127.0.0.1:9");
    let tool = ExportTool::new(c);
    let err = tool
        .execute(serde_json::json!({"design_id": "DAGAbc123", "format": "pdf"}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("render exploded"), "got: {err}");
}

#[test]
fn pure_helpers() {
    let designs: Value = serde_json::from_str(DESIGNS_FIXTURE).unwrap();
    let s = summarize_design(&designs["items"][0]);
    assert_eq!(s["thumbnail_url"], "https://thumb.example/t.png");
    assert!(s["updated_at"].as_str().unwrap().starts_with("2025-"));

    let body = build_create_body("T", "preset", "Doc", 0, 0).unwrap();
    assert_eq!(body["design_type"]["name"], "Doc");
    let body = build_create_body("T", "custom", "", 1080, 1080).unwrap();
    assert_eq!(body["design_type"]["width"], 1080);
    assert!(build_create_body("T", "custom", "", 0, 0).is_err());
    assert!(build_create_body("T", "bogus", "", 0, 0).is_err());

    assert_eq!(validate_design_id("DAGAbc-123_x").unwrap(), "DAGAbc-123_x");
    assert!(validate_design_id("../x").is_err());
    assert!(validate_design_id("").is_err());

    // Token-response parsing keeps an old refresh token when omitted.
    let old = ConnectorToken {
        access_token: "o".to_string(),
        refresh_token: Some("old-rt".to_string()),
        expires_at: None,
        extra: serde_json::json!({}),
    };
    let tok = parse_token_response(
        &serde_json::json!({"access_token": "n", "expires_in": 100}),
        Some(&old),
    )
    .unwrap();
    assert_eq!(tok.refresh_token.as_deref(), Some("old-rt"));
    assert!(tok.expires_at.unwrap() > now_secs());
    assert!(parse_token_response(&serde_json::json!({}), None).is_err());

    // 401 maps to a reconnect message without secrets.
    let resp = ApiResp {
        status: 401,
        body: serde_json::json!({"error": {"message": "bad"}}),
    };
    let msg = check_status(&resp, "x").unwrap_err().to_string();
    assert!(msg.contains("reconnect"), "got: {msg}");
}