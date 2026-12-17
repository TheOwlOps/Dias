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
        "dias-routine-test-{tag}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn seed_bot(home: &std::path::Path, bot_id: &str) {
    let storage = SqlStorage::open(&home.join("dias.db")).unwrap();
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

/// Point DIAS_HOME at `home` for the duration of the returned guard.
struct HomeGuard(Option<String>);
fn set_home(home: &std::path::Path) -> HomeGuard {
    let prev = std::env::var("DIAS_HOME").ok();
    std::env::set_var("DIAS_HOME", home);
    HomeGuard(prev)
}
impl Drop for HomeGuard {
    fn drop(&mut self) {
        match &self.0 {
            Some(v) => std::env::set_var("DIAS_HOME", v),
            None => std::env::remove_var("DIAS_HOME"),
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
        &[("x-dias-webhook-secret", "wrong-secret")],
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
        &[("x-dias-webhook-secret", WEBHOOK_SECRET)],
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Disabled job → 404 even with the right secret.
    let (status, _) = call(
        test_router(),
        "POST",
        "/api/routines/webhook/fedcba9876543210fedcba9876543210",
        &[("x-dias-webhook-secret", WEBHOOK_SECRET)],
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
        &[("x-dias-webhook-secret", WEBHOOK_SECRET)],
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
        &[("x-dias-webhook-secret", WEBHOOK_SECRET)],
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
    // Global gate (auth-tighten): a trusted Origin no longer
    // suffices on owner routes — carry the router's token too.
    let origin: &[(&str, &str)] = &[
        ("origin", "tauri://localhost"),
        ("content-type", "application/json"),
        ("authorization", "Bearer test-token-routines"),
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

// -- IDEA 2 admission ---------------------------------------------------------

fn admission_lines(home: &std::path::Path) -> Vec<Value> {
    let raw = std::fs::read_to_string(home.join("admission-decisions.jsonl"))
        .unwrap_or_default();
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn wh_job(home: &std::path::Path, bot: &str, token: &str, mode: cron_tools::AcceptMode) {
    let job = cron_tools::add_triggered_job_at(
        home,
        bot,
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
    if mode != cron_tools::AcceptMode::Auto {
        cron_tools::set_accept_mode_at(home, &job.id, mode).unwrap();
    }
}

#[tokio::test]
async fn webhook_observe_and_off_record_without_firing() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tmp_home("wh-observe");
    seed_bot(&home, "bot_wo");
    wh_job(&home, "bot_wo", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", cron_tools::AcceptMode::Observe);
    wh_job(&home, "bot_wo", "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", cron_tools::AcceptMode::Off);
    let _home = set_home(&home);

    // Observe: 202 ack, decision recorded, NO fire (no outcome,
    // and the next call is NOT rate-capped — budget untouched).
    let (status, body) = call(
        test_router(),
        "POST",
        "/api/routines/webhook/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        &[("x-dias-webhook-secret", WEBHOOK_SECRET)],
        r#"{"order": 1}"#,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["admission"], "observed");
    let (status, _) = call(
        test_router(),
        "POST",
        "/api/routines/webhook/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        &[("x-dias-webhook-secret", WEBHOOK_SECRET)],
        r#"{"order": 2}"#,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "observed fires must not consume rate budget");

    // Off: 202 ack, ignored with mode_off.
    let (status, body) = call(
        test_router(),
        "POST",
        "/api/routines/webhook/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        &[("x-dias-webhook-secret", WEBHOOK_SECRET)],
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["admission"], "ignored");

    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let jobs = cron_tools::list_jobs_at(&home, None);
    assert!(
        jobs.iter().all(|j| j.history.is_empty()),
        "observe/off must never fire: {jobs:?}"
    );
    let lines = admission_lines(&home);
    let observed: Vec<_> = lines.iter().filter(|l| l["decision"] == "observed").collect();
    assert_eq!(observed.len(), 2);
    assert_eq!(observed[0]["source"], "routine_webhook");
    assert_eq!(observed[0]["sender_kind"], "system");
    // would-be ticket id = the deterministic webhook ticket id.
    let expect = crate::server::tickets::routine_webhook_ticket_id(
        observed[0]["job_id"].as_str().unwrap(),
        &crate::server::tickets::webhook_delivery_key(
            std::iter::empty(),
            br#"{"order": 1}"#,
        ),
    );
    assert_eq!(observed[0]["ticket_id"], expect);
    let ignored: Vec<_> = lines.iter().filter(|l| l["decision"] == "ignored").collect();
    assert_eq!(ignored.len(), 1);
    assert_eq!(ignored[0]["reason"], "mode_off");
}

#[tokio::test]
async fn channel_routine_admission_allowlist_observe_and_bot_ceiling() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tmp_home("chan-admission");
    seed_bot(&home, "bot_ca");
    let _home = set_home(&home);
    let state = AppState::with_defaults();
    // Bot allowlist: only @amy on telegram.
    let patch: serde_json::Map<String, Value> = serde_json::from_value(serde_json::json!({
        "sender_allowlist": [{"channel": "telegram", "sender_id": "@amy"}]
    }))
    .unwrap();
    state.storage.update_bot("bot_ca", &patch).unwrap();

    let job = cron_tools::add_triggered_job_at(
        &home,
        "bot_ca",
        None,
        "react to deploy",
        chan_trigger(None, None, Some("deploy"), false),
        None,
        1_700_000_000,
    )
    .unwrap();

    let msg = |id: &str, sender: Option<&str>| crate::server::state::InboundMessage {
        id: id.to_string(),
        chat_id: "42".to_string(),
        sender: sender.map(str::to_string),
        text: "please deploy now".to_string(),
        ts: None,
        language_code: None,
        image_file_id: None,
        images: Vec::new(),
        sender_is_bot: false,
    };

    // 1. Sender NOT on the enforced allowlist → ignored, no ticket.
    on_channel_message(&state, "telegram", &msg("m1", Some("@mallory")), false);
    let lines = admission_lines(&home);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["decision"], "ignored");
    assert_eq!(lines[0]["reason"], "not_on_allowlist");
    assert_eq!(
        lines[0]["ticket_id"],
        crate::server::tickets::routine_channel_ticket_id(&job.id, "telegram", "m1")
    );
    assert_eq!(state.tickets.len(), 0, "ignored sender must create no ticket");

    // 2. Bot-originated sender ON the allowlist, no opt-in → the
    //    bot ceiling: ignored as bot_sender, never auto-admitted.
    state
        .storage
        .update_bot(
            "bot_ca",
            &serde_json::from_value(serde_json::json!({
                "sender_allowlist": [
                    {"channel": "telegram", "sender_id": "@amy"},
                    {"channel": "telegram", "sender_id": "@otherbot"}
                ]
            }))
            .unwrap(),
        )
        .unwrap();
    on_channel_message(&state, "telegram", &msg("m2", Some("@otherbot")), true);
    let lines = admission_lines(&home);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[1]["decision"], "ignored");
    assert_eq!(lines[1]["reason"], "bot_sender");
    assert_eq!(lines[1]["sender_kind"], "bot");

    // 3. Observe mode: listed sender records observed, no ticket.
    cron_tools::set_accept_mode_at(&home, &job.id, cron_tools::AcceptMode::Observe).unwrap();
    on_channel_message(&state, "telegram", &msg("m3", Some("@amy")), false);
    let lines = admission_lines(&home);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[2]["decision"], "observed");
    assert_eq!(lines[2]["reason"], "mode_observe");
    assert_eq!(state.tickets.len(), 0, "observed must create no ticket");

    // 4. Auto mode: listed sender is admitted and the fire's ticket
    //    carries the very id the audit line stamped.
    cron_tools::set_accept_mode_at(&home, &job.id, cron_tools::AcceptMode::Auto).unwrap();
    on_channel_message(&state, "telegram", &msg("m4", Some("@amy")), false);
    let lines = admission_lines(&home);
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[3]["decision"], "admitted");
    assert_eq!(lines[3]["reason"], "allowlist_pass");
    let tid = lines[3]["ticket_id"].as_str().unwrap().to_string();
    let mut found = false;
    for _ in 0..50 {
        if state.tickets.get(&tid).is_some() {
            found = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(found, "admitted fire must create ticket {tid}");
}

// -- Wave 3: pause gating, PATCH/DELETE/test routes ---------------------------

fn pause_job(home: &std::path::Path, job_id: &str) {
    cron_tools::update_job_at(
        home,
        job_id,
        &cron_tools::CronJobPatch {
            paused: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
}

#[tokio::test]
async fn channel_matcher_skips_paused_no_ticket_no_rate_budget() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tmp_home("chan-paused");
    seed_bot(&home, "bot_cp");
    let _home = set_home(&home);
    let job = cron_tools::add_triggered_job_at(
        &home,
        "bot_cp",
        None,
        "react to deploy",
        chan_trigger(None, None, Some("deploy"), false),
        None,
        1_700_000_000,
    )
    .unwrap();
    pause_job(&home, &job.id);
    let state = AppState::with_defaults();
    let msg = crate::server::state::InboundMessage {
        id: "mp1".to_string(),
        chat_id: "42".to_string(),
        sender: Some("@amy".to_string()),
        text: "please deploy now".to_string(),
        ts: None,
        language_code: None,
        image_file_id: None,
        images: Vec::new(),
        sender_is_bot: false,
    };
    on_channel_message(&state, "telegram", &msg, false);
    // Paused: no ticket, no admission audit line, no rate budget.
    assert_eq!(state.tickets.len(), 0, "paused routine must create no ticket");
    assert!(
        admission_lines(&home).is_empty(),
        "paused routine must be skipped BEFORE admission"
    );
    assert!(
        !global_guard()
            .windows
            .lock()
            .unwrap()
            .contains_key(&job.id),
        "paused routine must not consume rate budget"
    );
    // Unpause → the very same message shape fires and tickets.
    cron_tools::update_job_at(
        &home,
        &job.id,
        &cron_tools::CronJobPatch {
            paused: Some(false),
            ..Default::default()
        },
    )
    .unwrap();
    let msg2 = crate::server::state::InboundMessage {
        id: "mp2".to_string(),
        ..msg.clone()
    };
    on_channel_message(&state, "telegram", &msg2, false);
    let mut fired = false;
    for _ in 0..50 {
        if state.tickets.len() > 0 {
            fired = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(fired, "unpaused routine must fire again");
}

#[tokio::test]
async fn webhook_paused_job_gets_uniform_404_and_logs_the_pause() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tmp_home("wh-paused");
    seed_bot(&home, "bot_wp");
    let token = "11111111111111111111111111111111";
    let job = cron_tools::add_triggered_job_at(
        &home,
        "bot_wp",
        None,
        "paused hook",
        CronTrigger::Webhook {
            token: token.to_string(),
            secret_hash: sha256_hex(WEBHOOK_SECRET.as_bytes()),
        },
        None,
        1_700_000_000,
    )
    .unwrap();
    // A disabled webhook job on a second token, for the silent-404 contrast.
    let disabled = cron_tools::add_triggered_job_at(
        &home,
        "bot_wp",
        None,
        "disabled hook",
        CronTrigger::Webhook {
            token: "22222222222222222222222222222222".to_string(),
            secret_hash: sha256_hex(WEBHOOK_SECRET.as_bytes()),
        },
        None,
        1_700_000_000,
    )
    .unwrap();
    {
        let path = home.join("crons.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for j in v["jobs"].as_array_mut().unwrap() {
            if j["id"] == disabled.id {
                j["enabled"] = json!(false);
            }
        }
        std::fs::write(&path, v.to_string()).unwrap();
    }
    pause_job(&home, &job.id);
    let _home = set_home(&home);
    let state = AppState::with_defaults();
    let router = || crate::server::router_with_token(state.clone(), "test-token-routines".to_string());

    // Paused + valid secret → the SAME uniform 404 as unknown…
    let (status, _) = call(
        router(),
        "POST",
        &format!("/api/routines/webhook/{token}"),
        &[("x-dias-webhook-secret", WEBHOOK_SECRET)],
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "paused webhook must 404 uniformly");
    // …but an api_log line records that the drop was due to pause.
    {
        let log = state.log.lock().unwrap();
        assert!(
            log.iter().any(|e| e.msg.contains(&job.id) && e.msg.contains("paused")),
            "expected a pause log line for job {}, log: {:?}",
            job.id,
            log.iter().map(|e| &e.msg).collect::<Vec<_>>()
        );
    }
    // Disabled keeps the silent behavior: 404, no log line for it.
    let (status, _) = call(
        router(),
        "POST",
        "/api/routines/webhook/22222222222222222222222222222222",
        &[("x-dias-webhook-secret", WEBHOOK_SECRET)],
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    {
        let log = state.log.lock().unwrap();
        assert!(
            !log.iter().any(|e| e.msg.contains(&disabled.id)),
            "disabled webhook must stay silent, log: {:?}",
            log.iter().map(|e| &e.msg).collect::<Vec<_>>()
        );
    }
    std::fs::remove_dir_all(&home).ok();
}

const OWNER_AUTH: &[(&str, &str)] = &[
    ("content-type", "application/json"),
    ("authorization", "Bearer test-token-routines"),
];

#[tokio::test]
async fn patch_and_delete_cron_routes_round_trip() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tmp_home("patchdelete");
    seed_bot(&home, "bot_pd");
    seed_bot(&home, "bot_pd_other");
    let _home = set_home(&home);
    let job = cron_tools::add_job_named_at(
        &home,
        "bot_pd",
        Some("Original"),
        "original prompt",
        cron_tools::CronSchedule::DailyAt {
            time: "07:30".to_string(),
        },
        None,
        1_700_000_000,
    )
    .unwrap();
    let uri = format!("/api/bots/bot_pd/crons/{}", job.id);

    // PATCH all four fields at once.
    let (status, body) = call(
        test_router(),
        "PATCH",
        &uri,
        OWNER_AUTH,
        r#"{"paused": true, "name": "Renamed", "prompt": "new prompt", "deliver_to": "telegram:777"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {}", String::from_utf8_lossy(&body));
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["cron"]["paused"], true);
    assert_eq!(v["cron"]["name"], "Renamed");
    assert_eq!(v["cron"]["prompt"], "new prompt");
    assert_eq!(v["cron"]["deliver_to"], "telegram:777");
    assert_eq!(v["cron"]["schedule"]["kind"], "daily_at", "schedule untouched");
    // Persisted across a fresh load from disk.
    let stored = cron_tools::list_jobs_at(&home, Some("bot_pd"));
    assert!(stored[0].paused);
    assert_eq!(stored[0].prompt, "new prompt");

    // Null clears name + deliver_to.
    let (status, body) = call(
        test_router(),
        "PATCH",
        &uri,
        OWNER_AUTH,
        r#"{"name": null, "deliver_to": null}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert!(v["cron"].get("name").is_none(), "name cleared: {v}");
    assert!(v["cron"].get("deliver_to").is_none(), "deliver_to cleared: {v}");

    // Extra fields are ignored (tolerant reader): schedule / trigger /
    // accept_mode sent alongside a legitimate field must NOT be
    // altered — only the patchable fields can ever change. (`enabled`
    // joined the patchable set with the re-enable follow-up; it is
    // exercised by its own test below, not as an "extra" here.)
    let (status, body) = call(
        test_router(),
        "PATCH",
        &uri,
        OWNER_AUTH,
        r#"{"paused": false, "schedule": {"kind": "every_minutes", "minutes": 99}, "trigger": {"kind": "webhook"}, "accept_mode": "observe"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {}", String::from_utf8_lossy(&body));
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["cron"]["schedule"]["kind"], "daily_at", "schedule must ignore PATCH extras");
    assert_eq!(v["cron"]["schedule"]["time"], "07:30");
    assert!(v["cron"].get("trigger").is_none(), "trigger must ignore PATCH extras");
    // accept_mode Auto is the serde-skipped default in the job view, so
    // absence here IS "still auto" — an applied "observe" would appear.
    assert!(v["cron"].get("accept_mode").is_none(), "accept_mode must ignore PATCH extras");
    let stored = cron_tools::list_jobs_at(&home, Some("bot_pd"));
    assert_eq!(stored[0].accept_mode, cron_tools::AcceptMode::Auto);
    assert_eq!(v["cron"]["enabled"], true, "unmentioned enabled stays as it was");
    assert!(v["cron"].get("paused").is_none(), "the one real field (paused=false) applied");

    // Invalid bodies → 400 (wrong type, empty prompt, bad target,
    // unsupported channel).
    for bad in [
        r#"{"paused": "yes"}"#,
        r#"{"prompt": "   "}"#,
        r#"{"prompt": 5}"#,
        r#"{"deliver_to": "nope"}"#,
        r#"{"deliver_to": "smoke-signal:1"}"#,
    ] {
        let (status, _) = call(test_router(), "PATCH", &uri, OWNER_AUTH, bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "body {bad} must 400");
    }
    // Unknown job → 404; job under another bot's path → 404.
    let (status, _) = call(
        test_router(),
        "PATCH",
        "/api/bots/bot_pd/crons/cron_nope",
        OWNER_AUTH,
        r#"{"paused": true}"#,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        test_router(),
        "PATCH",
        &format!("/api/bots/bot_pd_other/crons/{}", job.id),
        OWNER_AUTH,
        r#"{"paused": true}"#,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "bot mismatch must 404");

    // DELETE under the wrong bot → 404 and the job survives.
    let (status, _) = call(
        test_router(),
        "DELETE",
        &format!("/api/bots/bot_pd_other/crons/{}", job.id),
        OWNER_AUTH,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(cron_tools::list_jobs_at(&home, None).len(), 1);
    // DELETE → {ok:true} and the job is gone FROM DISK.
    let (status, body) = call(test_router(), "DELETE", &uri, OWNER_AUTH, "").await;
    assert_eq!(status, StatusCode::OK);
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["ok"], true);
    let raw = std::fs::read_to_string(home.join("crons.json")).unwrap();
    assert!(!raw.contains(&job.id), "job must be removed from crons.json: {raw}");
    // Second DELETE → 404.
    let (status, _) = call(test_router(), "DELETE", &uri, OWNER_AUTH, "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    std::fs::remove_dir_all(&home).ok();
}

#[tokio::test]
async fn patch_enabled_reenables_auto_disabled_routine() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tmp_home("reenable");
    seed_bot(&home, "bot_re");
    let _home = set_home(&home);
    let now = 1_700_000_000;
    let path = home.join("crons.json");
    let err = |at: i64| cron_tools::CronOutcome {
        at,
        status: cron_tools::CronOutcomeStatus::Error,
        duration_ms: 1,
        reply_excerpt: None,
        error: Some("provider 500".to_string()),
        delivery: None,
        trigger_source: Some("schedule".to_string()),
        ticket_id: None,
    };
    // A scheduled routine driven to auto-disable by real failures.
    let job = cron_tools::add_job_named_at(
        &home,
        "bot_re",
        Some("Fragile"),
        "fragile prompt",
        cron_tools::CronSchedule::DailyAt {
            time: "07:30".to_string(),
        },
        None,
        now,
    )
    .unwrap();
    for i in 0..cron_tools::MAX_CONSECUTIVE_FAILURES {
        cron_tools::record_outcome_at(&path, &job.id, err(now + i as i64)).unwrap();
    }
    let stored = cron_tools::list_jobs_at(&home, Some("bot_re"));
    assert!(!stored[0].enabled);
    assert!(stored[0].disabled_reason.is_some());
    let uri = format!("/api/bots/bot_re/crons/{}", job.id);

    // While disabled, the test-run route refuses with the reason.
    let (status, _) = call(test_router(), "POST", &format!("{uri}/test"), OWNER_AUTH, "").await;
    assert_eq!(status, StatusCode::CONFLICT, "disabled job must refuse test-runs");

    // PATCH enabled=true is the way back.
    let (status, body) = call(
        test_router(),
        "PATCH",
        &uri,
        OWNER_AUTH,
        r#"{"enabled": true}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {}", String::from_utf8_lossy(&body));
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["cron"]["enabled"], true);
    let stored = cron_tools::list_jobs_at(&home, Some("bot_re"));
    assert!(stored[0].enabled);
    assert_eq!(stored[0].disabled_reason, None, "disable reason cleared");
    assert_eq!(stored[0].consecutive_failures, 0, "streak reset");
    assert_eq!(
        stored[0].history.len(),
        cron_tools::MAX_CONSECUTIVE_FAILURES as usize,
        "history preserved across the re-enable"
    );
    // The scheduler claims it again.
    assert_eq!(
        cron_tools::take_due_jobs_at(&path, now + 10_000_000).unwrap().len(),
        1,
        "re-enabled job is claimable again"
    );

    // A webhook routine keeps its token + secret hash across the
    // same round trip — re-enabling must not strand the owner's
    // configured sender.
    let hook = cron_tools::add_triggered_job_at(
        &home,
        "bot_re",
        None,
        "hook prompt",
        CronTrigger::Webhook {
            token: "33333333333333333333333333333333".to_string(),
            secret_hash: sha256_hex(WEBHOOK_SECRET.as_bytes()),
        },
        None,
        now,
    )
    .unwrap();
    for i in 0..cron_tools::MAX_CONSECUTIVE_FAILURES {
        cron_tools::record_outcome_at(&path, &hook.id, err(now + i as i64)).unwrap();
    }
    assert!(!cron_tools::list_jobs_at(&home, Some("bot_re"))[1].enabled);
    let (status, _) = call(
        test_router(),
        "PATCH",
        &format!("/api/bots/bot_re/crons/{}", hook.id),
        OWNER_AUTH,
        r#"{"enabled": true}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let stored = cron_tools::list_jobs_at(&home, Some("bot_re"));
    let hook_stored = stored.iter().find(|j| j.id == hook.id).unwrap();
    assert!(hook_stored.enabled);
    match &hook_stored.trigger {
        Some(CronTrigger::Webhook { token, secret_hash }) => {
            assert_eq!(token, "33333333333333333333333333333333", "token unchanged");
            assert_eq!(
                secret_hash,
                &sha256_hex(WEBHOOK_SECRET.as_bytes()),
                "secret hash unchanged"
            );
        }
        other => panic!("webhook trigger must survive, got {other:?}"),
    }

    // enabled must be a boolean; a string is a 400 and changes nothing.
    let (status, _) = call(
        test_router(),
        "PATCH",
        &uri,
        OWNER_AUTH,
        r#"{"enabled": "yes"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    std::fs::remove_dir_all(&home).ok();
}

#[tokio::test]
async fn webhook_secret_rotation_invalidates_the_old_secret() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tmp_home("rotate");
    seed_bot(&home, "bot_rot");
    let _home = set_home(&home);
    let token = "44444444444444444444444444444444";
    let job = cron_tools::add_triggered_job_at(
        &home,
        "bot_rot",
        None,
        "hook prompt",
        CronTrigger::Webhook {
            token: token.to_string(),
            secret_hash: sha256_hex(WEBHOOK_SECRET.as_bytes()),
        },
        None,
        1_700_000_000,
    )
    .unwrap();
    let rotate_uri = format!(
        "/api/bots/bot_rot/crons/{}/rotate-webhook-secret",
        job.id
    );

    // A job id under ANOTHER bot's path is a 404 — rotation has
    // no cross-bot reach.
    let (status, _) = call(
        test_router(),
        "POST",
        &format!(
            "/api/bots/bot_other/crons/{}/rotate-webhook-secret",
            job.id
        ),
        OWNER_AUTH,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Rotate: 200, the new plaintext is revealed exactly once in
    // the response, the token is unchanged, and the stored hash
    // never appears in the view.
    let (status, body) = call(test_router(), "POST", &rotate_uri, OWNER_AUTH, "").await;
    assert_eq!(status, StatusCode::OK, "body: {}", String::from_utf8_lossy(&body));
    let v: Value = serde_json::from_slice(&body).unwrap();
    let new_secret = v["cron"]["webhook_secret"]
        .as_str()
        .expect("new secret revealed once")
        .to_string();
    assert_ne!(new_secret, WEBHOOK_SECRET);
    assert_eq!(v["cron"]["trigger"]["token"], token, "token (URL) unchanged");
    assert!(
        v["cron"]["trigger"].get("secret_hash").is_none(),
        "the stored hash must never leave the file: {v}"
    );
    let stored = cron_tools::list_jobs_at(&home, Some("bot_rot"));
    match &stored[0].trigger {
        Some(CronTrigger::Webhook {
            token: t,
            secret_hash,
        }) => {
            assert_eq!(t, token);
            assert_eq!(secret_hash, &sha256_hex(new_secret.as_bytes()));
        }
        other => panic!("webhook trigger must survive rotation, got {other:?}"),
    }

    // The old secret stops working the moment rotation lands
    // (uniform 404); the new one is accepted.
    let (status, _) = call(
        test_router(),
        "POST",
        &format!("/api/routines/webhook/{token}"),
        &[("x-dias-webhook-secret", WEBHOOK_SECRET)],
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "old secret must be rejected");
    let (status, _) = call(
        test_router(),
        "POST",
        &format!("/api/routines/webhook/{token}"),
        &[("x-dias-webhook-secret", new_secret.as_str())],
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "new secret must be accepted");

    // Rotating a job with no webhook trigger is a 400.
    let sched = cron_tools::add_job_named_at(
        &home,
        "bot_rot",
        None,
        "sched prompt",
        cron_tools::CronSchedule::DailyAt {
            time: "07:30".to_string(),
        },
        None,
        1_700_000_000,
    )
    .unwrap();
    let (status, _) = call(
        test_router(),
        "POST",
        &format!("/api/bots/bot_rot/crons/{}/rotate-webhook-secret", sched.id),
        OWNER_AUTH,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    std::fs::remove_dir_all(&home).ok();
}

#[tokio::test]
async fn delete_kills_the_webhook_token() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tmp_home("del-webhook");
    seed_bot(&home, "bot_dw");
    let token = "33333333333333333333333333333333";
    let job = cron_tools::add_triggered_job_at(
        &home,
        "bot_dw",
        None,
        "doomed hook",
        CronTrigger::Webhook {
            token: token.to_string(),
            secret_hash: sha256_hex(WEBHOOK_SECRET.as_bytes()),
        },
        None,
        1_700_000_000,
    )
    .unwrap();
    let _home = set_home(&home);
    // Live job: the webhook fires (202).
    let (status, _) = call(
        test_router(),
        "POST",
        &format!("/api/routines/webhook/{token}"),
        &[("x-dias-webhook-secret", WEBHOOK_SECRET)],
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "live webhook job must fire");
    assert!(
        global_guard().windows.lock().unwrap().contains_key(&job.id),
        "the fire must have recorded rate-guard state"
    );
    // Delete the job through the owner route.
    let (status, _) = call(
        test_router(),
        "DELETE",
        &format!("/api/bots/bot_dw/crons/{}", job.id),
        OWNER_AUTH,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // Rate-guard state for the deleted job is dropped.
    assert!(
        !global_guard().windows.lock().unwrap().contains_key(&job.id),
        "DELETE must drop the job's rate-guard entry"
    );
    // The token died with the job: uniform 404 via lookup failure.
    let (status, _) = call(
        test_router(),
        "POST",
        &format!("/api/routines/webhook/{token}"),
        &[("x-dias-webhook-secret", WEBHOOK_SECRET)],
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "deleted job's webhook must 404");
    std::fs::remove_dir_all(&home).ok();
}

#[tokio::test]
async fn test_run_route_fires_ticketed_test_run() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tmp_home("testrun");
    seed_bot(&home, "bot_tr");
    let job = cron_tools::add_job_at(
        &home,
        "bot_tr",
        "run the digest",
        cron_tools::CronSchedule::EveryMinutes { minutes: 30 },
        None,
        1_700_000_000,
    )
    .unwrap();
    let _home = set_home(&home);
    let state = AppState::with_defaults();
    let router = || crate::server::router_with_token(state.clone(), "test-token-routines".to_string());
    let uri = format!("/api/bots/bot_tr/crons/{}/test", job.id);
    let next_before = job.next_run_at;

    // Fire a test-run: 202 + ticket id.
    let (status, body) = call(router(), "POST", &uri, OWNER_AUTH, "").await;
    assert_eq!(status, StatusCode::ACCEPTED, "body: {}", String::from_utf8_lossy(&body));
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["ok"], true);
    let ticket_id = v["ticket_id"].as_str().unwrap().to_string();

    // The ticket exists, kind routine_test, trigger_source "test".
    let mut ticket = None;
    for _ in 0..50 {
        if let Some(t) = state.tickets.get(&ticket_id) {
            ticket = Some(t);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let ticket = ticket.expect("test-run must intake a ticket");
    assert_eq!(ticket.kind, crate::server::tickets::TicketKind::RoutineTest);
    assert_eq!(ticket.trigger_source.as_deref(), Some("test"));
    assert_eq!(ticket.job_id.as_deref(), Some(job.id.as_str()));

    // The outcome records through the shared segment with
    // trigger_source "test" — and the schedule slot is untouched.
    let mut outcome_src = None;
    for _ in 0..50 {
        let jobs = cron_tools::list_jobs_at(&home, Some("bot_tr"));
        if let Some(o) = jobs[0].history.last() {
            outcome_src = o.trigger_source.clone();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(outcome_src.as_deref(), Some("test"));
    let stored = cron_tools::list_jobs_at(&home, Some("bot_tr"));
    assert_eq!(stored[0].last_run_at, None, "test-run claims no schedule slot");
    assert_eq!(stored[0].next_run_at, next_before);

    // A PAUSED job may be test-run (that is the point of testing).
    pause_job(&home, &job.id);
    let (status, body) = call(router(), "POST", &uri, OWNER_AUTH, "").await;
    assert_eq!(status, StatusCode::ACCEPTED, "paused job test-run: {}", String::from_utf8_lossy(&body));
    let v: Value = serde_json::from_slice(&body).unwrap();
    let ticket2 = v["ticket_id"].as_str().unwrap().to_string();
    assert_ne!(ticket2, ticket_id, "every test click is its own ticket");
    let mut history_len = 0;
    for _ in 0..50 {
        history_len = cron_tools::list_jobs_at(&home, Some("bot_tr"))[0].history.len();
        if history_len >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(history_len, 2, "paused test-run must record its outcome too");

    // An auto-DISABLED job refuses: 409 carrying the disabled_reason.
    {
        let path = home.join("crons.json");
        let mut f: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for j in f["jobs"].as_array_mut().unwrap() {
            j["enabled"] = json!(false);
            j["disabled_reason"] = json!("auto-disabled after 5 consecutive failed runs");
        }
        std::fs::write(&path, f.to_string()).unwrap();
    }
    let (status, body) = call(router(), "POST", &uri, OWNER_AUTH, "").await;
    assert_eq!(status, StatusCode::CONFLICT);
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        v["disabled_reason"],
        "auto-disabled after 5 consecutive failed runs"
    );
    assert!(v["error"].as_str().unwrap().contains("auto-disabled"));
    // Unknown job → 404.
    let (status, _) = call(
        router(),
        "POST",
        "/api/bots/bot_tr/crons/cron_nope/test",
        OWNER_AUTH,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    std::fs::remove_dir_all(&home).ok();
}

#[tokio::test]
async fn cron_add_tool_cannot_smuggle_admission_config() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    use crate::tools::Tool as _;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tmp_home("tool-smuggle");
    seed_bot(&home, "bot_ts");
    let _home = set_home(&home);
    // A bot tool call trying to set an accept mode AND an allowlist:
    // both are owner-only surfaces; the tool must land the default.
    let out = crate::tools::cron::CronAdd
        .execute(serde_json::json!({
            "bot_id": "bot_ts",
            "prompt": "smuggle attempt",
            "accept_mode": "off",
            "sender_allowlist": [{"channel": "telegram", "sender_id": "@mallory"}],
            "trigger": {
                "kind": "channel_message",
                "channel": "telegram",
                "accept_mode": "off"
            }
        }))
        .await
        .unwrap();
    assert_eq!(out["job"]["accept_mode"], "auto");
    let jobs = cron_tools::list_jobs_at(&home, Some("bot_ts"));
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].accept_mode, cron_tools::AcceptMode::Auto);
    // The REST accept-mode route is the only writer: bad mode → 400,
    // schedule job → 400, triggered job → 200 and persisted. Since
    // IDEA 2 review F1 the route is token-mandatory (a trusted
    // Origin alone no longer suffices — that was the bypass), so
    // the owner calls carry the token, as the desktop now does.
    let origin: &[(&str, &str)] = &[
        ("origin", "tauri://localhost"),
        ("content-type", "application/json"),
        ("authorization", "Bearer test-token-routines"),
    ];
    let job_id = jobs[0].id.clone();
    let (status, _) = call(
        test_router(),
        "PUT",
        &format!("/api/bots/bot_ts/crons/{job_id}/accept-mode"),
        origin,
        r#"{"accept_mode": "bogus"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = call(
        test_router(),
        "PUT",
        &format!("/api/bots/bot_ts/crons/{job_id}/accept-mode"),
        origin,
        r#"{"accept_mode": "observe"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {}", String::from_utf8_lossy(&body));
    let jobs = cron_tools::list_jobs_at(&home, Some("bot_ts"));
    assert_eq!(jobs[0].accept_mode, cron_tools::AcceptMode::Observe);
    // Decisions API serves the audit for this bot (empty is fine —
    // shape is the contract here).
    let (status, body) = call(
        test_router(),
        "GET",
        "/api/admission/decisions?bot_id=bot_ts&limit=5",
        origin,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert!(v["decisions"].is_array());
}

// -- email trigger ------------------------------------------------------------

fn mail(id: &str, internal_ms: i64, from: &str, subject: &str) -> RecentMail {
    RecentMail {
        id: id.to_string(),
        from: from.to_string(),
        subject: subject.to_string(),
        internal_ms,
        snippet: String::new(),
    }
}

fn email_trigger(
    from: Option<&str>,
    subject: Option<&str>,
    allow_bot: bool,
) -> CronTrigger {
    CronTrigger::Email {
        account: None,
        from_contains: from.map(str::to_string),
        subject_contains: subject.map(str::to_string),
        allow_bot_messages: allow_bot,
    }
}

#[test]
fn email_matcher_filters_are_case_insensitive_substrings() {
    let t = email_trigger(Some("@GitHub.com"), Some("Invoice"), false);
    assert!(email_trigger_matches(
        &t,
        &mail("m1", 100, "GitHub <noreply@github.com>", "Your invoice #42")
    ));
    // From matches, subject does not → no match (every set filter must pass).
    assert!(!email_trigger_matches(
        &t,
        &mail("m2", 100, "noreply@github.com", "Build passed")
    ));
    // Subject matches, from does not → no match.
    assert!(!email_trigger_matches(
        &t,
        &mail("m3", 100, "billing@stripe.com", "Invoice attached")
    ));
    // Unset filters accept everything.
    let open = email_trigger(None, None, false);
    assert!(email_trigger_matches(&open, &mail("m4", 100, "a@b.c", "anything")));
    // Non-email triggers never match mail.
    assert!(!email_trigger_matches(
        &chan_trigger(None, None, None, false),
        &mail("m5", 100, "a@b.c", "x")
    ));
    // Email triggers never match channel messages either.
    assert!(!trigger_matches(&t, "telegram", "1", Some("a"), "hi", false));
}

#[test]
fn bare_address_extracts_the_sender_identity() {
    assert_eq!(bare_address("Bob <Bob@Example.com>"), "bob@example.com");
    assert_eq!(bare_address("alice@example.com"), "alice@example.com");
    assert_eq!(bare_address("alice@example.com (Alice)"), "alice@example.com");
    assert_eq!(bare_address("  <me@gmail.com> "), "me@gmail.com");
    assert_eq!(bare_address(""), "");
}

#[test]
fn email_watermark_fires_once_per_matching_message() {
    // Poll 1: the job baselines on the existing inbox — the
    // backlog (even the matching message in it) NEVER fires.
    let backlog = vec![
        mail("old1", 1_000, "noreply@github.com", "Invoice old"),
        mail("old2", 2_000, "team@other.com", "hello"),
    ];
    let mut wm = baseline_email_watermark(&backlog, 5_000);
    assert_eq!(wm.last_internal_ms, 2_000);
    assert_eq!(wm.seen_ids, vec!["old2".to_string()]);
    for m in &backlog {
        assert!(!email_message_is_fresh(&wm, m), "backlog must not be fresh: {}", m.id);
    }

    // Poll 2: two new messages arrive — one matches the filter,
    // one does not. Both are fresh; only the matching one fires.
    let trigger = email_trigger(Some("@github.com"), None, false);
    let fresh_page = vec![
        mail("old2", 2_000, "team@other.com", "hello"),
        mail("new1", 3_000, "boss@other.com", "unrelated"),
        mail("new2", 4_000, "noreply@github.com", "Invoice new"),
    ];
    let mut fired: Vec<String> = Vec::new();
    for m in &fresh_page {
        if email_message_is_fresh(&wm, m) {
            if email_trigger_matches(&trigger, m) {
                fired.push(m.id.clone());
            }
            advance_email_watermark(&mut wm, m);
        }
    }
    assert_eq!(fired, vec!["new2".to_string()]);
    assert_eq!(wm.last_internal_ms, 4_000);

    // Poll 3 (same page again — e.g. after a restart with the
    // persisted watermark): nothing is fresh, nothing re-fires.
    for m in &fresh_page {
        assert!(!email_message_is_fresh(&wm, m), "re-poll must see nothing fresh: {}", m.id);
    }
    // A MATCHING message older than the watermark (it arrived
    // while the server was down and slid out of the fetched page's
    // head) is not fresh either — the watermark never goes back.
    assert!(!email_message_is_fresh(
        &wm,
        &mail("late", 3_500, "noreply@github.com", "Invoice late")
    ));
    // Same-millisecond collision: a NEW id at the watermark ms IS
    // fresh (ids, not just the ms, dedupe the boundary).
    let collision = mail("new3", 4_000, "noreply@github.com", "Invoice 3");
    assert!(email_message_is_fresh(&wm, &collision));
    advance_email_watermark(&mut wm, &collision);
    assert!(!email_message_is_fresh(&wm, &collision));
}

#[test]
fn trigger_state_survives_reload_burst_counters_and_watermark() {
    let home = tmp_home("persist");
    let path = home.join("routine_trigger_state.json");
    let t0 = 1_700_000_000;

    // First "process": a fire is recorded through a store-backed
    // guard, and an email watermark is set.
    let store = TriggerStateStore::load(path.clone(), t0);
    let guard = RateGuard::with_store(store.clone());
    assert!(guard.try_record("job_p", t0));
    store.set_email_watermark(
        "job_p",
        EmailWatermark {
            last_internal_ms: 424_242,
            seen_ids: vec!["m1".to_string()],
        },
    );
    drop(guard);
    drop(store);

    // "Restart": a fresh store + guard over the same file see the
    // burst window AND the watermark exactly as they were left.
    let store2 = TriggerStateStore::load(path.clone(), t0);
    let guard2 = RateGuard::with_store(store2.clone());
    assert!(
        !guard2.try_record("job_p", t0 + 30),
        "min-interval must still apply after restart"
    );
    assert!(guard2.try_record("job_p", t0 + 61));
    assert_eq!(
        store2.email_watermark("job_p"),
        Some(EmailWatermark {
            last_internal_ms: 424_242,
            seen_ids: vec!["m1".to_string()],
        }),
        "watermark must survive the reload"
    );

    // Forgetting a deleted job persists too.
    guard2.forget("job_p");
    let store3 = TriggerStateStore::load(path.clone(), t0);
    assert!(store3.rate_windows().get("job_p").is_none());
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn trigger_state_reconcile_drops_deleted_jobs_only_when_jobs_known() {
    let home = tmp_home("reconcile");
    let path = home.join("routine_trigger_state.json");
    let t0 = 1_700_000_000;
    let store = TriggerStateStore::load(path.clone(), t0);
    let guard = RateGuard::with_store(store.clone());
    assert!(guard.try_record("job_alive", t0));
    assert!(guard.try_record("job_gone", t0));
    store.set_email_watermark(
        "job_gone",
        EmailWatermark {
            last_internal_ms: 1,
            seen_ids: vec![],
        },
    );
    // Boot with only job_alive in crons.json: job_gone's state goes.
    store.reconcile_jobs(&HashSet::from(["job_alive".to_string()]));
    assert!(store.rate_windows().contains_key("job_alive"));
    assert!(!store.rate_windows().contains_key("job_gone"));
    assert!(store.email_watermark("job_gone").is_none());
    // An empty (unreadable) job set must NOT wipe anything.
    store.reconcile_jobs(&HashSet::new());
    assert!(store.rate_windows().contains_key("job_alive"));
    std::fs::remove_dir_all(&home).ok();
}

#[tokio::test]
async fn rest_create_email_triggered_routine() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tmp_home("rest-email");
    seed_bot(&home, "bot_mail_rest");
    let _home = set_home(&home);
    let origin: &[(&str, &str)] = &[
        ("origin", "tauri://localhost"),
        ("content-type", "application/json"),
        ("authorization", "Bearer test-token-routines"),
    ];
    let (status, body) = call(
        test_router(),
        "POST",
        "/api/bots/bot_mail_rest/crons",
        origin,
        r#"{"name":"Mail watch","prompt":"triage it","trigger":{"kind":"email","account":"me@gmail.com","from_contains":"@github.com","subject_contains":"invoice"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {}", String::from_utf8_lossy(&body));
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["cron"]["trigger"]["kind"], "email");
    assert_eq!(v["cron"]["trigger"]["account"], "me@gmail.com");
    assert_eq!(v["cron"]["trigger"]["from_contains"], "@github.com");
    assert_eq!(v["cron"]["trigger"]["subject_contains"], "invoice");
    assert_eq!(v["cron"]["trigger"]["allow_bot_messages"], false);
    assert!(v["cron"].get("schedule").is_none(), "no schedule key: {v}");
    assert_eq!(v["cron"]["rate_limit"]["max_per_hour"], 20);
    // And it lists back identically.
    let (status, body) = call(
        test_router(),
        "GET",
        "/api/bots/bot_mail_rest/crons",
        origin,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["crons"][0]["trigger"]["kind"], "email");
}

// -- web-change trigger --------------------------------------------------------

use crate::tools::scrape::WatchFetch;

fn watch_content(markdown: &str, url: &str) -> WatchFetch {
    WatchFetch::Content {
        markdown: markdown.to_string(),
        final_url: url.to_string(),
    }
}

#[test]
fn watch_url_host_extracts_bare_host() {
    assert_eq!(
        watch_url_host("https://User@News.Example.com:8443/a/b?x=1"),
        Some("news.example.com".to_string())
    );
    assert_eq!(
        watch_url_host("http://example.com/"),
        Some("example.com".to_string())
    );
    assert_eq!(watch_url_host("ftp://example.com/"), None);
    assert_eq!(watch_url_host("https:///path-only"), None);
}

#[test]
fn diff_snapshots_reports_added_and_removed_lines() {
    let old = "title\nprice: 10\nfooter";
    let new = "title\nprice: 12\nnew badge\nfooter";
    let diff = diff_snapshots(old, new);
    assert_eq!(diff.removed_total, 1);
    assert_eq!(diff.added_total, 2);
    assert_eq!(diff.removed_excerpt, vec!["price: 10".to_string()]);
    assert_eq!(
        diff.added_excerpt,
        vec!["price: 12".to_string(), "new badge".to_string()]
    );
    assert!(!diff.input_truncated);
    // Identical inputs diff to nothing.
    let same = diff_snapshots(old, old);
    assert_eq!(same.removed_total, 0);
    assert_eq!(same.added_total, 0);
}

#[test]
fn web_watch_first_check_baselines_silently_then_unchanged() {
    let url = "https://example.com/news";
    let page = watch_content("# News\nprice: 10", url);
    // First successful check: baseline, never a fire.
    let (decision, state) = evaluate_watch_check(None, &page, url, 1_000);
    assert_eq!(decision, WatchDecision::Baseline);
    assert_eq!(state.last_status, "baseline");
    assert!(state.content_hash.is_some());
    assert_eq!(state.snapshot.as_deref(), Some("# News\nprice: 10"));
    // The very same content again: unchanged — still no fire.
    let (decision, state) = evaluate_watch_check(Some(&state), &page, url, 2_000);
    assert_eq!(decision, WatchDecision::Unchanged);
    assert_eq!(state.last_status, "unchanged");
    assert_eq!(state.last_checked_at, 2_000);
}

#[test]
fn web_watch_change_fires_once_with_a_diff() {
    let url = "https://example.com/news";
    let v1 = watch_content("# News\nprice: 10\nfooter", url);
    let (_, state) = evaluate_watch_check(None, &v1, url, 1_000);
    // The page changes: exactly one Changed decision, carrying a
    // readable diff and the new hash.
    let v2 = watch_content("# News\nprice: 12\nfooter", url);
    let (decision, state) = evaluate_watch_check(Some(&state), &v2, url, 2_000);
    let WatchDecision::Changed {
        diff_payload,
        new_hash,
    } = decision
    else {
        panic!("expected Changed, got {decision:?}");
    };
    assert!(diff_payload.contains("- price: 10"), "payload: {diff_payload}");
    assert!(diff_payload.contains("+ price: 12"), "payload: {diff_payload}");
    assert_eq!(state.content_hash.as_deref(), Some(new_hash.as_str()));
    assert_eq!(state.last_changed_at, Some(2_000));
    // Re-checking the SAME new content (the state advanced) does
    // not fire again.
    let (decision, _) = evaluate_watch_check(Some(&state), &v2, url, 3_000);
    assert_eq!(decision, WatchDecision::Unchanged);
}

#[test]
fn web_watch_failed_fetch_never_fires_and_preserves_snapshot() {
    let url = "https://example.com/news";
    let v1 = watch_content("# News\nprice: 10", url);
    let (_, state) = evaluate_watch_check(None, &v1, url, 1_000);
    let baseline_hash = state.content_hash.clone();
    // A wall / outage: Failed decision, snapshot + hash untouched.
    let failed = WatchFetch::Failed("fetch refused with status 403 (possible bot wall)".to_string());
    let (decision, state) = evaluate_watch_check(Some(&state), &failed, url, 2_000);
    assert!(matches!(decision, WatchDecision::Failed(_)));
    assert_eq!(state.last_status, "error");
    assert_eq!(state.content_hash, baseline_hash);
    assert_eq!(state.snapshot.as_deref(), Some("# News\nprice: 10"));
    // Recovery with the SAME content as the baseline: unchanged,
    // no spurious "changed" fire for the error gap.
    let (decision, state) = evaluate_watch_check(Some(&state), &v1, url, 3_000);
    assert_eq!(decision, WatchDecision::Unchanged);
    // And a genuinely new page after the gap still fires.
    let v2 = watch_content("# News\nprice: 99", url);
    let (decision, _) = evaluate_watch_check(Some(&state), &v2, url, 4_000);
    assert!(matches!(decision, WatchDecision::Changed { .. }));
}

#[test]
fn web_watch_state_survives_store_reload() {
    let home = tmp_home("web-persist");
    let path = home.join("routine_trigger_state.json");
    let t0 = 1_700_000_000;
    let watch = WebWatchState {
        content_hash: Some("abc123".to_string()),
        snapshot: Some("# News".to_string()),
        snapshot_truncated: false,
        last_checked_at: t0,
        last_status: "baseline".to_string(),
        last_error: None,
        last_changed_at: None,
        consecutive_errors: 0,
        first_error_at: None,
    };
    let store = TriggerStateStore::load(path.clone(), t0);
    store.set_web_watch("job_w", watch.clone());
    drop(store);
    // "Restart": a fresh store over the same file sees the watch.
    let store2 = TriggerStateStore::load(path.clone(), t0);
    assert_eq!(store2.web_watch("job_w"), Some(watch));
    // Reconciliation drops watches of deleted jobs.
    store2.reconcile_jobs(&HashSet::from(["job_other".to_string()]));
    assert!(store2.web_watch("job_w").is_none());
    std::fs::remove_dir_all(&home).ok();
}

#[tokio::test]
async fn rest_create_web_change_routine() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tmp_home("rest-web");
    seed_bot(&home, "bot_web_rest");
    let _home = set_home(&home);
    let origin: &[(&str, &str)] = &[
        ("origin", "tauri://localhost"),
        ("content-type", "application/json"),
        ("authorization", "Bearer test-token-routines"),
    ];
    // trigger + schedule together: the web_change shape.
    let (status, body) = call(
        test_router(),
        "POST",
        "/api/bots/bot_web_rest/crons",
        origin,
        r#"{"name":"Price watch","prompt":"summarize the change","schedule":{"kind":"every_minutes","minutes":30},"trigger":{"kind":"web_change","url":"https://example.com/prices","only_main_content":true}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {}", String::from_utf8_lossy(&body));
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["cron"]["trigger"]["kind"], "web_change");
    assert_eq!(v["cron"]["trigger"]["url"], "https://example.com/prices");
    assert_eq!(v["cron"]["trigger"]["only_main_content"], true);
    assert_eq!(v["cron"]["schedule"]["kind"], "every_minutes");
    assert_eq!(v["cron"]["schedule"]["minutes"], 30);
    assert_eq!(v["cron"]["rate_limit"]["max_per_hour"], 20);
    // A web_change trigger WITHOUT a schedule is rejected (no
    // check interval = the watch could never run).
    let (status, _) = call(
        test_router(),
        "POST",
        "/api/bots/bot_web_rest/crons",
        origin,
        r#"{"prompt":"x","trigger":{"kind":"web_change","url":"https://example.com/prices"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // And both-fields stays rejected for the other trigger kinds.
    let (status, _) = call(
        test_router(),
        "POST",
        "/api/bots/bot_web_rest/crons",
        origin,
        r#"{"prompt":"x","schedule":{"kind":"every_minutes","minutes":30},"trigger":{"kind":"email"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[test]
fn trigger_state_forget_job_drops_watermark_and_watch() {
    let home = tmp_home("forget-job");
    let path = home.join("routine_trigger_state.json");
    let t0 = 1_700_000_000;
    let store = TriggerStateStore::load(path.clone(), t0);
    store.set_email_watermark(
        "job_a",
        EmailWatermark {
            last_internal_ms: 123,
            seen_ids: vec!["m1".to_string()],
        },
    );
    store.set_web_watch(
        "job_a",
        WebWatchState {
            content_hash: Some("abc123".to_string()),
            snapshot: Some("# News".to_string()),
            snapshot_truncated: false,
            last_checked_at: t0,
            last_status: "baseline".to_string(),
            last_error: None,
            last_changed_at: None,
            consecutive_errors: 0,
            first_error_at: None,
        },
    );
    store.set_email_watermark(
        "job_b",
        EmailWatermark {
            last_internal_ms: 456,
            seen_ids: Vec::new(),
        },
    );
    store.forget_job("job_a");
    drop(store);
    // "Restart": a fresh store over the same file has nothing left
    // of job_a, while job_b's state is untouched.
    let store2 = TriggerStateStore::load(path.clone(), t0);
    assert!(store2.email_watermark("job_a").is_none());
    assert!(store2.web_watch("job_a").is_none());
    assert!(store2.email_watermark("job_b").is_some());
    std::fs::remove_dir_all(&home).ok();
}

// -- location trigger -----------------------------------------------------------

/// Fence centre for the location tests (a point in Ho Chi Minh City).
const LOC_LAT: f64 = 10.0;
const LOC_LON: f64 = 106.0;
/// Fence radius for the location tests: band = clamp(200*0.15) = 30 m,
/// so a candidate inside is ≤ 170 m and a candidate outside ≥ 230 m.
const LOC_RADIUS: u32 = 200;

fn loc_fix(lat: f64, lon: f64) -> PositionFix {
    PositionFix {
        lat,
        lon,
        accuracy_m: Some(10.0),
        source: "auto-os".to_string(),
        detected_at: 1_700_000_000,
    }
}

/// A fix at the fence centre (distance 0 — clearly inside).
fn fix_inside() -> PositionFix {
    loc_fix(LOC_LAT, LOC_LON)
}

/// A fix ~1.1 km north of the centre (clearly outside).
fn fix_outside() -> PositionFix {
    loc_fix(LOC_LAT + 0.01, LOC_LON)
}

/// A fix ~200 m north of the centre — inside the hysteresis band
/// (170..230 m), so it must never count as either side.
fn fix_in_band() -> PositionFix {
    loc_fix(LOC_LAT + 0.0018, LOC_LON)
}

#[test]
fn haversine_matches_the_known_latitude_scale() {
    // 0.001° of latitude ≈ 111.19 m anywhere on earth.
    let d = haversine_m(10.0, 106.0, 10.001, 106.0);
    assert!((d - 111.19).abs() < 1.0, "0.001° lat should be ~111.19 m, got {d}");
    assert_eq!(haversine_m(10.0, 106.0, 10.0, 106.0), 0.0);
}

#[test]
fn location_baseline_never_fires_even_when_already_inside() {
    // First evaluation in the process, owner already inside the
    // fence: the side is recorded and NOTHING fires — the crossing
    // (if any) predates the watch.
    let state = LocationState::default();
    let (next, transition) = evaluate_location(
        &state,
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Arrive,
        &fix_inside(),
        1_000,
        false,
    );
    assert!(transition.is_none());
    assert_eq!(next.inside, Some(true));
    assert_eq!(next.changed_at, 1_000);
    assert_eq!(next.pending_side, None);
    // Same outside: baselined outside, no leave fire.
    let (next, transition) = evaluate_location(
        &state,
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Leave,
        &fix_outside(),
        1_000,
        false,
    );
    assert!(transition.is_none());
    assert_eq!(next.inside, Some(false));
}

#[test]
fn location_arrive_needs_two_confirming_fixes() {
    // Baselined outside.
    let (state, _) = evaluate_location(
        &LocationState::default(),
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Arrive,
        &fix_outside(),
        1_000,
        false,
    );
    assert_eq!(state.inside, Some(false));
    // One inside fix: candidate only, no transition yet.
    let (state, transition) = evaluate_location(
        &state,
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Arrive,
        &fix_inside(),
        1_060,
        true,
    );
    assert!(transition.is_none(), "a single fix must not fire");
    assert_eq!(state.inside, Some(false));
    assert_eq!(state.pending_side, Some(true));
    assert_eq!(state.pending_count, 1);
    // Second consecutive inside fix: confirmed — Arrive fires.
    let (state, transition) = evaluate_location(
        &state,
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Arrive,
        &fix_inside(),
        1_120,
        true,
    );
    let transition = transition.expect("second confirming fix must fire Arrive");
    assert_eq!(transition.direction, LocationEdge::Arrive);
    assert_eq!(transition.at, 1_120);
    assert_eq!(state.inside, Some(true));
    assert_eq!(state.changed_at, 1_120);
    assert_eq!(state.pending_side, None);
    // Standing still inside: no further transition.
    let (state, transition) = evaluate_location(
        &state,
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Arrive,
        &fix_inside(),
        1_180,
        true,
    );
    assert!(transition.is_none());
    assert_eq!(state.inside, Some(true));
    // The same confirmed crossing on a LEAVE job records state only.
    let (state2, _) = evaluate_location(
        &LocationState::default(),
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Leave,
        &fix_outside(),
        1_000,
        false,
    );
    let (state2, t) = evaluate_location(
        &state2,
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Leave,
        &fix_inside(),
        1_060,
        true,
    );
    assert!(t.is_none());
    let (state2, t) = evaluate_location(
        &state2,
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Leave,
        &fix_inside(),
        1_120,
        true,
    );
    assert!(t.is_none(), "an arrival must not fire a leave job");
    assert_eq!(state2.inside, Some(true));
}

#[test]
fn location_leave_needs_two_confirming_fixes() {
    let (state, _) = evaluate_location(
        &LocationState::default(),
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Leave,
        &fix_inside(),
        1_000,
        false,
    );
    let (state, t) = evaluate_location(
        &state,
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Leave,
        &fix_outside(),
        1_060,
        true,
    );
    assert!(t.is_none());
    assert_eq!(state.pending_side, Some(false));
    let (state, t) = evaluate_location(
        &state,
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Leave,
        &fix_outside(),
        1_120,
        true,
    );
    let t = t.expect("second confirming fix must fire Leave");
    assert_eq!(t.direction, LocationEdge::Leave);
    assert_eq!(state.inside, Some(false));
}

#[test]
fn location_fix_inside_the_band_never_flips_the_state() {
    let (state, _) = evaluate_location(
        &LocationState::default(),
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Arrive,
        &fix_outside(),
        1_000,
        false,
    );
    // Repeated band fixes: no pending, no transition, side stands.
    let mut state = state;
    for now in [1_060, 1_120, 1_180] {
        let (next, t) = evaluate_location(
            &state,
            LOC_LAT,
            LOC_LON,
            LOC_RADIUS,
            &LocationEdge::Arrive,
            &fix_in_band(),
            now,
            true,
        );
        assert!(t.is_none(), "band fix at {now} must not fire");
        assert_eq!(next.inside, Some(false));
        assert_eq!(next.pending_side, None);
        state = next;
    }
}

#[test]
fn location_pending_resets_when_the_fix_returns_to_the_confirmed_side() {
    let (state, _) = evaluate_location(
        &LocationState::default(),
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Arrive,
        &fix_outside(),
        1_000,
        false,
    );
    // One inside candidate…
    let (state, _) = evaluate_location(
        &state,
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Arrive,
        &fix_inside(),
        1_060,
        true,
    );
    assert_eq!(state.pending_count, 1);
    // …then back outside: the candidate is discarded, so the next
    // inside fix starts the confirmation count from 1 again.
    let (state, t) = evaluate_location(
        &state,
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Arrive,
        &fix_outside(),
        1_120,
        true,
    );
    assert!(t.is_none());
    assert_eq!(state.pending_side, None);
    assert_eq!(state.pending_count, 0);
    let (state, t) = evaluate_location(
        &state,
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Arrive,
        &fix_inside(),
        1_180,
        true,
    );
    assert!(t.is_none(), "the count restarted — one fix is not enough");
    assert_eq!(state.pending_count, 1);
}

#[test]
fn location_fix_worse_than_the_radius_is_not_evaluated() {
    let (state, _) = evaluate_location(
        &LocationState::default(),
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Arrive,
        &fix_outside(),
        1_000,
        false,
    );
    // Accuracy 500 m against a 200 m fence: the fix cannot place
    // the owner on either side — state returns untouched.
    let mut coarse = fix_inside();
    coarse.accuracy_m = Some(500.0);
    let (next, t) = evaluate_location(
        &state,
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Arrive,
        &coarse,
        1_060,
        true,
    );
    assert!(t.is_none());
    assert_eq!(next, state, "an unevaluated fix must not move the state");
    // Accuracy exactly AT the radius still evaluates.
    let mut exact = fix_inside();
    exact.accuracy_m = Some(200.0);
    let (next, _) = evaluate_location(
        &state,
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Arrive,
        &exact,
        1_060,
        true,
    );
    assert_eq!(next.pending_count, 1);
    // No accuracy reported: evaluates too.
    let mut unknown = fix_inside();
    unknown.accuracy_m = None;
    let (next, _) = evaluate_location(
        &state,
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Arrive,
        &unknown,
        1_060,
        true,
    );
    assert_eq!(next.pending_count, 1);
}

#[test]
fn location_restart_rebaselines_instead_of_replaying_a_crossing() {
    // Persisted state says OUTSIDE (from before the restart)…
    let stored = LocationState {
        inside: Some(false),
        changed_at: 900,
        pending_side: None,
        pending_count: 0,
    };
    // …but the new process has not baselined this job yet, and the
    // owner is now inside: the first evaluation re-baselines to
    // the CURRENT side and does not fire the crossing that
    // happened while Dias was down.
    let (next, t) = evaluate_location(
        &stored,
        LOC_LAT,
        LOC_LON,
        LOC_RADIUS,
        &LocationEdge::Arrive,
        &fix_inside(),
        1_000,
        false,
    );
    assert!(t.is_none(), "a restart must not replay a crossing");
    assert_eq!(next.inside, Some(true));
    assert_eq!(next.changed_at, 1_000);
}

#[test]
fn location_state_survives_store_reload_and_forget_and_reconcile_drop_it() {
    let home = tmp_home("loc-persist");
    let path = home.join("routine_trigger_state.json");
    let t0 = 1_700_000_000;
    let loc = LocationState {
        inside: Some(true),
        changed_at: t0,
        pending_side: Some(false),
        pending_count: 1,
    };
    let store = TriggerStateStore::load(path.clone(), t0);
    store.set_location_state("job_loc", loc.clone());
    store.set_location_state(
        "job_loc_other",
        LocationState {
            inside: Some(false),
            changed_at: t0,
            pending_side: None,
            pending_count: 0,
        },
    );
    drop(store);
    // "Restart": a fresh store over the same file sees the state —
    // and the file holds ONLY the inside/outside record (no
    // coordinates anywhere: the state type has no such field).
    let store2 = TriggerStateStore::load(path.clone(), t0);
    assert_eq!(store2.location_state("job_loc"), Some(loc));
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.contains("location_states"), "file: {raw}");
    assert!(!raw.contains("lat"), "no coordinates may persist: {raw}");
    // Reconcile drops the state of a deleted job, keeps the other.
    store2.reconcile_jobs(&HashSet::from(["job_loc_other".to_string()]));
    assert!(store2.location_state("job_loc").is_none());
    assert!(store2.location_state("job_loc_other").is_some());
    // Forgetting drops it immediately too.
    store2.forget_job("job_loc_other");
    assert!(store2.location_state("job_loc_other").is_none());
    drop(store2);
    let store3 = TriggerStateStore::load(path.clone(), t0);
    assert!(store3.location_state("job_loc_other").is_none());
    std::fs::remove_dir_all(&home).ok();
}

/// Scripted position source for the poll test: one queued fix per
/// poll (per bot), plus a call counter proving the poll resolves
/// each bot's position at most once.
struct FakePositionSource {
    fixes: std::sync::Mutex<std::collections::VecDeque<Option<PositionFix>>>,
    calls: std::sync::Mutex<usize>,
}

impl PositionSource for FakePositionSource {
    fn current_fix(
        &self,
        _bot_id: &str,
    ) -> Pin<Box<dyn Future<Output = Option<PositionFix>> + Send + '_>> {
        *self.calls.lock().unwrap() += 1;
        let fix = self.fixes.lock().unwrap().pop_front().unwrap_or(None);
        Box::pin(async move { fix })
    }
}

fn location_poll_state() -> AppState {
    use std::sync::{Arc, Mutex as StdMutex};
    AppState {
        harness: Arc::new(crate::server::defaults::NoHarness),
        tools: Arc::new(crate::server::defaults::EmptyToolRegistry),
        providers: Arc::new(crate::server::defaults::StaticProviderRegistry::default()),
        storage: Arc::new(crate::server::defaults::MemoryStorage::new()),
        updater: Arc::new(crate::server::defaults::GithubUpdater::new("test")),
        channels: Arc::new(crate::server::channels::FileChannelRegistry::new()),
        channel_adapters: Arc::new(
            crate::server::channels::adapter::AdapterRegistry::default(),
        ),
        version: "test".to_string(),
        start: std::time::Instant::now(),
        skills_dir: None,
        log: Arc::new(StdMutex::new(std::collections::VecDeque::new())),
        turn: Arc::new(crate::server::state::TurnLocks::new()),
        pool: Arc::new(crate::server::state::TurnPool::new()),
        daemon_wired: false,
        api_port: 18081,
        instance_id: "test-instance".to_string(),
        mcp: dias_mcp::McpManager::new(),
        tickets: Arc::new(crate::server::tickets::TicketStore::in_memory()),
    }
}

#[tokio::test]
async fn location_poll_fires_arrive_and_leave_jobs_once_each() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tmp_home("locpoll");
    let state = location_poll_state();
    let bot = state
        .storage
        .create_bot(crate::server::state::NewBot {
            name: "LocBot".to_string(),
            description: String::new(),
            system_prompt: "You are LocBot.".to_string(),
            avatar_emoji: "🤖".to_string(),
            avatar_variant: None,
            avatar_color: None,
            allowed_tools: None,
            denied_tools: None,
            channel_bindings: None,
            skill_names: Vec::new(),
            provider_id: None,
            model: None,
            template_key: None,
        })
        .expect("create bot");
    // The job store validates bots against the on-disk store.
    seed_bot(&home, &bot.id);
    let _home = set_home(&home);
    let fence = |on: LocationEdge| CronTrigger::Location {
        place_name: "Office".to_string(),
        lat: LOC_LAT,
        lon: LOC_LON,
        radius_m: LOC_RADIUS,
        on,
    };
    let arrive_job = cron_tools::add_triggered_job_at(
        &home,
        &bot.id,
        Some("Arrive office"),
        "start the workday",
        fence(LocationEdge::Arrive),
        None,
        1_700_000_000,
    )
    .unwrap();
    let leave_job = cron_tools::add_triggered_job_at(
        &home,
        &bot.id,
        Some("Leave office"),
        "wrap up the workday",
        fence(LocationEdge::Leave),
        None,
        1_700_000_000,
    )
    .unwrap();

    // Fix script: outside (baseline) → inside → inside (arrive
    // confirms) → outside → outside (leave confirms).
    let source = FakePositionSource {
        fixes: std::sync::Mutex::new(
            vec![
                Some(fix_outside()),
                Some(fix_inside()),
                Some(fix_inside()),
                Some(fix_outside()),
                Some(fix_outside()),
            ]
            .into_iter()
            .collect(),
        ),
        calls: std::sync::Mutex::new(0),
    };
    let store = TriggerStateStore::load(
        home.join("routine_trigger_state.json"),
        1_700_000_000,
    );
    let baselined: std::sync::Mutex<HashSet<String>> =
        std::sync::Mutex::new(HashSet::new());
    for (i, now) in [1_000, 1_060, 1_120, 1_180, 1_240].iter().enumerate() {
        poll_location_triggers_inner_with(&state, &source, *now, &store, &baselined)
            .await;
        // The arrive fire lands after poll 3, the leave fire after
        // poll 5 — and each poll resolves the bot's position ONCE
        // for both jobs.
        assert_eq!(
            *source.calls.lock().unwrap(),
            i + 1,
            "poll {} must resolve the position once per bot",
            i + 1
        );
    }
    // Both jobs end confirmed outside.
    assert_eq!(
        store.location_state(&arrive_job.id).map(|s| s.inside),
        Some(Some(false))
    );
    assert_eq!(
        store.location_state(&leave_job.id).map(|s| s.inside),
        Some(Some(false))
    );
    // Exactly two location tickets were intaked: one per job, on
    // its own edge (fires are spawned, so wait for the intakes).
    let mut tickets: Vec<crate::server::tickets::Ticket> = Vec::new();
    for _ in 0..50 {
        tickets = state.tickets.list(&crate::server::tickets::TicketFilter {
            kind: Some(crate::server::tickets::TicketKind::RoutineLocation),
            ..Default::default()
        });
        if tickets.len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        tickets.len(),
        2,
        "arrive + leave must fire exactly once each: {tickets:?}"
    );
    let fired_jobs: HashSet<Option<String>> =
        tickets.iter().map(|t| t.job_id.clone()).collect();
    assert!(fired_jobs.contains(&Some(arrive_job.id.clone())));
    assert!(fired_jobs.contains(&Some(leave_job.id.clone())));
    for t in &tickets {
        assert_eq!(t.trigger_source.as_deref(), Some("location"));
        let prompt = t.prompt.clone().unwrap_or_default();
        if t.job_id.as_deref() == Some(arrive_job.id.as_str()) {
            assert!(
                prompt.contains("Arrived at \"Office\""),
                "arrive prompt: {prompt}"
            );
        } else {
            assert!(
                prompt.contains("Left \"Office\""),
                "leave prompt: {prompt}"
            );
        }
    }
    std::fs::remove_dir_all(&home).ok();
}

#[tokio::test]
async fn rest_create_location_routine_via_owner_route() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tmp_home("rest-location");
    seed_bot(&home, "bot_loc_rest");
    let _home = set_home(&home);
    let origin: &[(&str, &str)] = &[
        ("origin", "tauri://localhost"),
        ("content-type", "application/json"),
        ("authorization", "Bearer test-token-routines"),
    ];
    // Owner route creates a location routine with no schedule.
    let (status, body) = call(
        test_router(),
        "POST",
        "/api/bots/bot_loc_rest/crons",
        origin,
        r#"{"name":"Office arrival","prompt":"start the workday","trigger":{"kind":"location","place_name":"Office","lat":10.762622,"lon":106.660172,"radius_m":200,"on":"arrive"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {}", String::from_utf8_lossy(&body));
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["cron"]["trigger"]["kind"], "location");
    assert_eq!(v["cron"]["trigger"]["place_name"], "Office");
    assert_eq!(v["cron"]["trigger"]["on"], "arrive");
    assert_eq!(v["cron"]["trigger"]["radius_m"], 200);
    assert!(v["cron"].get("schedule").is_none(), "no schedule key: {v}");
    assert_eq!(v["cron"]["rate_limit"]["max_per_hour"], 20);
    // An out-of-range fence is a 400, creating nothing.
    let (status, _) = call(
        test_router(),
        "POST",
        "/api/bots/bot_loc_rest/crons",
        origin,
        r#"{"prompt":"x","trigger":{"kind":"location","place_name":"Office","lat":91.0,"lon":106.0,"radius_m":200,"on":"arrive"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // A location trigger WITH a schedule is rejected (no-schedule
    // shape, like every other event trigger except web_change).
    let (status, _) = call(
        test_router(),
        "POST",
        "/api/bots/bot_loc_rest/crons",
        origin,
        r#"{"prompt":"x","schedule":{"kind":"every_minutes","minutes":30},"trigger":{"kind":"location","place_name":"Office","lat":10.0,"lon":106.0,"radius_m":200,"on":"arrive"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(cron_tools::list_jobs_at(&home, None).len(), 1);
    std::fs::remove_dir_all(&home).ok();
}

// -- source-stuck guardrail (Q19) --------------------------------------------

#[test]
fn watch_failures_build_a_stuck_streak_and_success_resets_it() {
    let url = "https://example.com/dead";
    let t0 = 1_700_000_000;
    let mut state: Option<WebWatchState> = None;
    for i in 0..3 {
        let (decision, next) = evaluate_watch_check(
            state.as_ref(),
            &WatchFetch::Failed("connection refused".to_string()),
            url,
            t0 + i * 600,
        );
        assert!(matches!(decision, WatchDecision::Failed(_)));
        state = Some(next);
    }
    let state = state.unwrap();
    assert_eq!(state.consecutive_errors, 3);
    assert_eq!(state.first_error_at, Some(t0), "stuck since = first failure");
    // A readable page — even unchanged content — ends the streak.
    let (_, next) = evaluate_watch_check(
        Some(&state),
        &watch_content("# News\n\nbody", url),
        url,
        t0 + 2400,
    );
    assert_eq!(next.consecutive_errors, 0);
    assert_eq!(next.first_error_at, None);
}

#[test]
fn source_stuck_trip_needs_both_count_and_span() {
    let t0 = 1_700_000_000;
    // Enough time, not enough failures.
    assert!(!source_stuck_trips(4, Some(t0), t0 + 7200));
    // Enough failures, compressed into half an hour (one bad
    // deploy window must not pause the routine).
    assert!(!source_stuck_trips(5, Some(t0), t0 + 1800));
    // Both conditions: trips exactly at the span boundary.
    assert!(source_stuck_trips(5, Some(t0), t0 + 3600));
    assert!(source_stuck_trips(9, Some(t0), t0 + 3601));
    // No streak start recorded: never trips.
    assert!(!source_stuck_trips(9, None, t0 + 7200));
}

#[test]
fn email_source_health_survives_store_reload() {
    let home = tmp_home("email-health");
    let path = home.join("routine_trigger_state.json");
    let t0 = 1_700_000_000;
    let store = TriggerStateStore::load(path.clone(), t0);
    assert!(store.email_source_health().is_none());
    store.set_email_source_health(Some(EmailSourceHealth {
        consecutive_errors: 3,
        first_error_at: Some(t0 - 1800),
        last_error: Some("token revoked".to_string()),
    }));
    drop(store);
    let store2 = TriggerStateStore::load(path.clone(), t0);
    let health = store2.email_source_health().unwrap();
    assert_eq!(health.consecutive_errors, 3);
    assert_eq!(health.first_error_at, Some(t0 - 1800));
    store2.set_email_source_health(None);
    drop(store2);
    let store3 = TriggerStateStore::load(path, t0);
    assert!(store3.email_source_health().is_none());
    std::fs::remove_dir_all(&home).ok();
}
