use super::*;
use mock::{mock_server, mock_server_n, GOOD_TOKEN};

#[test]
fn stored_channel_debug_redacts_token() {
    let ch = StoredChannel {
        token: "shh-bot-token".to_string(),
        bot_username: Some("testbot".to_string()),
        connected_at: "2026-10-18T00:00:00".to_string(),
        bot_id: None,
        auto_reply: false,
        poll_channel_ids: Vec::new(),
        account_id: None,
        secrets: HashMap::new(),
        risk_acknowledged: false,
        risk_acknowledged_at: None,
        sender_allowlist: Vec::new(),
    };
    let dbg = format!("{ch:?}");
    assert!(!dbg.contains("shh-bot-token"), "token leaked: {dbg}");
    assert!(dbg.contains("testbot"), "non-secret field should print: {dbg}");
    assert!(dbg.contains("<redacted>"));
}

// -- StoredChannel v2 (BBP §10.4: +account_id, +secrets, additive) ------

#[test]
fn stored_channel_legacy_json_round_trips_without_new_fields() {
    // The exact legacy shape from this module's header doc.
    let legacy = r#"{"token":"123456:TESTTOKEN","bot_username":"mybot","connected_at":"2026-10-17T10:00:00"}"#;
    let ch: StoredChannel = serde_json::from_str(legacy).expect("legacy JSON parses");
    assert_eq!(ch.account_id, None);
    assert!(ch.secrets.is_empty());
    assert_eq!(ch.account_id_or_default(), "default");
    assert_eq!(ch.secret("webhook_secret"), None);
    // Re-serializing must NOT grow the new fields (skip_serializing_if),
    // so a legacy file rewritten by an unrelated path keeps its shape.
    let out = serde_json::to_string(&ch).expect("serialize");
    assert!(!out.contains("account_id"), "serialized: {out}");
    assert!(!out.contains("secrets"), "serialized: {out}");
    let value: serde_json::Value = serde_json::from_str(&out).expect("value");
    assert_eq!(value["token"], "123456:TESTTOKEN");
    assert_eq!(value["bot_username"], "mybot");
    assert_eq!(value["connected_at"], "2026-10-17T10:00:00");
}

#[test]
fn stored_channel_v2_fields_round_trip() {
    let mut secrets = HashMap::new();
    secrets.insert("webhook_secret".to_string(), "shh-webhook".to_string());
    let ch = StoredChannel {
        token: "123456:TESTTOKEN".to_string(),
        bot_username: Some("mybot".to_string()),
        connected_at: "2026-10-17T10:00:00".to_string(),
        bot_id: None,
        auto_reply: false,
        poll_channel_ids: Vec::new(),
        account_id: Some("work".to_string()),
        secrets,
        risk_acknowledged: false,
        risk_acknowledged_at: None,
        sender_allowlist: Vec::new(),
    };
    assert_eq!(ch.account_id_or_default(), "work");
    assert_eq!(ch.secret("webhook_secret"), Some("shh-webhook"));
    assert_eq!(ch.secret("missing"), None);
    let out = serde_json::to_string(&ch).expect("serialize");
    let back: StoredChannel = serde_json::from_str(&out).expect("round trip");
    assert_eq!(back.account_id.as_deref(), Some("work"));
    assert_eq!(back.secret("webhook_secret"), Some("shh-webhook"));
    assert_eq!(back.token, ch.token);
}

#[test]
fn stored_channel_debug_never_prints_secret_values() {
    let mut secrets = HashMap::new();
    secrets.insert("webhook_secret".to_string(), "shh-webhook-value".to_string());
    let ch = StoredChannel {
        token: "shh-bot-token".to_string(),
        bot_username: Some("testbot".to_string()),
        connected_at: "2026-10-18T00:00:00".to_string(),
        bot_id: None,
        auto_reply: false,
        poll_channel_ids: Vec::new(),
        account_id: Some("work".to_string()),
        secrets,
        risk_acknowledged: false,
        risk_acknowledged_at: None,
        sender_allowlist: Vec::new(),
    };
    let dbg = format!("{ch:?}");
    assert!(!dbg.contains("shh-webhook-value"), "secret leaked: {dbg}");
    assert!(!dbg.contains("shh-bot-token"), "token leaked: {dbg}");
    assert!(dbg.contains("<redacted>"), "redaction marker: {dbg}");
    assert!(dbg.contains("work"), "account id is not secret: {dbg}");
}

#[test]
fn oauth_state_is_csprng_hex() {
    let a = mint_oauth_state().expect("mint");
    let b = mint_oauth_state().expect("mint");
    // 256 bits → 64 lowercase hex chars.
    for s in [&a, &b] {
        assert_eq!(s.len(), 64, "state={s}");
        assert!(s.chars().all(|c| c.is_ascii_hexdigit()), "hex only: {s}");
    }
    // Unpredictable: two consecutive mints must differ (the old
    // DefaultHasher scheme mixed in wall-clock nanos + pid, making
    // states guessable).
    assert_ne!(a, b, "consecutive states must differ");
}

fn test_registry(api_base: &str) -> (tempfile::TempDir, FileChannelRegistry) {
    let dir = tempfile::tempdir().expect("tempdir");
    let reg = FileChannelRegistry::with_base_dir_and_api(
        dir.path().to_path_buf(),
        api_base.to_string(),
    );
    (dir, reg)
}

/// Write a raw per-channel config file into a test registry's base dir.
fn write_channel_file(dir: &tempfile::TempDir, id: &str, text: &str) {
    let channels_dir = dir.path().join("channels");
    std::fs::create_dir_all(&channels_dir).expect("channels dir");
    std::fs::write(channels_dir.join(format!("{id}.json")), text).expect("write channel file");
}

fn read_channel_json(dir: &tempfile::TempDir, id: &str) -> serde_json::Value {
    let raw = std::fs::read_to_string(
        dir.path().join("channels").join(format!("{id}.json")),
    )
    .expect("channel file exists");
    serde_json::from_str(&raw).expect("channel file is JSON")
}

#[test]
fn binding_write_preserves_credentials_and_unknown_fields() {
    let (dir, reg) = test_registry("http://127.0.0.1:1");
    write_channel_file(
        &dir,
        "telegram",
        r#"{"token":"123456:SECRET","bot_username":"boomi_bot","connected_at":"2026-10-21T00:00:00","custom_note":"keep me"}"#,
    );
    let saved = reg
        .set_binding("telegram", Some("bot_1"), true)
        .expect("binding write succeeds");
    assert_eq!(saved.bot_id.as_deref(), Some("bot_1"));
    assert!(saved.auto_reply);
    // The runner's effective view sees the new binding immediately
    // (it re-reads the file every cycle — no restart, no cache).
    let effective = reg
        .auto_reply_binding("telegram")
        .expect("runner binding present");
    assert_eq!(effective.bot_id, "bot_1");
    // No-clobber: token, identity, timestamp and even a field this
    // build doesn't model all survive the binding write untouched.
    let after = read_channel_json(&dir, "telegram");
    assert_eq!(after["token"], "123456:SECRET");
    assert_eq!(after["bot_username"], "boomi_bot");
    assert_eq!(after["connected_at"], "2026-10-21T00:00:00");
    assert_eq!(after["custom_note"], "keep me");
    assert_eq!(after["bot_id"], "bot_1");
    assert_eq!(after["auto_reply"], true);
}

#[test]
fn binding_unbind_clears_keys_but_keeps_token() {
    let (dir, reg) = test_registry("http://127.0.0.1:1");
    write_channel_file(
        &dir,
        "telegram",
        r#"{"token":"123456:SECRET","bot_id":"bot_1","auto_reply":true}"#,
    );
    let saved = reg
        .set_binding("telegram", None, false)
        .expect("unbind succeeds");
    assert_eq!(saved.bot_id, None);
    assert!(!saved.auto_reply);
    assert!(reg.auto_reply_binding("telegram").is_none());
    let after = read_channel_json(&dir, "telegram");
    assert_eq!(after["token"], "123456:SECRET");
    assert!(after.get("bot_id").is_none(), "bot_id key removed: {after}");
    assert!(
        after.get("auto_reply").is_none(),
        "auto_reply key removed: {after}"
    );
}

#[test]
fn binding_write_requires_a_connection() {
    let (_dir, reg) = test_registry("http://127.0.0.1:1");
    let err = reg
        .set_binding("telegram", Some("bot_1"), true)
        .expect_err("unconnected channel must refuse a binding");
    assert_eq!(err.status, 400, "message: {}", err.message);
}

#[test]
fn binding_write_validates_channel_and_pair() {
    let (dir, reg) = test_registry("http://127.0.0.1:1");
    write_channel_file(&dir, "telegram", r#"{"token":"123456:SECRET"}"#);
    // Unknown channel → 404.
    let err = reg
        .set_binding("nope", Some("bot_1"), true)
        .expect_err("unknown channel");
    assert_eq!(err.status, 404);
    // Feishu is supported now, but it has no stored config in this
    // test dir → 400 (connect first), same status as before.
    let err = reg
        .set_binding("feishu", Some("bot_1"), true)
        .expect_err("unconnected channel");
    assert_eq!(err.status, 400);
    // auto_reply without a bot → 400 (the runner would ignore it).
    let err = reg
        .set_binding("telegram", None, true)
        .expect_err("auto_reply without bot");
    assert_eq!(err.status, 400);
    let err = reg
        .set_binding("telegram", Some("  "), true)
        .expect_err("blank bot id with auto_reply");
    assert_eq!(err.status, 400);
    // A bot bound with auto-reply off is a valid stored state.
    let saved = reg
        .set_binding("telegram", Some("bot_9"), false)
        .expect("bound but off is valid");
    assert_eq!(saved.bot_id.as_deref(), Some("bot_9"));
    assert!(!saved.auto_reply);
    assert!(reg.auto_reply_binding("telegram").is_none());
    let shown = reg.binding("telegram");
    assert_eq!(shown.bot_id.as_deref(), Some("bot_9"));
}

#[test]
fn binding_write_migrates_legacy_config_preserving_token() {
    let (dir, reg) = test_registry("http://127.0.0.1:1");
    std::fs::write(
        dir.path().join("channels.json"),
        r#"{"channels":{"telegram":{"token":"123456:LEGACY","bot_username":"old_bot","connected_at":"2026-01-01T00:00:00"}}}"#,
    )
    .expect("write legacy file");
    let saved = reg
        .set_binding("telegram", Some("bot_2"), true)
        .expect("legacy binding write succeeds");
    assert_eq!(saved.bot_id.as_deref(), Some("bot_2"));
    // Migrated into the per-channel file with the credential intact.
    let after = read_channel_json(&dir, "telegram");
    assert_eq!(after["token"], "123456:LEGACY");
    assert_eq!(after["bot_username"], "old_bot");
    assert_eq!(after["bot_id"], "bot_2");
    assert_eq!(after["auto_reply"], true);
    // Legacy entry scrubbed (one-way migration, as with connect).
    let legacy_raw =
        std::fs::read_to_string(dir.path().join("channels.json")).expect("legacy file");
    assert!(
        !legacy_raw.contains("LEGACY"),
        "legacy credential scrubbed after migration: {legacy_raw}"
    );
}

#[test]
fn binding_write_refuses_unparseable_config() {
    let (dir, reg) = test_registry("http://127.0.0.1:1");
    let garbage = "{not json, token might be in here";
    write_channel_file(&dir, "telegram", garbage);
    let err = reg
        .set_binding("telegram", Some("bot_1"), true)
        .expect_err("unparseable config must be refused, not overwritten");
    assert_eq!(err.status, 500);
    // The file is byte-for-byte untouched.
    let after = std::fs::read_to_string(dir.path().join("channels/telegram.json"))
        .expect("file still there");
    assert_eq!(after, garbage);
}

fn test_registry_all(base: &str) -> (tempfile::TempDir, FileChannelRegistry) {
    let dir = tempfile::tempdir().expect("tempdir");
    let reg = FileChannelRegistry::with_base_dir_and_apis(
        dir.path().to_path_buf(),
        base.to_string(),
        base.to_string(),
        base.to_string(),
        base.to_string(),
        base.to_string(),
        base.to_string(),
        base.to_string(),
    );
    (dir, reg)
}

#[test]
fn supported_channels_are_real() {
    let (_dir, reg) = test_registry("http://127.0.0.1:1");
    for id in [
        "telegram",
        "discord",
        "messenger",
        "slack",
        "whatsapp",
        "line",
        "zalo",
        "feishu",
    ] {
        let info = reg.info(id);
        assert!(info.supported, "id: {id}");
        assert_eq!(info.status, "not-configured", "id: {id}");
        assert!(info.detail.is_some(), "id: {id}");
    }
}

#[test]
fn remaining_channels_are_honest() {
    // Feishu used to be the last stub in this list; it is a real
    // channel now (see `supported_channels_are_real` and the feishu
    // registry tests below), so only unknown ids remain here.
    let (_dir, reg) = test_registry("http://127.0.0.1:1");
    let unknown = reg.info("tiktok");
    assert_eq!(unknown.status, "unsupported");
    assert_eq!(unknown.detail.as_deref(), Some("unknown channel"));
}

#[tokio::test]
async fn connect_rejects_bad_format_without_network() {
    let (_dir, reg) = test_registry("http://127.0.0.1:1");
    let err = reg.connect("telegram", "not-a-token").await.unwrap_err();
    assert_eq!(err.status, 400);
    assert!(err.message.contains("invalid bot token format"), "msg: {}", err.message);
    assert_eq!(reg.info("telegram").status, "not-configured");
}

#[tokio::test]
async fn connect_rejects_empty_token() {
    let (_dir, reg) = test_registry("http://127.0.0.1:1");
    let err = reg.connect("telegram", "   ").await.unwrap_err();
    assert_eq!(err.status, 400);
}

#[tokio::test]
async fn connect_rejects_unsupported_channel() {
    // No KNOWN channel is unsupported anymore (feishu was the last
    // stub); the legacy feishu arm now rejects a malformed composite
    // credential before any network call.
    let (_dir, reg) = test_registry("http://127.0.0.1:1");
    // (GOOD_TOKEN would be a *valid* composite — it contains a colon.)
    let err = reg.connect("feishu", "no-colon-here").await.unwrap_err();
    assert_eq!(err.status, 400);
    assert!(
        err.message.contains("<app_id>:<app_secret>"),
        "msg: {}",
        err.message
    );
}

#[tokio::test]
async fn connect_rejects_unknown_channel() {
    let (_dir, reg) = test_registry("http://127.0.0.1:1");
    let err = reg.connect("tiktok", GOOD_TOKEN).await.unwrap_err();
    assert_eq!(err.status, 404);
}

#[tokio::test]
async fn connect_verifies_then_persists_per_channel_file() {
    let (base, _handle) = mock_server(
        200,
        r#"{"ok":true,"result":{"id":1,"first_name":"T","username":"testbot"}}"#,
    )
    .await;
    let (dir, reg) = test_registry(&base);
    let info = reg.connect("telegram", GOOD_TOKEN).await.expect("connect");
    assert_eq!(info.bot_username.as_deref(), Some("testbot"));

    let status = reg.info("telegram");
    assert_eq!(status.status, "connected");
    assert_eq!(status.detail.as_deref(), Some("@testbot"));

    // Per-channel file layout: $BOOM_HOME/channels/telegram.json.
    let path = dir.path().join("channels").join("telegram.json");
    assert!(path.exists(), "per-channel file must exist");
    let raw = fs::read_to_string(&path).expect("read telegram.json");
    let v: Value = serde_json::from_str(&raw).expect("valid JSON");
    assert_eq!(v["token"], Value::String(GOOD_TOKEN.to_string()));

    // Persisted: a fresh registry on the same dir sees it.
    let reg2 = FileChannelRegistry::with_base_dir_and_api(
        dir.path().to_path_buf(),
        base.clone(),
    );
    assert_eq!(reg2.info("telegram").status, "connected");
}

#[cfg(unix)]
#[tokio::test]
async fn channel_file_is_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let (base, _handle) = mock_server(
        200,
        r#"{"ok":true,"result":{"id":1,"first_name":"T"}}"#,
    )
    .await;
    let (dir, reg) = test_registry(&base);
    reg.connect("telegram", GOOD_TOKEN).await.expect("connect");
    let mode = fs::metadata(dir.path().join("channels").join("telegram.json"))
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "channel file must be 0600");
}

#[tokio::test]
async fn legacy_single_file_is_migrated_on_read() {
    // Pre-0.6 layout: $BOOM_HOME/channels.json.
    let dir = tempfile::tempdir().expect("tempdir");
    let legacy = serde_json::json!({
        "channels": {
            "telegram": {"token": GOOD_TOKEN, "bot_username": "oldbot", "connected_at": "2026-01-01T00:00:00"}
        }
    });
    fs::write(
        dir.path().join("channels.json"),
        serde_json::to_string_pretty(&legacy).unwrap(),
    )
    .unwrap();
    let reg = FileChannelRegistry::with_base_dir_and_api(
        dir.path().to_path_buf(),
        "http://127.0.0.1:1".to_string(),
    );
    // Legacy entry is visible without any new file.
    assert_eq!(reg.info("telegram").status, "connected");
    assert_eq!(reg.info("telegram").detail.as_deref(), Some("@oldbot"));
    // Disconnect scrubs the legacy entry too.
    reg.disconnect("telegram").expect("disconnect");
    assert_eq!(reg.info("telegram").status, "not-configured");
    let raw = fs::read_to_string(dir.path().join("channels.json")).unwrap();
    let v: Value = serde_json::from_str(&raw).unwrap();
    assert!(v["channels"].get("telegram").is_none());
}

#[tokio::test]
async fn connect_does_not_persist_rejected_token() {
    let (base, _handle) = mock_server(
        401,
        r#"{"ok":false,"error_code":401,"description":"Unauthorized"}"#,
    )
    .await;
    let (dir, reg) = test_registry(&base);
    let err = reg.connect("telegram", GOOD_TOKEN).await.unwrap_err();
    assert_eq!(err.status, 502, "msg: {}", err.message);
    assert!(!err.message.contains("TESTTOKEN"), "msg: {}", err.message);
    assert_eq!(reg.info("telegram").status, "not-configured");
    assert!(
        !dir.path().join("channels").join("telegram.json").exists(),
        "rejected token must not be saved"
    );
}

#[tokio::test]
async fn disconnect_removes_token_and_is_idempotent() {
    let (base, _handle) = mock_server(
        200,
        r#"{"ok":true,"result":{"id":1,"first_name":"T","username":"testbot"}}"#,
    )
    .await;
    let (dir, reg) = test_registry(&base);
    reg.connect("telegram", GOOD_TOKEN).await.expect("connect");
    reg.disconnect("telegram").expect("disconnect");
    assert_eq!(reg.info("telegram").status, "not-configured");
    assert!(!dir.path().join("channels").join("telegram.json").exists());
    // Second disconnect still succeeds.
    reg.disconnect("telegram").expect("idempotent disconnect");
    // Disconnecting an unconnected but supported channel still succeeds.
    reg.disconnect("slack").expect("idempotent disconnect");
    // Feishu is a real channel now: disconnect is idempotent too.
    reg.disconnect("feishu").expect("idempotent disconnect");
}

#[tokio::test]
async fn test_without_token_fails_clearly() {
    let (_dir, reg) = test_registry("http://127.0.0.1:1");
    let err = reg
        .test("telegram", Some("123"), None)
        .await
        .unwrap_err();
    assert_eq!(err.status, 400);
    assert!(err.message.contains("chưa được kết nối"), "msg: {}", err.message);
}

#[tokio::test]
async fn test_verifies_token_when_no_chat_id() {
    // connect() and test() each make one request → two connections.
    let (base, _handle) = mock_server_n(
        200,
        r#"{"ok":true,"result":{"id":1,"first_name":"T","username":"testbot"}}"#,
        2,
    )
    .await;
    let (_dir, reg) = test_registry(&base);
    reg.connect("telegram", GOOD_TOKEN).await.expect("connect");
    let msg = reg.test("telegram", None, None).await.expect("test");
    assert!(msg.contains("@testbot"), "msg: {msg}");
}

#[tokio::test]
async fn test_sends_message_when_chat_id_given() {
    // One mock server handles getMe (connect) then sendMessage (test).
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut bodies = Vec::new();
        for _ in 0..2 {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut req: Vec<u8> = Vec::new();
            let mut buf = vec![0u8; 8192];
            let header_end = loop {
                let n = sock.read(&mut buf).await.expect("read");
                if n == 0 {
                    break None;
                }
                req.extend_from_slice(&buf[..n]);
                if let Some(pos) = mock::find_header_end(&req) {
                    break Some(pos);
                }
            };
            let body = if let Some(end) = header_end {
                let headers = String::from_utf8_lossy(&req[..end]).into_owned();
                let len = headers
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        (k.trim().eq_ignore_ascii_case("content-length"))
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while req.len() < end + len {
                    let n = sock.read(&mut buf).await.expect("read body");
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..n]);
                }
                String::from_utf8_lossy(&req[end..]).into_owned()
            } else {
                String::new()
            };
            bodies.push(body);
            let payload = if bodies.len() == 1 {
                r#"{"ok":true,"result":{"id":1,"first_name":"T","username":"testbot"}}"#
            } else {
                r#"{"ok":true,"result":{"message_id":7}}"#
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            sock.write_all(resp.as_bytes()).await.expect("write");
        }
        bodies
    });
    let base = format!("http://{addr}");
    let (_dir, reg) = test_registry(&base);
    reg.connect("telegram", GOOD_TOKEN).await.expect("connect");
    let msg = reg
        .test("telegram", Some("12345"), Some("ping"))
        .await
        .expect("test send");
    assert!(msg.contains("12345"), "msg: {msg}");
    let bodies = server.await.expect("server task");
    assert_eq!(bodies.len(), 2);
    let send_body: Value = serde_json::from_str(&bodies[1]).expect("send body JSON");
    assert_eq!(send_body["chat_id"], Value::String("12345".to_string()));
    assert_eq!(send_body["text"], Value::String("ping".to_string()));
}

// -- discord registry flow -------------------------------------------

#[tokio::test]
async fn discord_connect_verify_send_poll() {
    // verify(connect) → verify(test) → send(test) → poll.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut paths = Vec::new();
        for _ in 0..4 {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut req: Vec<u8> = Vec::new();
            let mut buf = vec![0u8; 8192];
            loop {
                let n = sock.read(&mut buf).await.expect("read");
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                if mock::find_header_end(&req).is_some() {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&req).into_owned();
            paths.push(text.lines().next().unwrap_or("").to_string());
            let payload = match paths.len() {
                1 | 2 => r#"{"id":"111","username":"boomi","global_name":"Boomi"}"#,
                3 => r#"{"id":"222","content":"hi"}"#,
                _ => r#"[{"id":"222","channel_id":"9","author":{"username":"boomi"},"content":"hi","timestamp":"2026-10-17T07:00:00+00:00"}]"#,
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            sock.write_all(resp.as_bytes()).await.expect("write");
        }
        paths
    });
    let base = format!("http://{addr}");
    let (_dir, reg) = test_registry_all(&base);
    let info = reg.connect("discord", "DISCORDTOKEN").await.expect("connect");
    assert_eq!(info.bot_username.as_deref(), Some("boomi"));
    assert!(reg.info("discord").detail.as_deref() == Some("@boomi"));
    let msg = reg.test("discord", None, None).await.expect("verify");
    assert!(msg.contains("@boomi"), "msg: {msg}");
    let sent = reg
        .test("discord", Some("9"), Some("hi"))
        .await
        .expect("send");
    assert!(sent.contains("222"), "sent: {sent}");
    let updates = reg
        .poll_updates("discord", Some("9"), None)
        .await
        .expect("poll");
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].id, "222");
    assert_eq!(updates[0].chat_id, "9");
    let paths = server.await.expect("server task");
    assert!(paths[0].starts_with("GET /users/@me "), "p: {}", paths[0]);
    assert!(paths[2].starts_with("POST /channels/9/messages "), "p: {}", paths[2]);
    assert!(
        paths[3].starts_with("GET /channels/9/messages?limit=50 "),
        "p: {}",
        paths[3]
    );
}

#[tokio::test]
async fn discord_poll_requires_channel_id() {
    let (base, _handle) = mock_server(
        200,
        r#"{"id":"111","username":"boomi"}"#,
    )
    .await;
    let (_dir, reg) = test_registry_all(&base);
    reg.connect("discord", "DISCORDTOKEN").await.expect("connect");
    let err = reg.poll_updates("discord", None, None).await.unwrap_err();
    assert_eq!(err.status, 400);
    assert!(err.message.contains("channel id"), "msg: {}", err.message);
}

#[tokio::test]
async fn discord_connect_rejected_token_not_saved() {
    let (base, _handle) = mock_server(
        401,
        r#"{"message":"401: Unauthorized","code":0}"#,
    )
    .await;
    let (dir, reg) = test_registry_all(&base);
    let err = reg.connect("discord", "BADTOKEN").await.unwrap_err();
    assert_eq!(err.status, 502);
    assert!(!err.message.contains("BADTOKEN"), "msg: {}", err.message);
    assert!(!dir.path().join("channels").join("discord.json").exists());
}

// -- messenger registry flow ------------------------------------------

#[tokio::test]
async fn messenger_connect_verify_send() {
    // verify(connect) → verify(test) → send(test).
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut paths = Vec::new();
        for _ in 0..3 {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut req: Vec<u8> = Vec::new();
            let mut buf = vec![0u8; 8192];
            loop {
                let n = sock.read(&mut buf).await.expect("read");
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                if mock::find_header_end(&req).is_some() {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&req).into_owned();
            paths.push(text.lines().next().unwrap_or("").to_string());
            let payload = match paths.len() {
                1 | 2 => r#"{"id":"987","name":"Boom Page"}"#,
                _ => r#"{"recipient_id":"111","message_id":"mid.1"}"#,
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            sock.write_all(resp.as_bytes()).await.expect("write");
        }
        paths
    });
    let base = format!("http://{addr}");
    let (_dir, reg) = test_registry_all(&base);
    let info = reg.connect("messenger", "PAGETOKEN").await.expect("connect");
    assert!(info.message.contains("Boom Page"), "msg: {}", info.message);
    let msg = reg.test("messenger", None, None).await.expect("verify");
    assert!(msg.contains("Boom Page"), "msg: {msg}");
    let sent = reg
        .test("messenger", Some("111"), Some("hi"))
        .await
        .expect("send");
    assert!(sent.contains("mid.1"), "sent: {sent}");
    let paths = server.await.expect("server task");
    assert!(paths[0].starts_with("GET /me?fields=id,name&access_token="), "p: {}", paths[0]);
    assert!(paths[2].starts_with("POST /me/messages?access_token="), "p: {}", paths[2]);
}

#[tokio::test]
async fn messenger_poll_drains_webhook_queue() {
    let (base, _handle) = mock_server(
        200,
        r#"{"id":"987","name":"P"}"#,
    )
    .await;
    let (_dir, reg) = test_registry_all(&base);
    reg.connect("messenger", "PAGETOKEN").await.expect("connect");
    // Empty queue → empty result (no more fake 501).
    let msgs = reg.poll_updates("messenger", None, None).await.expect("poll");
    assert!(msgs.is_empty());
    // Push via webhook → poll drains.
    reg.push_webhook_messages(
        "messenger",
        vec![InboundMessage {
            id: "mid.1".to_string(),
            chat_id: "USER1".to_string(),
            sender: Some("USER1".to_string()),
            text: "hello".to_string(),
            ts: None,
            language_code: None,
            image_file_id: None,
            images: Vec::new(),
            sender_is_bot: false,
        }],
    );
    let msgs = reg.poll_updates("messenger", None, None).await.expect("poll");
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].text, "hello");
    // Queue drained — second poll is empty.
    let msgs = reg.poll_updates("messenger", None, None).await.expect("poll");
    assert!(msgs.is_empty());
}

#[tokio::test]
async fn slack_poll_is_honest_501_not_unsupported() {
    let (base, _handle) = mock_server(
        200,
        r#"{"ok":true,"user_id":"U1","team":"T"}"#,
    )
    .await;
    let (_dir, reg) = test_registry_all(&base);
    reg.connect("slack", "xoxb-test").await.expect("connect");
    let err = reg.poll_updates("slack", None, None).await.unwrap_err();
    // 501 with webhook guidance — NOT a fake "unsupported".
    assert_eq!(err.status, 501);
    assert!(err.message.contains("Socket Mode"), "msg: {}", err.message);
    assert!(!err.message.contains("chưa hỗ trợ"), "msg: {}", err.message);
}

#[tokio::test]
async fn telegram_poll_returns_updates() {
    // Pre-seed the credential file so poll() never calls getMe; the
    // single canned response is getUpdates-shaped.
    let dir = tempfile::tempdir().expect("tempdir");
    let stored = serde_json::json!({"token": GOOD_TOKEN, "connected_at": "t"});
    let chdir = dir.path().join("channels");
    fs::create_dir_all(&chdir).unwrap();
    fs::write(
        chdir.join("telegram.json"),
        serde_json::to_string_pretty(&stored).unwrap(),
    )
    .unwrap();
    let (base, handle) = mock_server(
        200,
        r#"{"ok":true,"result":[{"update_id":5,"message":{"message_id":1,"from":{"id":2,"first_name":"A"},"chat":{"id":9},"date":1,"text":"yo"}}]}"#,
    )
    .await;
    let reg = FileChannelRegistry::with_base_dir_and_api(
        dir.path().to_path_buf(),
        base.clone(),
    );
    let msgs = reg
        .poll_updates("telegram", None, Some("4"))
        .await
        .expect("poll");
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].id, "5");
    assert_eq!(msgs[0].chat_id, "9");
    assert_eq!(msgs[0].text, "yo");
    let reqs = handle.await.expect("server task");
    assert!(
        reqs[0].contains("getUpdates?timeout=0&offset=4"),
        "req: {}",
        reqs[0]
    );
}

#[tokio::test]
async fn telegram_poll_downloads_photo_into_images() {
    // Pre-seed credentials (no getMe), then serve by path: getUpdates
    // returns a photo-only message, getFile resolves its path, and the
    // file endpoint returns the image bytes. The poll must surface the
    // message WITH the downloaded image — photo messages used to be
    // dropped entirely for having no text.
    let dir = tempfile::tempdir().expect("tempdir");
    let stored = serde_json::json!({"token": GOOD_TOKEN, "connected_at": "t"});
    let chdir = dir.path().join("channels");
    fs::create_dir_all(&chdir).unwrap();
    fs::write(
        chdir.join("telegram.json"),
        serde_json::to_string_pretty(&stored).unwrap(),
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut seen: Vec<String> = Vec::new();
        for _ in 0..3 {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut req: Vec<u8> = Vec::new();
            let mut buf = vec![0u8; 8192];
            let header_end = loop {
                let n = sock.read(&mut buf).await.expect("read");
                if n == 0 {
                    break None;
                }
                req.extend_from_slice(&buf[..n]);
                if let Some(pos) = mock::find_header_end(&req) {
                    break Some(pos);
                }
            };
            let Some(end) = header_end else { break };
            let headers = String::from_utf8_lossy(&req[..end]).into_owned();
            let len = headers
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    (k.trim().eq_ignore_ascii_case("content-length"))
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            while req.len() < end + len {
                let n = sock.read(&mut buf).await.expect("read body");
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
            }
            let first_line = headers.lines().next().unwrap_or("").to_string();
            seen.push(first_line.clone());
            let (ctype, payload): (&str, Vec<u8>) = if first_line.contains("getUpdates") {
                (
                    "application/json",
                    br#"{"ok":true,"result":[{"update_id":7,"message":{"message_id":3,"from":{"id":2,"first_name":"A"},"chat":{"id":9},"date":1,"photo":[{"file_id":"small1","width":90},{"file_id":"big1","width":800}]}}]}"#
                        .to_vec(),
                )
            } else if first_line.contains("getFile") {
                (
                    "application/json",
                    br#"{"ok":true,"result":{"file_id":"big1","file_path":"photos/file_1.jpg"}}"#
                        .to_vec(),
                )
            } else if first_line.contains("/file/bot") {
                ("image/jpeg", b"\xff\xd8\xff\xe0FAKEJPEG".to_vec())
            } else {
                ("application/json", br#"{"ok":false}"#.to_vec())
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            sock.write_all(head.as_bytes()).await.expect("write head");
            sock.write_all(&payload).await.expect("write body");
        }
        seen
    });
    let reg = FileChannelRegistry::with_base_dir_and_api(
        dir.path().to_path_buf(),
        format!("http://{addr}"),
    );
    let msgs = reg
        .poll_updates("telegram", None, None)
        .await
        .expect("poll");
    assert_eq!(msgs.len(), 1, "photo-only message must not be dropped");
    assert_eq!(msgs[0].text, "");
    assert_eq!(msgs[0].images.len(), 1, "photo downloaded into images");
    assert_eq!(msgs[0].images[0].mime, "image/jpeg");
    // base64 of the served bytes b"\xff\xd8\xff\xe0FAKEJPEG".
    assert_eq!(msgs[0].images[0].data_base64, "/9j/4EZBS0VKUEVH");
    assert!(
        msgs[0].image_file_id.is_none(),
        "file id is resolved at poll time, never leaked to consumers"
    );
    let seen = server.await.expect("server task");
    assert!(seen[0].contains("getUpdates"), "seen: {seen:?}");
    assert!(seen[1].contains("getFile"), "seen: {seen:?}");
    assert!(seen[2].contains("/file/bot"), "seen: {seen:?}");
}

#[test]
fn channel_ids_mirror_known_channels() {
    let (_dir, reg) = test_registry("http://127.0.0.1:1");
    let ids = reg.channel_ids();
    assert_eq!(
        ids,
        vec![
            "telegram", "discord", "slack", "whatsapp", "line", "feishu", "zalo", "messenger"
        ]
    );
}

#[test]
fn safe_filename_rejects_traversal() {
    assert_eq!(safe_filename("telegram"), Some("telegram.json".to_string()));
    assert!(safe_filename("../evil").is_none());
    assert!(safe_filename("a/b").is_none());
    assert!(safe_filename("").is_none());
}

// ---------------- Messenger OAuth login flow ----------------

/// Path-routing mock for the OAuth flow:
/// - `GET /oauth/access_token` → user token
/// - `GET /me/accounts` → one page with a page token
/// - `GET /me?` → page identity (the connect-time verify)
async fn oauth_mock_server() -> (String, tokio::task::JoinHandle<Vec<String>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock server");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        let mut requests = Vec::new();
        for _ in 0..3 {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut req: Vec<u8> = Vec::new();
            let mut buf = vec![0u8; 8192];
            loop {
                let n = sock.read(&mut buf).await.expect("read");
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                if mock::find_header_end(&req).is_some() {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&req).into_owned();
            requests.push(text.clone());
            let body = if text.contains("GET /oauth/access_token") {
                r#"{"access_token":"USERTOKEN","token_type":"bearer"}"#
            } else if text.contains("GET /me/accounts") {
                r#"{"data":[{"id":"987","name":"Boom Page","access_token":"PAGETOKEN"}]}"#
            } else {
                r#"{"id":"987","name":"Boom Page"}"#
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.expect("write");
        }
        requests
    });
    (format!("http://{addr}"), handle)
}

fn oauth_test_registry(base: &str) -> (tempfile::TempDir, FileChannelRegistry) {
    let dir = tempfile::tempdir().expect("tempdir");
    let reg = FileChannelRegistry::with_base_dir_and_apis(
        dir.path().to_path_buf(),
        "http://127.0.0.1:1".to_string(),
        "http://127.0.0.1:1".to_string(),
        base.to_string(),
        "http://127.0.0.1:1".to_string(),
        "http://127.0.0.1:1".to_string(),
        "http://127.0.0.1:1".to_string(),
        "http://127.0.0.1:1".to_string(),
    );
    (dir, reg)
}

#[test]
fn oauth_config_roundtrip() {
    let (dir, reg) = test_registry("http://127.0.0.1:1");
    assert!(reg.messenger_oauth_config().is_none());
    reg.save_messenger_oauth_config("123456", "s3cr3t")
        .expect("save");
    let cfg = reg.messenger_oauth_config().expect("load");
    assert_eq!(cfg.app_id, "123456");
    assert_eq!(cfg.app_secret, "s3cr3t");
    assert!(dir.path().join("channels").join("messenger_oauth.json").exists());
    // Reload from disk on a fresh registry.
    let reg2 = FileChannelRegistry::with_base_dir(dir.path().to_path_buf());
    assert_eq!(
        reg2.messenger_oauth_config().expect("reload").app_id,
        "123456"
    );
}

#[test]
fn oauth_config_rejects_empty() {
    let (_dir, reg) = test_registry("http://127.0.0.1:1");
    assert!(reg.save_messenger_oauth_config("", "x").is_err());
    assert!(reg.save_messenger_oauth_config("123", "").is_err());
    assert!(reg.messenger_oauth_config().is_none());
}

#[cfg(unix)]
#[test]
fn oauth_config_file_is_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, reg) = test_registry("http://127.0.0.1:1");
    reg.save_messenger_oauth_config("123", "s3cr3t").expect("save");
    let mode = fs::metadata(dir.path().join("channels").join("messenger_oauth.json"))
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "oauth config must be 0600");
}

#[test]
fn oauth_start_requires_config() {
    let (_dir, reg) = test_registry("http://127.0.0.1:1");
    let err = reg
        .messenger_oauth_start("http://localhost:18080/api/channels/messenger/oauth/callback")
        .unwrap_err();
    assert_eq!(err.status, 400);
}

#[test]
fn oauth_start_returns_login_url_with_single_use_state() {
    let (_dir, reg) = test_registry("http://127.0.0.1:1");
    reg.save_messenger_oauth_config("123456", "s3cr3t").expect("save");
    let redirect = "http://localhost:18080/api/channels/messenger/oauth/callback";
    let url = reg.messenger_oauth_start(redirect).expect("start");
    assert!(url.contains("https://www.facebook.com/"), "url: {url}");
    assert!(url.contains("client_id=123456"), "url: {url}");
    assert!(url.contains("redirect_uri=http%3A%2F%2Flocalhost%3A18080"), "url: {url}");
    // A state was minted and stored.
    let states = reg.oauth_states.lock().expect("lock");
    assert_eq!(states.len(), 1);
}

#[tokio::test]
async fn oauth_callback_rejects_unknown_state_without_network() {
    let (_dir, reg) = test_registry("http://127.0.0.1:1");
    reg.save_messenger_oauth_config("123", "s3cr3t").expect("save");
    let err = reg
        .messenger_oauth_callback("code", "nope", "http://localhost:1/cb")
        .await
        .unwrap_err();
    assert_eq!(err.status, 400);
}

#[tokio::test]
async fn oauth_callback_full_flow_connects_page() {
    let (base, handle) = oauth_mock_server().await;
    let (_dir, reg) = oauth_test_registry(&base);
    reg.save_messenger_oauth_config("123456", "s3cr3t").expect("save");
    let redirect = "http://localhost:18080/api/channels/messenger/oauth/callback";
    let url = reg.messenger_oauth_start(redirect).expect("start");
    // Pull the minted state out of the URL.
    let state = url
        .split("state=")
        .nth(1)
        .expect("state in url")
        .split('&')
        .next()
        .expect("state value")
        .to_string();
    let page_name = reg
        .messenger_oauth_callback("thecode", &state, redirect)
        .await
        .expect("callback");
    assert_eq!(page_name, "Boom Page");
    assert_eq!(reg.info("messenger").status, "connected");
    // State is single-use: replaying fails.
    let replay = reg
        .messenger_oauth_callback("thecode", &state, redirect)
        .await
        .unwrap_err();
    assert_eq!(replay.status, 400);
    let reqs = handle.await.expect("server task");
    assert_eq!(reqs.len(), 3, "exchange + accounts + verify");
    assert!(reqs[0].contains("GET /oauth/access_token"), "req: {}", reqs[0]);
    assert!(reqs[1].contains("GET /me/accounts"), "req: {}", reqs[1]);
}
// -- StoredChannel risk-ack fields (BBP P2, additive) -------------------

#[test]
fn stored_channel_risk_fields_legacy_round_trip_byte_stable() {
    // A legacy file without the risk fields parses with the ack
    // unset, and re-serializing must NOT grow the new keys — the
    // same byte-stability rule as account_id/secrets.
    let legacy = r#"{"token":"123456:TESTTOKEN","bot_username":"mybot","connected_at":"2026-10-17T10:00:00"}"#;
    let ch: StoredChannel = serde_json::from_str(legacy).expect("legacy JSON parses");
    assert!(!ch.risk_acknowledged);
    assert_eq!(ch.risk_acknowledged_at, None);
    let out = serde_json::to_string(&ch).expect("serialize");
    assert!(!out.contains("risk_acknowledged"), "serialized: {out}");
}

#[test]
fn stored_channel_risk_fields_round_trip_when_set() {
    let text = r#"{"token":"t","connected_at":"2026-10-28T00:00:00","risk_acknowledged":true,"risk_acknowledged_at":"2026-10-28T01:02:03"}"#;
    let ch: StoredChannel = serde_json::from_str(text).expect("parses");
    assert!(ch.risk_acknowledged);
    assert_eq!(ch.risk_acknowledged_at.as_deref(), Some("2026-10-28T01:02:03"));
    let out = serde_json::to_string(&ch).expect("serialize");
    let back: StoredChannel = serde_json::from_str(&out).expect("round trip");
    assert!(back.risk_acknowledged);
    assert_eq!(back.risk_acknowledged_at.as_deref(), Some("2026-10-28T01:02:03"));
}

#[test]
fn registry_risk_ack_whatsapp_creates_persists_and_revokes() {
    let (dir, reg) = test_registry("http://127.0.0.1:1");
    // Nothing stored yet.
    assert!(!reg.risk_ack("whatsapp-personal").acknowledged);
    // The ack is step 1 of the whatsapp connect flow: it creates
    // the config file before any credential exists.
    let ack = reg
        .set_risk_ack("whatsapp-personal", true)
        .expect("ack whatsapp-personal");
    assert!(ack.acknowledged);
    assert!(ack.acknowledged_at.is_some());
    assert!(reg.risk_ack("whatsapp-personal").acknowledged);
    let value = read_channel_json(&dir, "whatsapp-personal");
    assert_eq!(value["risk_acknowledged"], true);
    assert!(value["risk_acknowledged_at"].is_string());
    // The created file resolves through the token-gated loaders
    // (placeholder token), so binding + supervisor gates can see it.
    assert!(reg.binding("whatsapp-personal").bot_id.is_none());
    // Revoking removes the keys entirely (legacy shape restored).
    let ack = reg
        .set_risk_ack("whatsapp-personal", false)
        .expect("revoke");
    assert!(!ack.acknowledged);
    assert_eq!(ack.acknowledged_at, None);
    assert!(!reg.risk_ack("whatsapp-personal").acknowledged);
    let value = read_channel_json(&dir, "whatsapp-personal");
    assert!(value.get("risk_acknowledged").is_none(), "file: {value}");
    assert!(value.get("risk_acknowledged_at").is_none(), "file: {value}");
}

#[test]
fn registry_risk_ack_unknown_channel_is_404_and_unconnected_is_400() {
    let (_dir, reg) = test_registry("http://127.0.0.1:1");
    // Same convention as set_binding: unknown id → 404.
    let err = reg.set_risk_ack("no-such-channel", true).unwrap_err();
    assert_eq!(err.status, 404);
    // A known legacy channel with no connection: connect first.
    let err = reg.set_risk_ack("telegram", true).unwrap_err();
    assert_eq!(err.status, 400);
}

#[test]
fn registry_set_channel_secret_merges_only_the_named_secret() {
    let (dir, reg) = test_registry("http://127.0.0.1:1");
    write_channel_file(
        &dir,
        "slack",
        r#"{"token":"xoxb-TESTTOKEN","bot_id":"bot-1","secrets":{"other":"keep-me"}}"#,
    );
    reg.set_channel_secret("slack", "app_token", "xapp-TESTTOKEN")
        .expect("set app_token");
    // Raw-JSON merge: token, other fields and OTHER secrets survive.
    let value = read_channel_json(&dir, "slack");
    assert_eq!(value["token"], "xoxb-TESTTOKEN");
    assert_eq!(value["bot_id"], "bot-1");
    assert_eq!(value["secrets"]["other"], "keep-me");
    assert_eq!(value["secrets"]["app_token"], "xapp-TESTTOKEN");
    // And the typed load path sees both tokens.
    let stored = load_stored_channel_from(dir.path(), "slack").expect("stored slack");
    assert_eq!(stored.token, "xoxb-TESTTOKEN");
    assert_eq!(stored.secret("app_token"), Some("xapp-TESTTOKEN"));
}

#[test]
fn registry_set_channel_secret_unknown_is_404_and_unconnected_is_400() {
    let (_dir, reg) = test_registry("http://127.0.0.1:1");
    let err = reg
        .set_channel_secret("no-such-channel", "app_token", "xapp-X")
        .unwrap_err();
    assert_eq!(err.status, 404);
    let err = reg
        .set_channel_secret("slack", "app_token", "xapp-X")
        .unwrap_err();
    assert_eq!(err.status, 400, "connect first: {}", err.message);
    let err = reg
        .set_channel_secret("slack", "app_token", "  ")
        .unwrap_err();
    assert_eq!(err.status, 400, "empty value refused: {}", err.message);
}

#[test]
fn registry_risk_ack_preserves_existing_config_fields() {
    let (dir, reg) = test_registry("http://127.0.0.1:1");
    write_channel_file(
        &dir,
        "telegram",
        r#"{"token":"123456:TESTTOKEN","bot_username":"mybot","connected_at":"2026-10-17T10:00:00","bot_id":"bot-1","auto_reply":true}"#,
    );
    reg.set_risk_ack("telegram", true).expect("ack telegram");
    // Raw-JSON merge: only the risk keys were touched.
    let value = read_channel_json(&dir, "telegram");
    assert_eq!(value["token"], "123456:TESTTOKEN");
    assert_eq!(value["bot_username"], "mybot");
    assert_eq!(value["bot_id"], "bot-1");
    assert_eq!(value["auto_reply"], true);
    assert_eq!(value["risk_acknowledged"], true);
    assert!(reg.risk_ack("telegram").acknowledged);
}

// -- feishu registry flow ------------------------------------------------

/// One canned body satisfying both calls of a Feishu verify/send
/// sequence (tenant token + bot info + send data in one payload).
const FEISHU_COMBINED_BODY: &str = r#"{"code":0,"msg":"success","tenant_access_token":"t-mock-token","expire":7200,"bot":{"app_name":"Boomi","open_id":"ou_bot123"},"data":{"message_id":"om_sent1"}}"#;

fn feishu_registry(base: &str) -> (tempfile::TempDir, FileChannelRegistry) {
    let (dir, reg) = test_registry_all(base);
    (dir, reg.with_feishu_api(base.to_string()))
}

#[tokio::test]
async fn feishu_connect_feishu_verifies_then_persists_pair_and_secrets() {
    // verify = tenant token + bot info → two requests.
    let (base, _handle) = mock::mock_server_n(200, FEISHU_COMBINED_BODY, 2).await;
    let (dir, reg) = feishu_registry(&base);
    let info = reg
        .connect_feishu(
            "cli_test_app",
            "app-secret-1",
            Some("verify-token-1"),
            Some("encrypt-key-1"),
        )
        .await
        .expect("connect_feishu");
    assert_eq!(info.bot_username.as_deref(), Some("Boomi"));
    let status = reg.info("feishu");
    assert_eq!(status.status, "connected");
    assert_eq!(status.detail.as_deref(), Some("@Boomi"));
    // Stored shape: token := app_secret; the rest lives in secrets.
    let stored = read_channel_json(&dir, "feishu");
    assert_eq!(stored["token"], "app-secret-1");
    assert_eq!(stored["bot_username"], "Boomi");
    assert_eq!(stored["secrets"]["app_id"], "cli_test_app");
    assert_eq!(stored["secrets"]["verification_token"], "verify-token-1");
    assert_eq!(stored["secrets"]["encrypt_key"], "encrypt-key-1");
    // The webhook secret accessors read the same values back.
    assert_eq!(
        reg.channel_secret("feishu", "app_id").as_deref(),
        Some("cli_test_app")
    );
    assert_eq!(
        reg.channel_secret("feishu", "verification_token").as_deref(),
        Some("verify-token-1")
    );
    assert_eq!(
        reg.channel_secret("feishu", "encrypt_key").as_deref(),
        Some("encrypt-key-1")
    );
    // Neither credential ever appears in the connect result.
    assert!(!info.message.contains("app-secret-1"));
}

#[tokio::test]
async fn feishu_connect_rejected_credentials_are_never_saved() {
    let (base, _handle) = mock::mock_server(
        200,
        r#"{"code":10003,"msg":"invalid param"}"#,
    )
    .await;
    let (dir, reg) = feishu_registry(&base);
    let err = reg
        .connect_feishu("cli_test_app", "bad-secret", None, None)
        .await
        .unwrap_err();
    assert_eq!(err.status, 502, "msg: {}", err.message);
    assert!(!err.message.contains("bad-secret"), "msg: {}", err.message);
    assert_eq!(reg.info("feishu").status, "not-configured");
    assert!(
        !dir.path().join("channels").join("feishu.json").exists(),
        "rejected credential must not be saved"
    );
}

#[tokio::test]
async fn feishu_legacy_composite_connect_splits_on_first_colon() {
    let (base, _handle) = mock::mock_server_n(200, FEISHU_COMBINED_BODY, 2).await;
    let (dir, reg) = feishu_registry(&base);
    // The app_secret itself contains a colon: split on the FIRST one.
    let info = reg
        .connect("feishu", "cli_test_app:sec:ret")
        .await
        .expect("composite connect");
    assert_eq!(info.bot_username.as_deref(), Some("Boomi"));
    let stored = read_channel_json(&dir, "feishu");
    assert_eq!(stored["token"], "sec:ret");
    assert_eq!(stored["secrets"]["app_id"], "cli_test_app");
    // The legacy path stores no webhook secrets.
    assert!(stored["secrets"].get("verification_token").is_none());
}

#[tokio::test]
async fn feishu_poll_drains_webhook_queue() {
    let (base, _handle) = mock::mock_server_n(200, FEISHU_COMBINED_BODY, 2).await;
    let (_dir, reg) = feishu_registry(&base);
    reg.connect_feishu("cli_test_app", "app-secret-1", Some("vt"), None)
        .await
        .expect("connect");
    let msgs = reg.poll_updates("feishu", None, None).await.expect("poll");
    assert!(msgs.is_empty());
    reg.push_webhook_messages(
        "feishu",
        vec![InboundMessage {
            id: "om_1".to_string(),
            chat_id: "oc_chat1".to_string(),
            sender: Some("ou_user1".to_string()),
            text: "hello".to_string(),
            ts: None,
            language_code: None,
            image_file_id: None,
            images: Vec::new(),
            sender_is_bot: false,
        }],
    );
    let msgs = reg.poll_updates("feishu", None, None).await.expect("poll");
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].text, "hello");
    let msgs = reg.poll_updates("feishu", None, None).await.expect("poll");
    assert!(msgs.is_empty(), "queue must be drained");
}

#[tokio::test]
async fn feishu_stage_app_id_is_partial_state_not_a_connection() {
    let (_dir, reg) = feishu_registry("http://127.0.0.1:1");
    reg.feishu_stage_app_id("cli_staged").expect("stage");
    // Staged but NOT connected: no token exists yet.
    assert_eq!(reg.info("feishu").status, "not-configured");
    assert_eq!(
        reg.channel_secret("feishu", "app_id").as_deref(),
        Some("cli_staged")
    );
    assert!(reg.channel_token("feishu").is_err());
}

#[test]
fn feishu_connected_detail_discloses_missing_verification_token() {
    // Connected WITHOUT a verification token (legacy composite
    // connect shape): status stays "connected" (disclosure only —
    // connecting is not blocked), but the detail must disclose that
    // inbound is not armed, because the fail-closed webhook 401s
    // every event in this state.
    let (dir, reg) = feishu_registry("http://127.0.0.1:1");
    write_channel_file(
        &dir,
        "feishu",
        r#"{"token":"app-secret-1","bot_username":"Boomi","connected_at":"2026-11-02T00:00:00","secrets":{"app_id":"cli_test_app"}}"#,
    );
    let status = reg.info("feishu");
    assert_eq!(status.status, "connected");
    assert_eq!(
        status.detail.as_deref(),
        Some("@Boomi — add the Verification Token to receive messages")
    );

    // An empty / whitespace-only token counts as missing too.
    write_channel_file(
        &dir,
        "feishu",
        r#"{"token":"app-secret-1","bot_username":"Boomi","connected_at":"2026-11-02T00:00:00","secrets":{"app_id":"cli_test_app","verification_token":"  "}}"#,
    );
    assert_eq!(
        reg.info("feishu").detail.as_deref(),
        Some("@Boomi — add the Verification Token to receive messages")
    );

    // With a token stored, the detail is exactly as before.
    write_channel_file(
        &dir,
        "feishu",
        r#"{"token":"app-secret-1","bot_username":"Boomi","connected_at":"2026-11-02T00:00:00","secrets":{"app_id":"cli_test_app","verification_token":"verify-token-1"}}"#,
    );
    let status = reg.info("feishu");
    assert_eq!(status.status, "connected");
    assert_eq!(status.detail.as_deref(), Some("@Boomi"));
}
