use super::*;

// Serialize tests that mutate process-global env vars.

struct EnvGuard {
    saved: Vec<(String, Option<String>)>,
}

impl EnvGuard {
    fn set(pairs: &[(&str, &str)]) -> Self {
        let saved = pairs
            .iter()
            .map(|(k, _)| (k.to_string(), std::env::var(k).ok()))
            .collect();
        for (k, v) in pairs {
            std::env::set_var(k, v);
        }
        EnvGuard { saved }
    }
    fn unset(keys: &[&str]) -> Self {
        let saved = keys
            .iter()
            .map(|k| (k.to_string(), std::env::var(k).ok()))
            .collect();
        for k in keys {
            std::env::remove_var(k);
        }
        EnvGuard { saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, v) in &self.saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
    }
}

/// Point DIAS_HOME at an empty temp dir so token lookups see "not
/// connected" deterministically. Assumes `super::` helpers read
/// `$DIAS_HOME/connectors/social.json`.
fn isolated_home() -> (tempfile::TempDir, EnvGuard) {
    let dir = tempfile::tempdir().expect("tempdir");
    let guard = EnvGuard::set(&[("DIAS_HOME", dir.path().to_str().unwrap())]);
    (dir, guard)
}

fn no_token_env() -> EnvGuard {
    EnvGuard::unset(&["DIAS_META_ACCESS_TOKEN"])
}

#[test]
fn connector_identity() {
    let c = SocialConnector::new();
    assert_eq!(c.id(), "social");
    assert_eq!(c.name(), "Social (Meta)");
    assert_eq!(c.auth_kind(), "oauth2");
    assert!(!c.description().is_empty());
}

#[tokio::test]
async fn connect_url_shape() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let _guard = EnvGuard::set(&[("DIAS_META_CLIENT_ID", "test-app-123")]);
    let url = SocialConnector::new()
        .connect_url()
        .expect("connect_url with env client id");
    assert!(
        url.starts_with("https://www.facebook.com/v18.0/dialog/oauth?"),
        "url={url}"
    );
    assert!(url.contains("client_id=test-app-123"), "url={url}");
    assert!(url.contains("response_type=code"), "url={url}");
    assert!(url.contains("redirect_uri="), "url={url}");
    for scope in [
        "pages_read_engagement",
        "pages_manage_posts",
        "instagram_basic",
        "instagram_content_publish",
    ] {
        assert!(url.contains(&urlencode(scope)), "scope {scope} missing in {url}");
    }
}

#[tokio::test]
async fn oauth_authorize_url_uses_given_redirect_and_state() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let _guard = EnvGuard::set(&[("DIAS_META_CLIENT_ID", "test-app-123")]);
    let url = SocialConnector::new()
        .oauth_authorize_url(
            "http://127.0.0.1:18081/api/connectors/social/oauth/callback",
            "state-xyz",
        )
        .expect("authorize url with env client id");
    assert!(
        url.starts_with("https://www.facebook.com/v18.0/dialog/oauth?"),
        "url={url}"
    );
    assert!(url.contains("client_id=test-app-123"), "url={url}");
    // The redirect must be the server callback, byte-encoded — NOT the
    // manual-paste facebook.com default.
    assert!(
        url.contains(
            "redirect_uri=http%3A%2F%2F127.0.0.1%3A18081%2Fapi%2Fconnectors%2Fsocial%2Foauth%2Fcallback"
        ),
        "url={url}"
    );
    assert!(url.contains("&state=state-xyz"), "url={url}");
}

#[test]
fn build_connect_url_includes_state_only_when_given() {
    let with = build_connect_url("app-1", "http://127.0.0.1:9/cb", Some("s1"));
    assert!(with.contains("&state=s1"), "url={with}");
    let without = build_connect_url("app-1", "http://127.0.0.1:9/cb", None);
    assert!(!without.contains("state="), "url={without}");
}

#[tokio::test]
async fn exchange_with_redirect_rejects_empty_code() {
    let mut c = SocialConnector::new();
    let err = c
        .exchange_code_with_redirect("  ", "http://127.0.0.1:9/cb")
        .await
        .unwrap_err();
    assert!(err.contains("authorization code is empty"), "err={err}");
}

#[tokio::test]
async fn connect_link_tool_degrades_honestly_without_server_or_app() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (_dir, _home) = isolated_home();
    let _guard = EnvGuard::unset(&["DIAS_META_CLIENT_ID", "DIAS_META_ACCESS_TOKEN"]);
    // Not connected and no Meta app configured: the tool must fail with
    // honest guidance (missing server port in this process, or the
    // app-not-configured guidance when a port happens to be published
    // by another test) — never mint a dead link.
    let err = SocialConnectLink
        .execute(serde_json::json!({}))
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("not running in this process") || msg.contains("Meta app not configured"),
        "err={msg}"
    );
}

#[test]
fn threads_connect_url_shape() {
    let url = build_threads_connect_url("app-1", "https://example.com/cb");
    assert!(
        url.starts_with("https://www.threads.net/oauth/authorize?"),
        "url={url}"
    );
    assert!(url.contains("client_id=app-1"), "url={url}");
    assert!(url.contains("response_type=code"), "url={url}");
    assert!(url.contains("threads_basic"), "url={url}");
    assert!(url.contains("threads_content_publish"), "url={url}");
    assert!(url.contains("redirect_uri=https%3A%2F%2Fexample.com%2Fcb"), "url={url}");
}

#[tokio::test]
async fn connect_url_errors_without_client_id() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (_dir, _home) = isolated_home(); // no token file to fall back to
    let _guard = EnvGuard::unset(&["DIAS_META_CLIENT_ID", "DIAS_META_ACCESS_TOKEN"]);
    let err = SocialConnector::new().connect_url().unwrap_err();
    assert!(err.contains("DIAS_META_CLIENT_ID"), "err={err}");
}

#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn tools_degrade_honestly_when_not_connected() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (_dir, _home) = isolated_home();
    let _guard = no_token_env();

    let err = SocialProfile
        .execute(serde_json::json!({"provider": "facebook"}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Other(_)), "err={err}");
    assert!(err.to_string().contains("not connected"), "err={err}");

    let err = SocialRead
        .execute(serde_json::json!({"provider": "threads"}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not connected"), "err={err}");

    let err = SocialPost
        .execute(serde_json::json!({"provider": "facebook", "text": "hi"}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not connected"), "err={err}");

    // Unknown provider is rejected on arg validation, before any token check.
    let err = SocialProfile
        .execute(serde_json::json!({"provider": "myspace"}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "err={err}");

    assert!(!SocialConnector::new().is_connected());
}

#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn token_roundtrip_through_shared_helpers() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (_dir, _home) = isolated_home();
    let _guard = no_token_env();
    let tok = ConnectorToken {
        access_token: "tok-abc".to_string(),
        refresh_token: None,
        expires_at: Some(9_999_999_999),
        extra: serde_json::json!({"provider": "threads", "user_id": "42"}),
    };
    save_token(CONNECTOR_ID, &tok).expect("save");
    assert!(SocialConnector::new().is_connected());
    let loaded = load_token(CONNECTOR_ID).expect("load");
    assert_eq!(loaded.access_token, "tok-abc");
    assert_eq!(loaded.extra["provider"].as_str(), Some("threads"));
    assert_eq!(loaded.extra["user_id"].as_str(), Some("42"));
    SocialConnector::new().disconnect().expect("disconnect");
    assert!(!SocialConnector::new().is_connected());
}

#[test]
fn schemas_are_valid() {
    let check = |tool: &dyn Tool, required: &[&str]| {
        let s = tool.schema();
        assert_eq!(s["type"], "object", "{}", tool.name());
        assert_eq!(s["additionalProperties"], false, "{}", tool.name());
        let req: Vec<&str> = s["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        for r in required {
            assert!(req.contains(r), "{} missing required {r}", tool.name());
            assert!(
                s["properties"][r]["type"].is_string(),
                "{} prop {r}",
                tool.name()
            );
        }
        for r in req {
            assert!(
                s["properties"][r].is_object(),
                "{} required {r} not in properties",
                tool.name()
            );
        }
    };
    check(&SocialProfile, &["provider"]);
    check(&SocialRead, &["provider"]);
    check(&SocialPost, &["provider", "text"]);
    // Optional args are documented.
    assert!(
        SocialRead.schema()["properties"]["limit"]["description"]
            .as_str()
            .unwrap()
            .contains("25"),
        "limit should document the 25 cap"
    );
    assert!(
        SocialPost.schema()["properties"]["media_url"]["description"]
            .as_str()
            .unwrap()
            .contains("REQUIRED"),
        "media_url should flag the Instagram requirement"
    );
}

#[test]
fn provider_from_str() {
    assert_eq!(
        SocialProvider::from_str("facebook").unwrap(),
        SocialProvider::Facebook
    );
    assert_eq!(
        SocialProvider::from_str("FB").unwrap(),
        SocialProvider::Facebook
    );
    assert_eq!(
        SocialProvider::from_str("instagram").unwrap(),
        SocialProvider::Instagram
    );
    assert_eq!(
        SocialProvider::from_str("ig").unwrap(),
        SocialProvider::Instagram
    );
    assert_eq!(
        SocialProvider::from_str("THREADS").unwrap(),
        SocialProvider::Threads
    );
    let err = SocialProvider::from_str("zalo").unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "err={err}");
    assert!(err.to_string().contains("zalo"), "err={err}");
}

#[test]
fn normalize_limit_clamps() {
    assert_eq!(normalize_limit(5), 5);
    assert_eq!(normalize_limit(0), 1);
    assert_eq!(normalize_limit(25), 25);
    assert_eq!(normalize_limit(99), 25);
}

#[test]
fn parse_profile_fixtures() {
    let fb = serde_json::json!({"id": "123", "name": "Sơn Nguyễn"});
    let (id, name) = parse_profile(SocialProvider::Facebook, &fb).unwrap();
    assert_eq!(id, "123");
    assert_eq!(name, "Sơn Nguyễn");

    let ig = serde_json::json!({"id": "456", "username": "son.ig", "name": "Son"});
    let (id, name) = parse_profile(SocialProvider::Instagram, &ig).unwrap();
    assert_eq!(id, "456");
    assert_eq!(name, "Son");

    let th = serde_json::json!({"id": "789", "username": "son_threads"});
    let (id, name) = parse_profile(SocialProvider::Threads, &th).unwrap();
    assert_eq!(id, "789");
    assert_eq!(name, "son_threads");

    let err =
        parse_profile(SocialProvider::Facebook, &serde_json::json!({"name": "noid"}))
            .unwrap_err();
    assert!(err.to_string().contains("id"), "err={err}");
}

#[test]
fn parse_post_list_fixtures() {
    let fb = serde_json::json!({"data": [
        {"id": "p1", "message": "Hello", "created_time": "2026-10-16T10:00:00+0000",
         "permalink_url": "https://fb.com/p1"},
        {"id": "p2", "created_time": "2026-10-16T11:00:00+0000"},
    ]});
    let posts = parse_post_list(SocialProvider::Facebook, &fb).unwrap();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].text, "Hello");
    assert_eq!(posts[0].permalink, "https://fb.com/p1");
    assert_eq!(posts[1].text, ""); // missing message → empty, not an error

    let ig = serde_json::json!({"data": [
        {"id": "m1", "caption": "Sunset #photo", "media_type": "IMAGE",
         "timestamp": "2026-10-15T08:00:00+0000", "permalink": "https://ig.com/m1"},
    ]});
    let posts = parse_post_list(SocialProvider::Instagram, &ig).unwrap();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].text, "Sunset #photo");
    assert_eq!(posts[0].created, "2026-10-15T08:00:00+0000");

    let th = serde_json::json!({"data": [
        {"id": "t1", "text": "gm threads", "timestamp": "2026-10-17T01:00:00+0000",
         "permalink": "https://threads.com/t1"},
    ]});
    let posts = parse_post_list(SocialProvider::Threads, &th).unwrap();
    assert_eq!(posts[0].text, "gm threads");

    let err =
        parse_post_list(SocialProvider::Facebook, &serde_json::json!({"oops": 1}))
            .unwrap_err();
    assert!(err.to_string().contains("data"), "err={err}");
}

#[test]
fn parse_pages_and_linked_ig_fixtures() {
    let v = serde_json::json!({"data": [
        {"id": "111", "name": "Shop A", "access_token": "page-tok-1",
         "instagram_business_account": {"id": "ig1", "username": "shop.a"}},
        {"id": "222", "name": "Shop B"},
    ]});
    let pages = parse_pages(&v).unwrap();
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].id, "111");
    assert_eq!(pages[0].access_token.as_deref(), Some("page-tok-1"));
    assert_eq!(pages[1].access_token, None);

    let linked = parse_linked_ig(&v);
    assert_eq!(linked, vec![("ig1".to_string(), "shop.a".to_string())]);

    let empty = parse_linked_ig(&serde_json::json!({"data": []}));
    assert!(empty.is_empty());
}

fn two_pages() -> Vec<PageInfo> {
    vec![
        PageInfo {
            id: "111".into(),
            name: "Shop A".into(),
            access_token: Some("page-tok-1".into()),
        },
        PageInfo {
            id: "222".into(),
            name: "Shop B".into(),
            access_token: None,
        },
    ]
}

#[test]
fn select_page_honest_errors() {
    // No pages at all.
    let err = select_page(&[], None, "post as").unwrap_err();
    assert!(err.to_string().contains("no Facebook Pages"), "err={err}");

    // Ambiguous without a hint: list the choices, don't guess.
    let pages = two_pages();
    let err = select_page(&pages, None, "post as").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("Shop A"), "msg={msg}");
    assert!(msg.contains("Shop B"), "msg={msg}");
    assert!(msg.contains("page_id"), "msg={msg}");

    // Hint that matches nothing.
    let err = select_page(&pages, Some("999"), "post as").unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "err={err}");
    assert!(err.to_string().contains("999"), "err={err}");

    // Happy paths.
    assert_eq!(select_page(&pages, Some("222"), "post as").unwrap(), "222");
    assert_eq!(select_page(&pages[..1], None, "read posts from").unwrap(), "111");
}

#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn instagram_post_requires_media_url() {
    // Arg validation happens before the token check, so this is offline-safe.
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (_dir, _home) = isolated_home();
    let _guard = no_token_env();
    let err = SocialPost
        .execute(serde_json::json!({"provider": "instagram", "text": "hello"}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "err={err}");
    assert!(err.to_string().contains("media_url"), "err={err}");
}

#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn threads_post_rejects_overlong_text() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (_dir, _home) = isolated_home();
    let _guard = no_token_env();
    let long = "x".repeat(501);
    let err = SocialPost
        .execute(serde_json::json!({"provider": "threads", "text": long}))
        .await
        .unwrap_err();
    // Length is validated before the token check too.
    assert!(matches!(err, ToolError::InvalidArgs(_)), "err={err}");
    assert!(err.to_string().contains("500"), "err={err}");
}

#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn post_rejects_empty_text() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (_dir, _home) = isolated_home();
    let _guard = no_token_env();
    let err = SocialPost
        .execute(serde_json::json!({"provider": "facebook", "text": "   "}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "err={err}");
}

#[test]
fn meta_error_envelope_mapping() {
    // Code 190 → reconnect guidance, never a raw retry.
    let expired =
        serde_json::json!({"error": {"message": "Invalid OAuth access token.", "code": 190}});
    let err = meta_http_error(400, &expired);
    assert!(matches!(err, ToolError::Other(_)), "err={err}");
    assert!(err.to_string().contains("reconnect"), "err={err}");

    // Ordinary API error keeps the message + code.
    let other =
        serde_json::json!({"error": {"message": "Unsupported post request.", "code": 100}});
    let err = meta_http_error(400, &other);
    assert!(matches!(err, ToolError::Http(_)), "err={err}");
    let msg = err.to_string();
    assert!(msg.contains("Unsupported post request"), "msg={msg}");
    assert!(msg.contains("100"), "msg={msg}");
}

#[test]
fn oauth_error_parsing() {
    let j = serde_json::json!({"error": "invalid_grant", "error_description": "Code expired"});
    assert!(oauth_error("facebook", &j).contains("Code expired"));
    let j2 = serde_json::json!({"error": {"message": "Bad code", "code": 100}});
    assert!(oauth_error("threads", &j2).contains("Bad code"));
}

#[test]
fn token_debug_must_not_leak_access_token() {
    // Contract requirement: the shared `ConnectorToken`'s Debug impl
    // redacts secrets.
    let tok = ConnectorToken {
        access_token: "secret-access-token-xyz".to_string(),
        refresh_token: None,
        expires_at: Some(9_999_999_999),
        extra: serde_json::json!({"provider": "facebook", "user_id": "123"}),
    };
    let dbg = format!("{tok:?}");
    assert!(!dbg.contains("secret-access-token-xyz"), "Debug leaks! {dbg}");
}

#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn exchange_code_validates_input_offline() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (_dir, _home) = isolated_home();
    let _guard = EnvGuard::unset(&["DIAS_META_CLIENT_ID", "DIAS_META_ACCESS_TOKEN"]);
    let mut c = SocialConnector::new();
    let err = c.exchange_code("   ").await.unwrap_err();
    assert!(err.contains("empty"), "err={err}");
    // No client id and no stored token → fails before any network.
    let err = c.exchange_code("somecode").await.unwrap_err();
    assert!(err.contains("DIAS_META_CLIENT_ID"), "err={err}");
}