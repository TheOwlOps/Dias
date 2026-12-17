//! Tests for routine drafts: the store round-trip + cap, the
//! `routine_draft` tool (stages a draft, never a job), and the
//! owner list/discard endpoints with bot scoping.

use super::*;
use crate::server::state::AppState;
use crate::storage::{NewBot, Storage as SqlStorage};
use crate::tools::cron::{CronSchedule, CronTrigger};
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::Value;
use tower::ServiceExt;

fn tmp_home(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dias-draft-test-{tag}-{}-{}",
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
            name: "Draft Test Bot".to_string(),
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

fn daily() -> CronSchedule {
    CronSchedule::DailyAt {
        time: "09:00".to_string(),
    }
}

// -- store --------------------------------------------------------------------

#[test]
fn draft_store_round_trip_and_bot_scoping() {
    let home = tmp_home("store");
    let draft = add_draft_at(
        &home,
        "bot_a",
        Some("Morning digest"),
        "summarize the night",
        Some(daily()),
        None,
        Some("telegram:42".to_string()),
        1_700_000_000,
    )
    .unwrap();
    assert!(draft.id.starts_with("draft_"), "id: {}", draft.id);
    assert_eq!(draft.id.len(), "draft_".len() + 16);
    // Persisted on disk, owner-only.
    let path = home.join("routine-drafts.json");
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.contains("summarize the night"), "file: {raw}");
    assert!(raw.contains("\"daily_at\""), "file: {raw}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "drafts file must be owner-only");
    }
    // Reload: identical draft back; other bots see nothing.
    let listed = list_drafts_at(&home, "bot_a");
    assert_eq!(listed, vec![draft.clone()]);
    assert!(list_drafts_at(&home, "bot_b").is_empty());
    // Trigger-shaped drafts round-trip too.
    let trig = add_draft_at(
        &home,
        "bot_a",
        None,
        "react",
        None,
        Some(CronTrigger::ChannelMessage {
            channel: "telegram".to_string(),
            chat_id: None,
            sender: None,
            keyword: Some("deploy".to_string()),
            allow_bot_messages: false,
        }),
        None,
        1_700_000_100,
    )
    .unwrap();
    assert!(matches!(
        list_drafts_at(&home, "bot_a")[1].trigger,
        Some(CronTrigger::ChannelMessage { .. })
    ));
    // Removal is bot-scoped: bot_b cannot discard bot_a's draft.
    assert!(!remove_draft_at(&home, "bot_b", &draft.id).unwrap());
    assert!(remove_draft_at(&home, "bot_a", &draft.id).unwrap());
    assert!(!remove_draft_at(&home, "bot_a", &draft.id).unwrap());
    let remaining = list_drafts_at(&home, "bot_a");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, trig.id);
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn draft_cap_is_enforced_per_bot() {
    let home = tmp_home("cap");
    for i in 0..MAX_DRAFTS_PER_BOT {
        add_draft_at(&home, "bot_cap", None, &format!("d{i}"), Some(daily()), None, None, 100)
            .unwrap();
    }
    let err = add_draft_at(&home, "bot_cap", None, "one too many", Some(daily()), None, None, 100)
        .unwrap_err();
    assert!(
        err.to_string().contains("clear"),
        "cap error must tell the bot to ask the owner to clear drafts: {err}"
    );
    // Another bot is unaffected.
    add_draft_at(&home, "bot_other", None, "fine", Some(daily()), None, None, 100).unwrap();
    std::fs::remove_dir_all(&home).ok();
}

// -- tool ---------------------------------------------------------------------

#[tokio::test]
async fn routine_draft_tool_stages_draft_and_creates_no_job() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    use crate::tools::Tool as _;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tmp_home("tool");
    seed_bot(&home, "bot_draft");
    let _home = set_home(&home);

    let out = crate::tools::cron::RoutineDraftTool
        .execute(serde_json::json!({
            "bot_id": "bot_draft",
            "name": "Deploy watch",
            "prompt": "check the deploy",
            "trigger": {"kind": "channel_message", "channel": "telegram", "keyword": "deploy"}
        }))
        .await
        .unwrap();
    assert_eq!(out["status"], "staged");
    let draft_id = out["draft_id"].as_str().unwrap().to_string();
    assert!(draft_id.starts_with("draft_"));
    // The draft is staged…
    let drafts = list_drafts_at(&home, "bot_draft");
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].id, draft_id);
    assert_eq!(drafts[0].name.as_deref(), Some("Deploy watch"));
    // …and NO job was created: crons.json holds nothing.
    assert!(
        crate::tools::cron::list_jobs_at(&home, None).is_empty(),
        "staging a draft must not create a cron job"
    );
    // Schedule-shaped drafts work too.
    let out = crate::tools::cron::RoutineDraftTool
        .execute(serde_json::json!({
            "bot_id": "bot_draft",
            "prompt": "morning digest",
            "schedule": {"kind": "daily_at", "time": "8:05"}
        }))
        .await
        .unwrap();
    assert_eq!(out["status"], "staged");
    // Webhook triggers are rejected (no secret in a draft), exactly
    // like cron_add rejects them.
    let err = crate::tools::cron::RoutineDraftTool
        .execute(serde_json::json!({
            "bot_id": "bot_draft",
            "prompt": "hook",
            "trigger": {"kind": "webhook"}
        }))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("desktop"), "err: {err}");
    // Validation parity with cron_add: sub-floor interval + unknown bot.
    assert!(crate::tools::cron::RoutineDraftTool
        .execute(serde_json::json!({
            "bot_id": "bot_draft",
            "prompt": "too fast",
            "schedule": {"kind": "every_minutes", "minutes": 1}
        }))
        .await
        .is_err());
    assert!(crate::tools::cron::RoutineDraftTool
        .execute(serde_json::json!({
            "bot_id": "bot_ghost",
            "prompt": "boo",
            "schedule": {"kind": "daily_at", "time": "09:00"}
        }))
        .await
        .is_err());
    std::fs::remove_dir_all(&home).ok();
}

// -- endpoints ------------------------------------------------------------------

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

#[tokio::test]
async fn draft_endpoints_list_discard_and_scope_by_bot() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _lock = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = tmp_home("endpoints");
    seed_bot(&home, "bot_ep");
    let _home = set_home(&home);
    let auth: &[(&str, &str)] = &[("authorization", "Bearer test-token-drafts")];
    let router = || {
        crate::server::router_with_token(
            AppState::with_defaults(),
            "test-token-drafts".to_string(),
        )
    };
    let mine = add_draft_at(&home, "bot_ep", None, "mine", Some(daily()), None, None, 100).unwrap();
    add_draft_at(&home, "bot_other", None, "theirs", Some(daily()), None, None, 100).unwrap();

    // List: only this bot's drafts.
    let (status, body) = call(router(), "GET", "/api/bots/bot_ep/routine-drafts", auth, "").await;
    assert_eq!(status, StatusCode::OK, "body: {}", String::from_utf8_lossy(&body));
    let v: Value = serde_json::from_slice(&body).unwrap();
    let drafts = v["drafts"].as_array().unwrap();
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0]["id"], mine.id);
    assert_eq!(drafts[0]["prompt"], "mine");

    // Discard under the WRONG bot → 404, draft survives.
    let (status, _) = call(
        router(),
        "DELETE",
        &format!("/api/bots/bot_other/routine-drafts/{}", mine.id),
        auth,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(list_drafts_at(&home, "bot_ep").len(), 1);

    // Discard under the owner bot → 200 {ok:true}; again → 404.
    let (status, body) = call(
        router(),
        "DELETE",
        &format!("/api/bots/bot_ep/routine-drafts/{}", mine.id),
        auth,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["ok"], true);
    let (status, _) = call(
        router(),
        "DELETE",
        &format!("/api/bots/bot_ep/routine-drafts/{}", mine.id),
        auth,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    std::fs::remove_dir_all(&home).ok();
}

// Bughunt 2026-11-05 lane 4: a torn routine-drafts.json must not be
// silently destroyed by the next save — quarantine before overwrite.
#[test]
fn save_quarantines_unparseable_existing_drafts_file() {
    let home = tmp_home("quarantine");
    let path = home.join("routine-drafts.json");
    let torn = "{\"drafts\":[{\"id\":\"d1\"";
    std::fs::write(&path, torn).unwrap();
    save_drafts_at(&path, &[]).expect("save over torn file");
    assert_eq!(load_drafts_at(&path).len(), 0);
    let asides: Vec<_> = std::fs::read_dir(&home)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
        .collect();
    assert_eq!(asides.len(), 1, "expected exactly one quarantined file in {home:?}");
    assert_eq!(std::fs::read_to_string(asides[0].path()).unwrap(), torn);
}

#[test]
fn remove_drafts_for_bot_at_purges_only_that_bot() {
    let home = tmp_home("purge");
    seed_bot(&home, "bot_x");
    seed_bot(&home, "bot_y");
    add_draft_at(&home, "bot_x", None, "x one", Some(daily()), None, None, 100).unwrap();
    add_draft_at(&home, "bot_x", None, "x two", Some(daily()), None, None, 101).unwrap();
    add_draft_at(&home, "bot_y", None, "y one", Some(daily()), None, None, 102).unwrap();
    assert_eq!(remove_drafts_for_bot_at(&home, "bot_x").unwrap(), 2);
    assert!(list_drafts_at(&home, "bot_x").is_empty());
    assert_eq!(list_drafts_at(&home, "bot_y").len(), 1);
    // Idempotent: a second purge removes nothing.
    assert_eq!(remove_drafts_for_bot_at(&home, "bot_x").unwrap(), 0);
    std::fs::remove_dir_all(&home).ok();
}
