use super::*;
use crate::connectors::{load_token as ct_load, save_token as ct_save};
use std::sync::Mutex;

/// RAII: fresh `$BOOM_HOME` temp dir + env lock for the whole test.
struct TempHome {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    _dir: tempfile::TempDir,
    prev_home: Option<String>,
}

impl TempHome {
    async fn new() -> Self {
        let guard = crate::connectors::TEST_ENV_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let prev_home = std::env::var("BOOM_HOME").ok();
        std::env::set_var("BOOM_HOME", dir.path());
        Self {
            _guard: guard,
            _dir: dir,
            prev_home,
        }
    }

    fn with_client_env(self, id: &str, secret: &str) -> ClientEnv {
        std::env::set_var("BOOM_GOOGLE_CLIENT_ID", id);
        std::env::set_var("BOOM_GOOGLE_CLIENT_SECRET", secret);
        ClientEnv { home: self }
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        match &self.prev_home {
            Some(v) => std::env::set_var("BOOM_HOME", v),
            None => std::env::remove_var("BOOM_HOME"),
        }
    }
}

/// TempHome + Google client env vars, both restored on drop.
struct ClientEnv {
    home: TempHome,
}

impl Drop for ClientEnv {
    fn drop(&mut self) {
        std::env::remove_var("BOOM_GOOGLE_CLIENT_ID");
        std::env::remove_var("BOOM_GOOGLE_CLIENT_SECRET");
        let _ = &self.home;
    }
}

fn seed_token(tok: &ConnectorToken) {
    ct_save(CONNECTOR_ID, tok).expect("seed token must save");
}

fn sample_token(access: &str) -> ConnectorToken {
    ConnectorToken {
        access_token: access.to_string(),
        refresh_token: Some("refresh-1".to_string()),
        expires_at: Some(utc_now() + 3600),
        extra: serde_json::json!({}),
    }
}

// -- connect_url -------------------------------------------------------

#[tokio::test]
async fn connect_url_shape() {
    let _env = TempHome::new().await.with_client_env("cid-123", "csecret-456");
    let conn = GCalendarConnector::new();
    let url = conn.connect_url().expect("connect_url must succeed");
    let parsed = reqwest::Url::parse(&url).expect("connect_url must be a valid URL");
    assert_eq!(
        format!(
            "{}://{}{}",
            parsed.scheme(),
            parsed.host_str().unwrap(),
            parsed.path()
        ),
        "https://accounts.google.com/o/oauth2/v2/auth"
    );
    let q: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
    assert_eq!(q.get("client_id").map(String::as_str), Some("cid-123"));
    assert_eq!(
        q.get("redirect_uri").map(String::as_str),
        Some("http://localhost:18080/api/connectors/gcalendar/callback")
    );
    assert_eq!(q.get("response_type").map(String::as_str), Some("code"));
    assert_eq!(q.get("access_type").map(String::as_str), Some("offline"));
    assert_eq!(q.get("prompt").map(String::as_str), Some("consent"));
    let scope = q.get("scope").expect("scope param present");
    assert!(
        scope.contains("https://www.googleapis.com/auth/calendar.readonly"),
        "readonly scope missing: {scope}"
    );
    assert!(
        scope.contains("https://www.googleapis.com/auth/calendar.events"),
        "events scope missing: {scope}"
    );
    assert!(
        q.get("state").map(|s| !s.is_empty()).unwrap_or(false),
        "state param must be non-empty"
    );
}

#[tokio::test]
async fn connect_url_fails_without_client_id() {
    let _home = TempHome::new().await;
    std::env::remove_var("BOOM_GOOGLE_CLIENT_ID");
    std::env::remove_var("BOOM_GOOGLE_CLIENT_SECRET");
    let conn = GCalendarConnector::new();
    let err = conn.connect_url().unwrap_err();
    assert!(
        err.contains("BOOM_GOOGLE_CLIENT_ID"),
        "error must name the missing env var: {err}"
    );
}

#[tokio::test]
async fn connect_url_falls_back_to_extra_in_token_file() {
    let _home = TempHome::new().await;
    std::env::remove_var("BOOM_GOOGLE_CLIENT_ID");
    std::env::remove_var("BOOM_GOOGLE_CLIENT_SECRET");
    seed_token(&ConnectorToken {
        access_token: "at".to_string(),
        refresh_token: None,
        expires_at: None,
        extra: serde_json::json!({
            "client_id": "file-cid",
            "client_secret": "file-csecret",
        }),
    });
    let conn = GCalendarConnector::new();
    let url = conn.connect_url().expect("extra fallback must work");
    assert!(url.contains("client_id=file-cid"), "url={url}");
}

// -- honest degrade ----------------------------------------------------

#[tokio::test]
async fn tools_degrade_honestly_when_not_connected() {
    let _home = TempHome::new().await;
    let conn = GCalendarConnector::new();
    assert!(!conn.is_connected());

    let mut reg = ToolRegistry::default();
    conn.register_tools(&mut reg);
    assert!(reg.get("gcalendar_list").is_some());
    assert!(reg.get("gcalendar_create").is_some());
    assert!(reg.tools_in_toolset("gcalendar").len() == 2);

    for (name, args) in [
        ("gcalendar_list", serde_json::json!({})),
        (
            "gcalendar_create",
            serde_json::json!({
                "summary": "x",
                "start": "2026-10-18T09:00:00+07:00",
                "end": "2026-10-18T10:00:00+07:00",
            }),
        ),
    ] {
        let tool = reg.get(name).unwrap();
        let err = tool.execute(args).await.unwrap_err();
        assert!(
            matches!(err, ToolError::Other(_)),
            "{name} must fail with ToolError::Other, got {err:?}"
        );
        assert_eq!(err.to_string(), NOT_CONNECTED_MSG, "{name}");
    }
}

#[tokio::test]
async fn is_connected_honesty() {
    let _home = TempHome::new().await;
    let conn = GCalendarConnector::new();
    assert!(!conn.is_connected(), "no token file → not connected");

    seed_token(&sample_token("fresh"));
    let conn2 = GCalendarConnector::new();
    assert!(conn2.is_connected(), "fresh token → connected");

    // Expired, no refresh token → not connected.
    seed_token(&ConnectorToken {
        access_token: "old".to_string(),
        refresh_token: None,
        expires_at: Some(utc_now() - 10),
        extra: serde_json::json!({}),
    });
    let conn3 = GCalendarConnector::new();
    assert!(!conn3.is_connected(), "expired w/o refresh → not connected");

    // Expired but refreshable → connected (next call refreshes).
    seed_token(&ConnectorToken {
        access_token: "old".to_string(),
        refresh_token: Some("rt".to_string()),
        expires_at: Some(utc_now() - 10),
        extra: serde_json::json!({}),
    });
    let conn4 = GCalendarConnector::new();
    assert!(conn4.is_connected(), "expired w/ refresh → connected");
}

// -- schemas ------------------------------------------------------------

#[test]
fn tool_schemas_are_valid() {
    let conn = GCalendarConnector::new();
    let mut reg = ToolRegistry::default();
    conn.register_tools(&mut reg);
    for name in ["gcalendar_list", "gcalendar_create"] {
        let tool = reg.get(name).unwrap_or_else(|| panic!("{name} missing"));
        assert!(!tool.name().is_empty());
        assert!(!tool.description().is_empty());
        let schema = tool.schema();
        let obj = schema.as_object().expect("schema must be an object");
        assert_eq!(obj.get("type").and_then(|t| t.as_str()), Some("object"));
        let props = obj
            .get("properties")
            .and_then(|p| p.as_object())
            .expect("properties object");
        assert!(!props.is_empty(), "{name} documents no properties");
        for req in obj
            .get("required")
            .and_then(|r| r.as_array())
            .cloned()
            .unwrap_or_default()
        {
            let key = req.as_str().expect("required entry must be a string");
            assert!(props.contains_key(key), "{name}: required '{key}' not in properties");
        }
    }
    // create requires summary/start/end
    let create = reg.get("gcalendar_create").unwrap();
    let required: Vec<String> = create.schema()["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(required.contains(&"summary".to_string()));
    assert!(required.contains(&"start".to_string()));
    assert!(required.contains(&"end".to_string()));
}

// -- event parsing fixture ----------------------------------------------

fn events_fixture() -> Value {
    serde_json::json!({
        "kind": "calendar#events",
        "items": [
            {
                "id": "evt-1",
                "summary": "Team standup",
                "location": "Room A",
                "description": "Daily sync",
                "start": { "dateTime": "2026-10-19T09:00:00+07:00" },
                "end": { "dateTime": "2026-10-19T09:30:00+07:00" },
                "htmlLink": "https://www.google.com/calendar/event?eid=evt-1"
            },
            {
                "id": "evt-2",
                "summary": "Holiday",
                "start": { "date": "2026-10-20" },
                "end": { "date": "2026-10-21" }
            },
            { "id": "evt-3" }
        ]
    })
}

#[test]
fn parse_event_list_fixture() {
    let fixture = events_fixture();
    let items = fixture["items"].as_array().unwrap();
    let e1 = parse_event(&items[0]);
    assert_eq!(e1["id"], "evt-1");
    assert_eq!(e1["summary"], "Team standup");
    assert_eq!(e1["start"], "2026-10-19T09:00:00+07:00");
    assert_eq!(e1["end"], "2026-10-19T09:30:00+07:00");
    assert_eq!(e1["location"], "Room A");
    assert_eq!(e1["description"], "Daily sync");

    // All-day event: falls back to `date`.
    let e2 = parse_event(&items[1]);
    assert_eq!(e2["start"], "2026-10-20");
    assert_eq!(e2["end"], "2026-10-21");
    assert!(e2.get("location").is_none(), "absent optional keys stay absent");
    assert!(e2.get("description").is_none());

    // Missing everything: empty strings, never panics.
    let e3 = parse_event(&items[2]);
    assert_eq!(e3["id"], "evt-3");
    assert_eq!(e3["summary"], "");
    assert_eq!(e3["start"], "");
}

// -- arg validation ------------------------------------------------------

#[tokio::test]
async fn create_rejects_bad_rfc3339() {
    let _home = TempHome::new().await;
    seed_token(&sample_token("at"));
    let conn = GCalendarConnector::new();
    let mut reg = ToolRegistry::default();
    conn.register_tools(&mut reg);
    let tool = reg.get("gcalendar_create").unwrap();
    let err = tool
        .execute(serde_json::json!({
            "summary": "x",
            "start": "tomorrow at 9",
            "end": "2026-10-18T10:00:00+07:00",
        }))
        .await
        .unwrap_err();
    assert!(
        matches!(err, ToolError::InvalidArgs(_)),
        "bad start must be InvalidArgs, got {err:?}"
    );
    assert!(err.to_string().contains("RFC3339"));
}

// -- pure helpers --------------------------------------------------------

#[test]
fn form_encoding_escapes() {
    let out = form_encode(&[
        ("grant_type", "authorization_code"),
        ("redirect_uri", "http://localhost:18080/api/connectors/gcalendar/callback"),
        ("scope", "a b"),
    ]);
    assert!(out.contains("grant_type=authorization_code"));
    assert!(out.contains("redirect_uri=http%3A%2F%2Flocalhost%3A18080%2Fapi%2Fconnectors%2Fgcalendar%2Fcallback"), "got {out}");
    assert!(out.contains("scope=a+b"));
}

#[test]
fn token_expiry_logic() {
    let now = 1_700_000_000i64;
    let tok = |exp: Option<i64>| ConnectorToken {
        access_token: "a".into(),
        refresh_token: None,
        expires_at: exp,
        extra: Value::Null,
    };
    assert!(!token_expired(&tok(None), now), "no expiry → not expired");
    assert!(!token_expired(&tok(Some(now + 3600)), now));
    assert!(token_expired(&tok(Some(now - 1)), now));
    assert!(
        token_expired(&tok(Some(now + EXPIRY_SKEW_SECS - 1)), now),
        "within skew window → expired"
    );
}

#[tokio::test]
async fn debug_redacts_token() {
    let _home = TempHome::new().await;
    seed_token(&sample_token("super-secret-access-token-xyz"));
    let conn = GCalendarConnector::new();
    assert!(conn.is_connected()); // populate the cache
    let dbg = format!("{conn:?}");
    assert!(
        !dbg.contains("super-secret-access-token-xyz"),
        "Debug must never print the token: {dbg}"
    );
    assert!(
        !dbg.contains("refresh-1"),
        "Debug must never print the refresh token: {dbg}"
    );
}

#[tokio::test]
async fn token_file_roundtrip() {
    let _home = TempHome::new().await;
    let tok = ConnectorToken {
        access_token: "at-1".to_string(),
        refresh_token: Some("rt-1".to_string()),
        expires_at: Some(1_800_000_000),
        extra: serde_json::json!({"client_id": "cid"}),
    };
    ct_save(CONNECTOR_ID, &tok).unwrap();
    let back = ct_load(CONNECTOR_ID).expect("token must round-trip");
    assert_eq!(back.access_token, "at-1");
    assert_eq!(back.refresh_token.as_deref(), Some("rt-1"));
    assert_eq!(back.expires_at, Some(1_800_000_000));
    assert_eq!(back.extra["client_id"], "cid");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::var("BOOM_HOME").unwrap() + "/connectors/gcalendar.json";
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "token file must be 0600");
    }
}

// -- mock HTTP server -----------------------------------------------------

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Mock HTTP handler: request in, (status, JSON body) out.
type MockHandler = std::sync::Arc<dyn Fn(&RecordedRequest) -> (u16, Value) + Send + Sync>;

async fn serve_one(
    mut socket: tokio::net::TcpStream,
    handler: &MockHandler,
    recorded: &std::sync::Arc<Mutex<Vec<RecordedRequest>>>,
) -> std::io::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        let n = socket.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 65536 {
            break;
        }
    }
    let header_end = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .unwrap_or(buf.len());
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut headers = Vec::new();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_lowercase();
            let v = v.trim().to_string();
            if k == "content-length" {
                content_length = v.parse().unwrap_or(0);
            }
            headers.push((k, v));
        }
    }
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_length {
        let n = socket.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_length);
    let req = RecordedRequest {
        method,
        path,
        headers,
        body,
    };
    let (status, json) = {
        let mut rec = recorded.lock().unwrap();
        rec.push(req);
        let last = rec.last().unwrap();
        handler(last)
    };
    let body_str = serde_json::to_string(&json).unwrap();
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "OK",
    };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_str}",
        body_str.len()
    );
    socket.write_all(resp.as_bytes()).await?;
    let _ = socket.shutdown().await;
    Ok(())
}

/// Spawn a mock HTTP server. Returns (addr, recorded requests, task).
async fn spawn_mock(
    handler: impl Fn(&RecordedRequest) -> (u16, Value) + Send + Sync + 'static,
) -> (
    std::net::SocketAddr,
    std::sync::Arc<Mutex<Vec<RecordedRequest>>>,
    tokio::task::JoinHandle<()>,
) {
    let handler: MockHandler = std::sync::Arc::new(handler);
    let recorded: std::sync::Arc<Mutex<Vec<RecordedRequest>>> =
        std::sync::Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let recorded_for_task = std::sync::Arc::clone(&recorded);
    let task = tokio::spawn(async move {
        let recorded = recorded_for_task;
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            let handler = handler.clone();
            let recorded = recorded.clone();
            tokio::spawn(async move {
                let _ = serve_one(socket, &handler, &recorded).await;
            });
        }
    });
    (addr, recorded, task)
}

/// 401 on a stale token → refresh → retry with the new token → success,
/// and the refreshed token is persisted to the token file.
#[tokio::test]
async fn refresh_on_401_then_retry_succeeds() {
    let _env = TempHome::new().await.with_client_env("cid", "csecret");
    // Looks valid (not expired) but Google rejects it → exercises the
    // reactive 401 → refresh → retry path.
    seed_token(&sample_token("stale-access"));

    let fixture = events_fixture();
    let (addr, recorded, task) = spawn_mock(move |req: &RecordedRequest| {
        if req.path == "/token" && req.method == "POST" {
            let body = String::from_utf8_lossy(&req.body).to_string();
            assert!(
                body.contains("grant_type=refresh_token"),
                "must use the refresh grant: {body}"
            );
            assert!(body.contains("refresh_token=refresh-1"), "body={body}");
            return (
                200,
                serde_json::json!({
                    "access_token": "fresh-access",
                    "expires_in": 3600,
                    "token_type": "Bearer",
                }),
            );
        }
        if req.path.starts_with("/calendars/primary/events") {
            match req.header("authorization") {
                Some("Bearer stale-access") => {
                    return (
                        401,
                        serde_json::json!({"error": {"message": "Invalid Credentials"}}),
                    )
                }
                Some("Bearer fresh-access") => return (200, fixture.clone()),
                other => {
                    return (
                        401,
                        serde_json::json!({"error": {"message": format!("bad auth: {other:?}")}}),
                    )
                }
            }
        }
        (404, serde_json::json!({}))
    })
    .await;

    let conn = GCalendarConnector::with_endpoints(
        &format!("http://{addr}"),
        &format!("http://{addr}/token"),
    );
    let mut reg = ToolRegistry::default();
    conn.register_tools(&mut reg);
    let tool = reg.get("gcalendar_list").unwrap();
    let out = tool
        .execute(serde_json::json!({"max_results": 5}))
        .await
        .expect("list must succeed after refresh");
    assert_eq!(out["count"], 3);
    assert_eq!(out["events"][0]["id"], "evt-1");
    assert_eq!(out["events"][1]["start"], "2026-10-20");

    // The refresh endpoint was hit and the events endpoint was called twice
    // (stale → 401, fresh → 200).
    let rec = recorded.lock().unwrap();
    assert!(
        rec.iter().any(|r| r.path == "/token"),
        "token endpoint must have been called"
    );
    assert_eq!(
        rec.iter().filter(|r| r.path.starts_with("/calendars/primary/events")).count(),
        2,
        "events endpoint must have been retried after refresh"
    );

    // Persisted: the token file now holds the fresh access token with a
    // renewed expiry, and the old refresh token is preserved.
    let saved = ct_load(CONNECTOR_ID).expect("token file must exist");
    assert_eq!(saved.access_token, "fresh-access");
    assert_eq!(saved.refresh_token.as_deref(), Some("refresh-1"));
    let exp = saved.expires_at.expect("expires_at must be set");
    assert!(
        (utc_now() + 3590..=utc_now() + 3610).contains(&exp),
        "expires_at ≈ now+3600, got {exp}"
    );

    task.abort();
}

/// exchange_code trades the auth code for tokens and persists them.
#[tokio::test]
async fn exchange_code_persists_tokens() {
    let _env = TempHome::new().await.with_client_env("cid", "csecret");
    let (addr, recorded, task) = spawn_mock(|req: &RecordedRequest| {
        assert_eq!(req.path, "/token");
        assert_eq!(req.method, "POST");
        let body = String::from_utf8_lossy(&req.body).to_string();
        assert!(body.contains("grant_type=authorization_code"), "body={body}");
        assert!(body.contains("code=authcode-xyz"), "body={body}");
        assert!(
            body.contains("redirect_uri=http%3A%2F%2Flocalhost%3A18080%2Fapi%2Fconnectors%2Fgcalendar%2Fcallback"),
            "body={body}"
        );
        (
            200,
            serde_json::json!({
                "access_token": "at-new",
                "refresh_token": "rt-new",
                "expires_in": 7200,
                "token_type": "Bearer",
            }),
        )
    })
    .await;

    let mut conn = GCalendarConnector::with_endpoints(
        &format!("http://{addr}"),
        &format!("http://{addr}/token"),
    );
    conn.exchange_code("authcode-xyz")
        .await
        .expect("exchange must succeed");
    assert!(conn.is_connected());

    let saved = ct_load(CONNECTOR_ID).expect("token file must exist");
    assert_eq!(saved.access_token, "at-new");
    assert_eq!(saved.refresh_token.as_deref(), Some("rt-new"));
    let exp = saved.expires_at.expect("expires_at must be set");
    assert!(
        (utc_now() + 7190..=utc_now() + 7210).contains(&exp),
        "expires_at ≈ now+7200, got {exp}"
    );
    assert_eq!(recorded.lock().unwrap().len(), 1);

    // disconnect() clears the token file and the cache.
    conn.disconnect().expect("disconnect must succeed");
    assert!(!conn.is_connected());
    assert!(ct_load(CONNECTOR_ID).is_none());
    task.abort();
}

/// A failed token exchange surfaces Google's error honestly.
#[tokio::test]
async fn exchange_code_surfaces_google_error() {
    let _env = TempHome::new().await.with_client_env("cid", "csecret");
    let (addr, _recorded, task) = spawn_mock(|_req: &RecordedRequest| {
        (
            400,
            serde_json::json!({
                "error": "invalid_grant",
                "error_description": "Bad Request",
            }),
        )
    })
    .await;
    let mut conn = GCalendarConnector::with_endpoints(
        &format!("http://{addr}"),
        &format!("http://{addr}/token"),
    );
    let err = conn.exchange_code("bogus").await.unwrap_err();
    assert!(err.contains("invalid_grant"), "err={err}");
    assert!(!conn.is_connected());
    task.abort();
}