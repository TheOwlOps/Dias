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
        let old = std::env::var("DIAS_HOME").ok();
        std::env::set_var("DIAS_HOME", dir.path());
        let old_client_id = std::env::var("DIAS_HEALTH_CLIENT_ID").ok();
        let old_client_secret = std::env::var("DIAS_HEALTH_CLIENT_SECRET").ok();
        std::env::set_var("DIAS_HEALTH_CLIENT_ID", "test-google-id");
        std::env::set_var("DIAS_HEALTH_CLIENT_SECRET", "test-google-secret");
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
            Some(v) => std::env::set_var("DIAS_HOME", v),
            None => std::env::remove_var("DIAS_HOME"),
        }
        match self.old_client_id.take() {
            Some(v) => std::env::set_var("DIAS_HEALTH_CLIENT_ID", v),
            None => std::env::remove_var("DIAS_HEALTH_CLIENT_ID"),
        }
        match self.old_client_secret.take() {
            Some(v) => std::env::set_var("DIAS_HEALTH_CLIENT_SECRET", v),
            None => std::env::remove_var("DIAS_HEALTH_CLIENT_SECRET"),
        }
    }
}

/// Raw-TCP mock serving a sequence of canned responses, capturing raw
/// requests.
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
            loop {
                let n = sock.read(&mut buf).await.expect("read");
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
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
                    if req.len() - (pos + 4) >= content_len {
                        break;
                    }
                }
            }
            let _ = content_len;
            requests.push(String::from_utf8_lossy(&req).into_owned());
            let reason = match status {
                200 => "OK",
                400 => "Bad Request",
                401 => "Unauthorized",
                403 => "Forbidden",
                404 => "Not Found",
                410 => "Gone",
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
            access_token: "fit-access-1".to_string(),
            refresh_token: Some("fit-refresh-1".to_string()),
            expires_at: Some(now_secs() + 3600),
            extra: serde_json::json!({}),
        },
    )
    .unwrap();
    home
}

const TOKEN_FIXTURE: &str = r#"{"access_token":"fit-access-2","token_type":"Bearer",
    "expires_in":3600,"refresh_token":"fit-refresh-2"}"#;

const AGG_STEPS_FIXTURE: &str = r#"{"bucket":[{"startTimeMillis":"1760000000000",
  "endTimeMillis":"1760086400000","dataset":[
  {"dataSourceId":"derived:com.google.step_count.delta:com.google.android.gms:estimated_steps",
   "point":[{"startTimeNanos":"1760000000000000000","endTimeNanos":"1760086400000000000",
             "dataTypeName":"com.google.step_count.delta","value":[{"intVal":8432}]}]},
  {"dataSourceId":"derived:com.google.heart_rate.bpm:com.google.android.gms:resting",
   "point":[{"startTimeNanos":"1760000000000000000","endTimeNanos":"1760086400000000000",
             "dataTypeName":"com.google.heart_rate.bpm",
             "value":[{"fpVal":72.5},{"fpVal":121.0},{"fpVal":58.0}]}]}
]}]}"#;

const AGG_SLEEP_FIXTURE: &str = r#"{"bucket":[{"startTimeMillis":"1760000000000",
  "endTimeMillis":"1760086400000","dataset":[
  {"dataSourceId":"derived:com.google.sleep.segment:com.google.android.gms:merged",
   "point":[
    {"startTimeNanos":"1760030000000000000","endTimeNanos":"1760033600000000000",
     "dataTypeName":"com.google.sleep.segment","value":[{"intVal":4}]},
    {"startTimeNanos":"1760033600000000000","endTimeNanos":"1760040800000000000",
     "dataTypeName":"com.google.sleep.segment","value":[{"intVal":5}]}
  ]}
]}]}"#;

const SESSIONS_FIXTURE: &str = r#"{"session":[
  {"id":"s1","name":"Morning Run","activityType":8,
   "startTimeMillis":"1760000000000","endTimeMillis":"1760002400000"},
  {"id":"s2","name":"Evening Walk","activityType":7,
   "startTimeMillis":"1760040000000","endTimeMillis":"1760041800000"}
]}"#;

#[test]
fn connector_identity() {
    let c = HealthConnector::new();
    assert_eq!(c.id(), "health");
    assert_eq!(c.name(), "Health");
    assert_eq!(c.auth_kind(), "oauth2");
    assert!(c.description().contains("deprecated"), "got: {}", c.description());
}

#[test]
fn auth_url_shape() {
    let url = build_auth_url("cid", "st");
    assert!(url.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"));
    for part in [
        "client_id=cid",
        "redirect_uri=",
        "response_type=code",
        "scope=",
        "access_type=offline",
        "state=st",
    ] {
        assert!(url.contains(part), "missing {part} in {url}");
    }
    assert!(url.contains("fitness.activity.read"));
}

#[tokio::test]
async fn connect_url_needs_client_config() {
    let _home = TestHome::new().await;
    let url = HealthConnector::new().connect_url().unwrap();
    assert!(url.contains("client_id=test-google-id"));
    assert!(!url.contains("test-google-secret"), "secret leaked: {url}");

    std::env::remove_var("DIAS_HEALTH_CLIENT_ID");
    // Also clear the shared Google pair: other test modules may set
    // DIAS_GOOGLE_CLIENT_ID without holding TEST_ENV_LOCK.
    std::env::remove_var("DIAS_GOOGLE_CLIENT_ID");
    std::env::remove_var("DIAS_GOOGLE_CLIENT_SECRET");
    let err = HealthConnector::new().connect_url().unwrap_err();
    assert!(err.contains("DIAS_HEALTH_CLIENT_ID"), "got: {err}");
}

#[test]
fn schemas_are_valid() {
    let mut reg = ToolRegistry::default();
    HealthConnector::new().register_tools(&mut reg);
    for name in ["health_metrics", "health_sleep", "health_workouts"] {
        let tool = reg.get(name).unwrap_or_else(|| panic!("tool '{name}' missing"));
        assert!(!tool.description().is_empty());
        let schema = tool.schema();
        let obj = schema.as_object().expect("schema is object");
        assert_eq!(obj.get("type").and_then(|t| t.as_str()), Some("object"));
    }
    assert_eq!(reg.tools_in_toolset("health").len(), 3);
}

#[tokio::test]
async fn token_roundtrip_and_0600() {
    let _home = TestHome::new().await;
    assert!(!HealthConnector::new().is_connected());
    let tok = ConnectorToken {
        access_token: "a".to_string(),
        refresh_token: Some("r".to_string()),
        expires_at: Some(now_secs() + 3600),
        extra: serde_json::json!({}),
    };
    save_token(CONNECTOR_ID, &tok).unwrap();
    assert!(HealthConnector::new().is_connected());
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
    delete_token(CONNECTOR_ID).unwrap();
    assert!(!HealthConnector::new().is_connected());
    delete_token(CONNECTOR_ID).unwrap(); // idempotent
}

#[tokio::test]
async fn exchange_code_ok_stores_tokens() {
    let _home = TestHome::new().await;
    let (token_base, handle) = mock_seq(vec![(200, TOKEN_FIXTURE)]).await;
    let mut c = HealthConnector::with_endpoints(
        "http://127.0.0.1:9",
        &format!("{token_base}/token"),
    );
    c.exchange_code("auth-code-xyz").await.unwrap();
    assert!(c.is_connected());
    let tok = load_token(CONNECTOR_ID).unwrap();
    assert_eq!(tok.access_token, "fit-access-2");
    assert_eq!(tok.refresh_token.as_deref(), Some("fit-refresh-2"));

    let raw = &handle.await.unwrap()[0];
    assert!(raw.contains("POST /token "), "request: {raw}");
    assert!(raw.contains("grant_type=authorization_code"), "body: {raw}");

    let dbg = format!("{:?}", c);
    assert!(!dbg.contains("fit-access-2"), "token leaked: {dbg}");
    assert!(dbg.contains("<redacted>"));
}

#[tokio::test]
async fn exchange_code_rejects_bad_code() {
    let _home = TestHome::new().await;
    let (token_base, _h) = mock_seq(vec![(
        400,
        r#"{"error":"invalid_grant","error_description":"bad code"}"#,
    )])
    .await;
    let mut c = HealthConnector::with_endpoints(
        "http://127.0.0.1:9",
        &format!("{token_base}/token"),
    );
    let err = c.exchange_code("bad-code").await.unwrap_err();
    assert!(err.contains("invalid_grant"), "got: {err}");
    assert!(!c.is_connected());
}

#[tokio::test]
async fn not_connected_is_honest() {
    let _home = TestHome::new().await;
    let tool = MetricsTool::new(HealthConnector::new());
    let err = tool.execute(serde_json::json!({})).await.unwrap_err();
    assert!(err.to_string().contains("not connected"), "got: {err}");
    assert!(err.to_string().contains("HealthKit"), "got: {err}");
}

#[tokio::test]
async fn metrics_aggregates_steps_and_heart_rate() {
    let _home = save_test_token().await;
    let (api_base, handle) = mock_seq(vec![(200, AGG_STEPS_FIXTURE)]).await;
    let c = HealthConnector::with_endpoints(&api_base, "http://127.0.0.1:9");
    let tool = MetricsTool::new(c);
    let out = tool
        .execute(serde_json::json!({"date": "2026-10-09"}))
        .await
        .unwrap();
    assert_eq!(out["date"], "2026-10-09");
    let metrics = out["metrics"].as_array().unwrap();
    assert_eq!(metrics.len(), 2);
    let steps = &metrics[0];
    assert_eq!(steps["metric"], "steps");
    assert_eq!(steps["total"], 8432);
    assert_eq!(steps["unit"], "steps");
    let hr = &metrics[1];
    assert_eq!(hr["metric"], "heart_rate");
    assert_eq!(hr["avg"], 72.5);
    assert_eq!(hr["max"], 121.0);
    assert_eq!(hr["min"], 58.0);
    // Deprecation note is always attached.
    assert!(out["note"].as_str().unwrap().contains("deprecated"));
    let raw = &handle.await.unwrap()[0];
    assert!(raw.contains("POST /users/me/dataset:aggregate "), "request: {raw}");
    assert!(raw.contains("com.google.step_count.delta"), "body: {raw}");
    assert!(raw.contains("com.google.heart_rate.bpm"), "body: {raw}");
}

#[tokio::test]
async fn metrics_rejects_bad_metric_and_bad_date() {
    let _home = save_test_token().await;
    let c = HealthConnector::with_endpoints("http://127.0.0.1:9", "http://127.0.0.1:9");
    let tool = MetricsTool::new(c);
    let err = tool
        .execute(serde_json::json!({"metrics": "teleportation"}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");
    let err = tool
        .execute(serde_json::json!({"date": "09-10-2026"}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");
}

#[tokio::test]
async fn sleep_parses_stages() {
    let _home = save_test_token().await;
    let (api_base, handle) = mock_seq(vec![(200, AGG_SLEEP_FIXTURE)]).await;
    let c = HealthConnector::with_endpoints(&api_base, "http://127.0.0.1:9");
    let tool = SleepTool::new(c);
    let out = tool
        .execute(serde_json::json!({"start_date": "2026-10-08", "end_date": "2026-10-09"}))
        .await
        .unwrap();
    assert_eq!(out["minutes_by_stage"]["light"], 60.0);
    assert_eq!(out["minutes_by_stage"]["deep"], 120.0);
    assert_eq!(out["segments"].as_array().unwrap().len(), 2);
    assert_eq!(out["segments"][0]["stage"], "light");
    assert!(out["note"].as_str().unwrap().contains("deprecated"));
    let raw = &handle.await.unwrap()[0];
    assert!(raw.contains("com.google.sleep.segment"), "body: {raw}");
}

#[tokio::test]
async fn workouts_lists_sessions() {
    let _home = save_test_token().await;
    let (api_base, handle) = mock_seq(vec![(200, SESSIONS_FIXTURE)]).await;
    let c = HealthConnector::with_endpoints(&api_base, "http://127.0.0.1:9");
    let tool = WorkoutsTool::new(c);
    let out = tool
        .execute(serde_json::json!({"start_date": "2026-10-01", "end_date": "2026-10-09"}))
        .await
        .unwrap();
    assert_eq!(out["count"], 2);
    assert_eq!(out["sessions"][0]["activity"], "running");
    assert_eq!(out["sessions"][0]["duration_min"], 40);
    assert_eq!(out["sessions"][1]["activity"], "walking");
    assert_eq!(out["sessions"][1]["duration_min"], 30);
    assert!(out["sessions"][0]["start"].as_str().unwrap().starts_with("2025-"));
    let raw = &handle.await.unwrap()[0];
    assert!(raw.contains("GET /users/me/sessions?"), "request: {raw}");
    assert!(raw.contains("startTime="), "request: {raw}");
}

#[tokio::test]
async fn reactive_refresh_on_401() {
    let _home = save_test_token().await;
    let (token_base, _h) = mock_seq(vec![(200, TOKEN_FIXTURE)]).await;
    let (api_base, api_h) = mock_seq(vec![
        (401, r#"{"error":{"message":"expired"}}"#),
        (200, AGG_STEPS_FIXTURE),
    ])
    .await;
    let c = HealthConnector::with_endpoints(
        &api_base,
        &format!("{token_base}/token"),
    );
    let tool = MetricsTool::new(c);
    let out = tool.execute(serde_json::json!({})).await.unwrap();
    assert_eq!(out["metrics"].as_array().unwrap().len(), 2);
    let raws = api_h.await.unwrap();
    assert_eq!(raws.len(), 2);
    assert!(
        raws[1].to_lowercase().contains("authorization: bearer fit-access-2"),
        "retry auth: {}",
        raws[1]
    );
}

#[tokio::test]
async fn deprecation_gone_is_honest() {
    let _home = save_test_token().await;
    let (api_base, _h) = mock_seq(vec![(
        410,
        r#"{"error":{"message":"The Fit API is no longer available"}}"#,
    )])
    .await;
    let c = HealthConnector::with_endpoints(&api_base, "http://127.0.0.1:9");
    let err = MetricsTool::new(c)
        .execute(serde_json::json!({}))
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("deprecated"), "got: {msg}");
    assert!(msg.contains("410"), "got: {msg}");
}

#[test]
fn pure_helpers() {
    assert_eq!(sleep_stage(4), "light");
    assert_eq!(sleep_stage(6), "rem");
    assert_eq!(sleep_stage(99), "unknown");
    assert_eq!(activity_name(8), "running");
    assert_eq!(activity_name(999), "activity_999");

    assert!(metric_def("steps").is_some());
    assert!(metric_def("nope").is_none());

    let body = build_aggregate_body(
        &[metric_def("steps").unwrap()],
        1000,
        2000,
    );
    assert_eq!(body["startTimeMillis"], 1000);
    assert_eq!(body["aggregateBy"][0]["dataTypeName"], "com.google.step_count.delta");

    let agg: Value = serde_json::from_str(AGG_STEPS_FIXTURE).unwrap();
    let s = summarize_metric(metric_def("steps").unwrap(), &agg);
    assert_eq!(s["total"], 8432);
    assert_eq!(s["data_points"], 1);

    let sleep: Value = serde_json::from_str(AGG_SLEEP_FIXTURE).unwrap();
    let s = summarize_sleep(&sleep);
    assert_eq!(s["minutes_by_stage"]["deep"], 120.0);

    let sess: Value = serde_json::from_str(SESSIONS_FIXTURE).unwrap();
    let s = summarize_sessions(&sess);
    assert_eq!(s.len(), 2);
    assert_eq!(s[0]["activity"], "running");

    assert!(validate_date("2026-10-17", "d").is_ok());
    assert!(validate_date("x", "d").is_err());

    let (start, end) = day_range_millis(chrono::NaiveDate::from_ymd_opt(2026, 10, 17).unwrap());
    assert_eq!(end - start, 86_400_000);

    assert!(rfc3339_ms(1760000000000).starts_with("2025-10-09"));
    assert_eq!(ms_field(&serde_json::json!({"a": "42"}), "a"), 42);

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
    assert!(parse_token_response(&serde_json::json!({}), None).is_err());
}