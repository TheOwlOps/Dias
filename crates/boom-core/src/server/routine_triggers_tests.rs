//! Tests for routine triggers: the pure matcher, the rate guard, the
//! webhook endpoint (router-level, like `server::mod`'s webhook
//! tests) and the REST create/list contract for triggered routines.

use super::*;
use crate::server::state::AppState;
use crate::storage::{NewBot, Storage as SqlStorage};
use axum::body::{to_bytes, Body};
use axum::http::Request;
use axum::Router;
use tower::ServiceExt;

fn chan_trigger(
    chat_id: Option<&str>,
    sender: Option<&str>,
    keyword: Option<&str>,
    allow_bot: bool,
) -> CronTrigger {
    CronTrigger::ChannelMessage {
        channel: "telegram".to_string(),
        chat_id: chat_id.map(str::to_string),
        sender: sender.map(str::to_string),
        keyword: keyword.map(str::to_string),
        allow_bot_messages: allow_bot,
    }
}

// -- matcher -----------------------------------------------------------------

#[test]
fn matcher_requires_channel_exact() {
    let t = chan_trigger(None, None, None, false);
    assert!(trigger_matches(&t, "telegram", "1", Some("a"), "hi", false));
    assert!(!trigger_matches(&t, "discord", "1", Some("a"), "hi", false));
}

#[test]
fn matcher_filters_chat_and_sender_exactly() {
    let t = chan_trigger(Some("42"), Some("@bob"), None, false);
    assert!(trigger_matches(&t, "telegram", "42", Some("@bob"), "x", false));
    assert!(!trigger_matches(&t, "telegram", "43", Some("@bob"), "x", false));
    assert!(!trigger_matches(&t, "telegram", "42", Some("@amy"), "x", false));
    assert!(!trigger_matches(&t, "telegram", "42", None, "x", false));
    // Unset filters accept anything.
    let open = chan_trigger(None, None, None, false);
    assert!(trigger_matches(&open, "telegram", "999", None, "", false));
}

#[test]
fn matcher_keyword_is_case_insensitive_substring() {
    let t = chan_trigger(None, None, Some("Deploy"), false);
    assert!(trigger_matches(&t, "telegram", "1", None, "please DEPLOY now", false));
    assert!(trigger_matches(&t, "telegram", "1", None, "deployment done", false));
    assert!(!trigger_matches(&t, "telegram", "1", None, "nothing here", false));
}

#[test]
fn matcher_excludes_bot_originated_unless_opted_in() {
    let strict = chan_trigger(None, None, None, false);
    assert!(!trigger_matches(&strict, "telegram", "1", None, "hi", true));
    let open = chan_trigger(None, None, None, true);
    assert!(trigger_matches(&open, "telegram", "1", None, "hi", true));
    // Webhook triggers never match channel messages.
    let wh = CronTrigger::Webhook {
        token: "t".to_string(),
        secret_hash: "h".to_string(),
    };
    assert!(!trigger_matches(&wh, "telegram", "1", None, "hi", false));
}

// -- rate guard ---------------------------------------------------------------

#[test]
fn rate_guard_enforces_min_interval_and_hourly_cap() {
    let guard = RateGuard::new();
    let t0 = 1_700_000_000;
    assert!(guard.try_record("job_a", t0));
    // Inside the 60 s min interval: dropped.
    assert!(!guard.try_record("job_a", t0 + 30));
    assert!(!guard.try_record("job_a", t0 + 59));
    // A different job is unaffected.
    assert!(guard.try_record("job_b", t0 + 30));
    // Fill job_a's hour: fires at t0 + 60*i for i in 1..20 (20 total
    // with the t0 fire) — the 21st inside the hour is capped even
    // though the min interval has passed.
    for i in 1..TRIGGER_MAX_PER_HOUR {
        assert!(
            guard.try_record("job_a", t0 + 60 * i as i64),
            "fire {i} must pass"
        );
    }
    assert!(!guard.try_record("job_a", t0 + 60 * TRIGGER_MAX_PER_HOUR as i64));
    // After the rolling hour slides past the first fire, room frees up.
    assert!(guard.try_record("job_a", t0 + HOUR_SECS + 60));
}

// -- router-level helpers -----------------------------------------------------

fn tmp_home(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "boom-routine-test-{tag}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn seed_bot(home: &std::path::Path, bot_id: &str) {
    let storage = SqlStorage::open(&home.join("boom.db")).unwrap();
    storage
        .bots()
        .create(&NewBot {
            id: bot_id.to_string(),
            name: "Routine Test Bot".to_string(),
            system_prompt: String::new(),
            model: String::new(),
            provider: String::new(),
        })
        .unwrap();
}

/// Point BOOM_HOME at `home` for the duration of the returned guard.
struct HomeGuard(Option<String>);
fn set_home(home: &std::path::Path) -> HomeGuard {
    let prev = std::env::var("BOOM_HOME").ok();
    std::env::set_var("BOOM_HOME", home);
    HomeGuard(prev)
}
impl Drop for HomeGuard {
    fn drop(&mut self) {
        match &self.0 {
            Some(v) => std::env::set_var("BOOM_HOME", v),
            None => std::env::remove_var("BOOM_HOME"),
        }
    }
}

async fn call(
    router: Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (StatusCode, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req = builder.body(Body::from(body.to_string())).unwrap();
    let res = router.oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec();
    (status, bytes)
}

fn test_router() -> Router {
    crate::server::router_with_token(
        AppState::with_defaults(),
        "test-token-routines".to_string(),
    )
}

const WEBHOOK_SECRET: &str = "whsec-test-plaintext-0123456789abcdef";

// -- webhook endpoint ---------------------------------------------------------

#[tokio::test]
async fn webhook_endpoint_fires_and_rejects_uniformly() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tmp_home("webhook");
    seed_bot(&home, "bot_hook");
    let token = "0123456789abcdef0123456789abcdef";
    cron_tools::add_triggered_job_at(
        &home,
        "bot_hook",
        None,
        "handle the hook",
        CronTrigger::Webhook {
            token: token.to_string(),
            secret_hash: sha256_hex(WEBHOOK_SECRET.as_bytes()),
        },
        None,
        1_700_000_000,
    )
    .unwrap();
    // A disabled webhook job, for the uniform-404 check.
    let disabled = cron_tools::add_triggered_job_at(
        &home,
        "bot_hook",
        None,
        "disabled hook",
        CronTrigger::Webhook {
            token: "fedcba9876543210fedcba9876543210".to_string(),
            secret_hash: sha256_hex(WEBHOOK_SECRET.as_bytes()),
        },
        None,
        1_700_000_000,
    )
    .unwrap();
    {
        // Flip enabled -> false directly in the file.
        let path = home.join("crons.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for j in v["jobs"].as_array_mut().unwrap() {
            if j["id"] == disabled.id {
                j["enabled"] = json!(false);
            }
        }
        std::fs::write(&path, v.to_string()).unwrap();
    }
    let _home = set_home(&home);
    let uri = format!("/api/routines/webhook/{token}");

    // Bad secret → 404 (and no API token was sent at all: the route
    // is auth-exempt, the job secret is the only credential).
    let (status, _) = call(
        test_router(),
        "POST",
        &uri,
        &[("x-boom-webhook-secret", "wrong-secret")],
        r#"{"a":1}"#,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "bad secret must be 404");
    // Missing secret → 404.
    let (status, _) = call(test_router(), "POST", &uri, &[], r#"{"a":1}"#).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Unknown token → 404, same shape.
    let (status, _) = call(
        test_router(),
        "POST",
        "/api/routines/webhook/00000000000000000000000000000000",
        &[("x-boom-webhook-secret", WEBHOOK_SECRET)],
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Disabled job → 404 even with the right secret.
    let (status, _) = call(
        test_router(),
        "POST",
        "/api/routines/webhook/fedcba9876543210fedcba9876543210",
        &[("x-boom-webhook-secret", WEBHOOK_SECRET)],
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Oversize body (> 64 KiB) → 413, checked before firing.
    let big = "x".repeat(WEBHOOK_MAX_BODY_BYTES + 1024);
    let (status, _) = call(
        test_router(),
        "POST",
        &uri,
        &[("x-boom-webhook-secret", WEBHOOK_SECRET)],
        &big,
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    // Good secret (Bearer form) → 202 and the shared fire path
    // records an outcome with trigger_source "webhook" (the bot is
    // absent from the test AppState storage, so the run records as
    // an Error — what matters is that it went through record()).
    let bearer = format!("Bearer {WEBHOOK_SECRET}");
    let (status, _) = call(
        test_router(),
        "POST",
        &uri,
        &[("authorization", &bearer)],
        r#"{"order": 7}"#,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "good secret must fire");
    let path = home.join("crons.json");
    let mut recorded = None;
    for _ in 0..50 {
        let jobs = cron_tools::list_jobs_at(&home, None);
        if let Some(job) = jobs.iter().find(|j| j.id != disabled.id) {
            if !job.history.is_empty() {
                recorded = Some(job.history[0].clone());
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let outcome = recorded.expect("webhook fire must record an outcome");
    assert_eq!(outcome.trigger_source.as_deref(), Some("webhook"));
    // The very next fire inside 60 s is rate-capped → 429.
    let (status, _) = call(
        test_router(),
        "POST",
        &uri,
        &[("x-boom-webhook-secret", WEBHOOK_SECRET)],
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let _ = path;
}

// -- REST create/list ---------------------------------------------------------

#[tokio::test]
async fn rest_create_and_list_triggered_routines() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tmp_home("rest");
    seed_bot(&home, "bot_rest");
    let _home = set_home(&home);
    let origin: &[(&str, &str)] = &[
        ("origin", "tauri://localhost"),
        ("content-type", "application/json"),
    ];

    // Channel-message routine: no schedule, trigger stored as given.
    let (status, body) = call(
        test_router(),
        "POST",
        "/api/bots/bot_rest/crons",
        origin,
        r#"{"name":"Deploy watch","prompt":"check deploy","trigger":{"kind":"channel_message","channel":"telegram","chat_id":"42","keyword":"deploy","allow_bot_messages":false}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {}", String::from_utf8_lossy(&body));
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["cron"]["trigger"]["kind"], "channel_message");
    assert_eq!(v["cron"]["trigger"]["channel"], "telegram");
    assert!(v["cron"].get("schedule").is_none(), "no schedule key: {v}");
    assert_eq!(v["cron"]["next_run_at"], 0);
    assert_eq!(v["cron"]["rate_limit"]["min_interval_secs"], 60);

    // Webhook routine: secret returned ONCE in the creation response.
    let (status, body) = call(
        test_router(),
        "POST",
        "/api/bots/bot_rest/crons",
        origin,
        r#"{"prompt":"handle hook","trigger":{"kind":"webhook"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {}", String::from_utf8_lossy(&body));
    let text = String::from_utf8_lossy(&body).into_owned();
    assert!(!text.contains("secret_hash"), "response leaks hash key: {text}");
    let v: Value = serde_json::from_slice(&body).unwrap();
    let secret = v["cron"]["webhook_secret"].as_str().unwrap_or("");
    assert!(secret.len() >= 32, "secret too short: {secret}");
    let token = v["cron"]["trigger"]["token"].as_str().unwrap_or("");
    assert!(token.len() >= 24, "token too short: {token}");
    // The stored hash is exactly sha256(secret) and is in the file.
    let raw = std::fs::read_to_string(home.join("crons.json")).unwrap();
    assert!(raw.contains(&sha256_hex(secret.as_bytes())), "file must hold the hash");

    // A client-supplied webhook token/secret is ignored (server-generated).
    // GET listing: no secret, no hash, rate_limit present on both.
    let (status, body) = call(test_router(), "GET", "/api/bots/bot_rest/crons", origin, "").await;
    assert_eq!(status, StatusCode::OK);
    let text = String::from_utf8_lossy(&body).into_owned();
    assert!(!text.contains("webhook_secret"), "listing leaks secret: {text}");
    assert!(!text.contains("secret_hash"), "listing leaks hash: {text}");
    assert!(!text.contains(secret), "listing leaks plaintext secret");
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["crons"].as_array().map(|a| a.len()), Some(2));
    for cron in v["crons"].as_array().unwrap() {
        assert_eq!(cron["rate_limit"]["max_per_hour"], 20, "cron: {cron}");
    }

    // Scheduled creation behaves exactly as before.
    let (status, body) = call(
        test_router(),
        "POST",
        "/api/bots/bot_rest/crons",
        origin,
        r#"{"prompt":"daily","schedule":{"kind":"daily_at","time":"09:30"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {}", String::from_utf8_lossy(&body));
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["cron"]["schedule"]["kind"], "daily_at");
    assert!(v["cron"].get("rate_limit").is_none());
    assert!(v["cron"]["next_run_at"].as_i64().unwrap_or(0) > 0);

    // Channel trigger without a channel → 400.
    let (status, _) = call(
        test_router(),
        "POST",
        "/api/bots/bot_rest/crons",
        origin,
        r#"{"prompt":"x","trigger":{"kind":"channel_message"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
