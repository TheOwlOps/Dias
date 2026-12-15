//! Primary Bot P1 tests (design §7, P1 row): designation storage on
//! both backends, the owner-only designation routes + `is_primary`
//! response join, delete-bot clearing, boot reconciliation of stale
//! pending DMs, the coordination block's placement (the primary's
//! 1:1 turns only — never group / routine / other bots' turns), the
//! S4 `force_agent` pin, and the global DM results return path into
//! the sender's 1:1 prompt.
//!
//! Everything runs against in-memory / temp-DB state and a
//! capturing harness — no live provider is touched. The live §8
//! drills are P4's job.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Instant,
};

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use serde_json::{json, Map, Value};
use tower::ServiceExt;

use super::{
    defaults::{EmptyToolRegistry, GithubUpdater, MemoryStorage, StaticProviderRegistry},
    router_with_token,
    routes::bots::run_bot_message_turn,
    state::{
        now_epoch, AppState, Bot, BoxFuture, Harness, NewBot, Storage, TurnRequest, TurnResult,
    },
};
use crate::groups::dm::{BotDM, DmStatus};
use crate::server::channels::FileChannelRegistry;

// ---------------------------------------------------------------------------
// Capturing harness + state builder
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Captured {
    system_prompt: Option<String>,
    prompt: String,
    force_agent: bool,
}

struct CaptureHarness {
    seen: Arc<Mutex<Vec<Captured>>>,
}

impl Harness for CaptureHarness {
    fn is_configured(&self) -> bool {
        true
    }

    fn run_turn(
        &self,
        req: TurnRequest,
    ) -> BoxFuture<'_, Result<TurnResult, super::state::TurnError>> {
        self.seen.lock().unwrap().push(Captured {
            system_prompt: req.system_prompt.clone(),
            prompt: req.prompt.clone(),
            force_agent: req.force_agent,
        });
        Box::pin(async move {
            Ok(TurnResult {
                reply: "captured reply".to_string(),
                strategy: "capture".to_string(),
                errors: Map::new(),
            })
        })
    }
}

fn test_state() -> (AppState, Arc<MemoryStorage>, Arc<Mutex<Vec<Captured>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let storage = Arc::new(MemoryStorage::new());
    let state = AppState {
        harness: Arc::new(CaptureHarness { seen: seen.clone() }),
        tools: Arc::new(EmptyToolRegistry),
        providers: Arc::new(StaticProviderRegistry::default()),
        storage: storage.clone(),
        updater: Arc::new(GithubUpdater::new("test")),
        channels: Arc::new(FileChannelRegistry::new()),
        channel_adapters: Arc::new(crate::server::channels::adapter::AdapterRegistry::default()),
        version: "test".to_string(),
        start: Instant::now(),
        skills_dir: None,
        log: Arc::new(Mutex::new(VecDeque::new())),
        turn: Arc::new(super::state::TurnLocks::new()),
        pool: Arc::new(super::state::TurnPool::new()),
        daemon_wired: false,
        api_port: 18080,
        instance_id: "primary-test-instance".to_string(),
        mcp: dias_mcp::McpManager::new(),
        tickets: Arc::new(crate::server::tickets::TicketStore::in_memory()),
    };
    (state, storage, seen)
}

fn new_bot(name: &str, description: &str) -> NewBot {
    NewBot {
        name: name.to_string(),
        description: description.to_string(),
        system_prompt: format!("You are {name}."),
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
    }
}

const TEST_TOKEN: &str = "primary-test-token";

async fn call(
    router: Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {TEST_TOKEN}"));
    let payload = match &body {
        Some(v) => {
            builder = builder.header("content-type", "application/json");
            v.to_string()
        }
        None => String::new(),
    };
    let resp = router
        .oneshot(builder.body(Body::from(payload)).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

fn router_for(state: &AppState) -> Router {
    router_with_token(state.clone(), TEST_TOKEN.to_string())
}

fn make_bots(state: &AppState) -> (Bot, Bot) {
    let alpha = state
        .storage
        .create_bot(new_bot("Alpha", "team lead and planner"))
        .unwrap();
    let beta = state
        .storage
        .create_bot(new_bot("Beta", "writes and reviews Rust code"))
        .unwrap();
    (alpha, beta)
}

/// Seed one global DM (pending, created now) through the trait API.
fn seed_dm(storage: &dyn Storage, from: &Bot, to: &Bot, task: &str) -> BotDM {
    storage
        .create_bot_dm(
            None,
            &from.id,
            &from.name,
            &to.id,
            &to.name,
            task,
            "",
            1,
            None,
        )
        .unwrap()
}

fn dm_status(storage: &dyn Storage, dm_id: &str) -> DmStatus {
    storage
        .list_global_dms()
        .into_iter()
        .find(|d| d.id == dm_id)
        .unwrap()
        .status
}

// ---------------------------------------------------------------------------
// Designation routes + is_primary join
// ---------------------------------------------------------------------------

#[tokio::test]
async fn primary_designation_routes_set_replace_unset() {
    let (state, storage, _seen) = test_state();
    let (alpha, beta) = make_bots(&state);
    let router = router_for(&state);

    // Nobody is primary: the join says so on list and get.
    let (status, v) = call(router.clone(), "GET", "/api/bots", None).await;
    assert_eq!(status, StatusCode::OK);
    for b in v["bots"].as_array().unwrap() {
        assert_eq!(b["is_primary"], json!(false));
    }

    // Designate Alpha.
    let (status, v) = call(
        router.clone(),
        "PUT",
        &format!("/api/bots/{}/primary", alpha.id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["bot"]["is_primary"], json!(true));
    assert_eq!(storage.primary_bot_id().as_deref(), Some(alpha.id.as_str()));

    // List + get reflect it; Beta is not primary.
    let (_, v) = call(router.clone(), "GET", "/api/bots", None).await;
    let by_id: std::collections::HashMap<&str, bool> = v["bots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| (b["id"].as_str().unwrap(), b["is_primary"].as_bool().unwrap()))
        .collect();
    assert_eq!(by_id[alpha.id.as_str()], true);
    assert_eq!(by_id[beta.id.as_str()], false);
    let (_, v) = call(router.clone(), "GET", &format!("/api/bots/{}", beta.id), None).await;
    assert_eq!(v["bot"]["is_primary"], json!(false));

    // Replace: designating Beta moves the role (at most one primary).
    let (status, _) = call(
        router.clone(),
        "PUT",
        &format!("/api/bots/{}/primary", beta.id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(storage.primary_bot_id().as_deref(), Some(beta.id.as_str()));
    let (_, v) = call(router.clone(), "GET", &format!("/api/bots/{}", alpha.id), None).await;
    assert_eq!(v["bot"]["is_primary"], json!(false));

    // Unset on the NON-holder is a no-op 200; the holder keeps the role.
    let (status, _) = call(
        router.clone(),
        "DELETE",
        &format!("/api/bots/{}/primary", alpha.id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(storage.primary_bot_id().as_deref(), Some(beta.id.as_str()));

    // Unset on the holder clears it.
    let (status, v) = call(
        router.clone(),
        "DELETE",
        &format!("/api/bots/{}/primary", beta.id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["bot"]["is_primary"], json!(false));
    assert_eq!(storage.primary_bot_id(), None);

    // Unknown bot and the "active" alias both 404 on both verbs.
    for method in ["PUT", "DELETE"] {
        for id in ["no-such-bot", "active"] {
            let (status, _) = call(
                router.clone(),
                method,
                &format!("/api/bots/{id}/primary"),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {id}");
        }
    }
}

#[tokio::test]
async fn delete_bot_route_clears_primary_designation() {
    let (state, storage, _seen) = test_state();
    let (alpha, _beta) = make_bots(&state);
    let router = router_for(&state);
    let (status, _) = call(
        router.clone(),
        "PUT",
        &format!("/api/bots/{}/primary", alpha.id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = call(
        router.clone(),
        "DELETE",
        &format!("/api/bots/{}", alpha.id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(storage.primary_bot_id(), None);
    let (_, v) = call(router, "GET", "/api/bots", None).await;
    for b in v["bots"].as_array().unwrap() {
        assert_eq!(b["is_primary"], json!(false));
    }
}

// ---------------------------------------------------------------------------
// Storage: both backends
// ---------------------------------------------------------------------------

#[test]
fn primary_bot_id_roundtrip_and_delete_clears_memory() {
    let storage = MemoryStorage::new();
    assert_eq!(storage.primary_bot_id(), None);
    let bot = storage.create_bot(new_bot("Solo", "only bot")).unwrap();
    storage.set_primary_bot_id(Some(&bot.id)).unwrap();
    assert_eq!(storage.primary_bot_id().as_deref(), Some(bot.id.as_str()));
    storage.set_primary_bot_id(None).unwrap();
    assert_eq!(storage.primary_bot_id(), None);
    // Delete clears a live designation.
    storage.set_primary_bot_id(Some(&bot.id)).unwrap();
    assert!(storage.delete_bot(&bot.id));
    assert_eq!(storage.primary_bot_id(), None);
}

#[test]
fn primary_bot_id_roundtrip_and_delete_clears_sqlite() {
    use crate::storage::SqliteStorage;
    let storage = SqliteStorage::new(crate::storage::open_test_db());
    assert_eq!(storage.primary_bot_id(), None);
    let bot = storage.create_bot(new_bot("Solo", "only bot")).unwrap();
    storage.set_primary_bot_id(Some(&bot.id)).unwrap();
    assert_eq!(storage.primary_bot_id().as_deref(), Some(bot.id.as_str()));
    storage.set_primary_bot_id(None).unwrap();
    assert_eq!(storage.primary_bot_id(), None);
    storage.set_primary_bot_id(Some(&bot.id)).unwrap();
    assert!(storage.delete_bot(&bot.id));
    assert_eq!(storage.primary_bot_id(), None);
}

// ---------------------------------------------------------------------------
// Boot reconciliation of stale pending DMs
// ---------------------------------------------------------------------------

/// Shared reconcile check over either backend. `create_bot_dm`
/// stamps `created_at` with the real clock, so staleness is proven
/// by sweeping with a future `now` (the production caller passes
/// the boot time; the arithmetic is what is under test).
fn reconcile_check(storage: &dyn Storage) {
    let a = storage.create_bot(new_bot("A", "sender")).unwrap();
    let b = storage.create_bot(new_bot("B", "recipient")).unwrap();
    let now = now_epoch();

    let stale = seed_dm(storage, &a, &b, "stale task");
    let done = seed_dm(storage, &a, &b, "done task");
    storage
        .resolve_bot_dm(&done.id, Some("finished"), DmStatus::Replied)
        .unwrap();

    // Sweep as of two hours from now: the pending row is past the
    // 180s leash → timeout; the terminal row is untouched.
    let resolved = storage.reconcile_stale_pending_dms(now + 7200, 180);
    assert_eq!(resolved, 1);
    assert_eq!(dm_status(storage, &stale.id), DmStatus::Timeout);
    assert_eq!(dm_status(storage, &done.id), DmStatus::Replied);

    // A fresh pending row is inside the leash at the real clock:
    // the same sweep resolves nothing.
    let fresh = seed_dm(storage, &a, &b, "fresh task");
    assert_eq!(storage.reconcile_stale_pending_dms(now_epoch(), 180), 0);
    assert_eq!(dm_status(storage, &fresh.id), DmStatus::Pending);
}

#[test]
fn reconcile_stale_pending_dms_memory() {
    reconcile_check(&MemoryStorage::new());
}

#[test]
fn reconcile_stale_pending_dms_sqlite() {
    use crate::storage::SqliteStorage;
    reconcile_check(&SqliteStorage::new(crate::storage::open_test_db()));
}

// ---------------------------------------------------------------------------
// Turn placement: the block rides ONLY the primary's owner 1:1 turns
// ---------------------------------------------------------------------------

const PRIMARY_MARKER: &str = "PRIMARY BOT — YOU ARE THE TEAM'S MAIN POINT OF CONTACT.";

#[tokio::test]
async fn primary_block_rides_primary_1to1_turns_only() {
    let (state, storage, seen) = test_state();
    let (alpha, beta) = make_bots(&state);
    storage.set_primary_bot_id(Some(&alpha.id)).unwrap();

    // Primary's owner 1:1 turn: block appended after its own prompt,
    // roster lists Beta with its description, force_agent pinned.
    run_bot_message_turn(
        &state,
        &alpha,
        "hello team",
        "Owner",
        &format!("botmsg_{}", alpha.id),
        None,
        Vec::new(),
    )
    .await
    .unwrap();
    {
        let seen = seen.lock().unwrap();
        let cap = seen.last().unwrap();
        let prompt = cap.system_prompt.as_deref().unwrap_or("");
        assert!(prompt.contains("You are Alpha."), "base prompt kept: {prompt}");
        assert!(prompt.contains(PRIMARY_MARKER), "block present: {prompt}");
        assert!(
            prompt.contains("writes and reviews Rust code"),
            "roster carries Beta's description: {prompt}"
        );
        assert!(cap.force_agent, "S4: primary turns pin the agent path");
    }

    // The other bot's 1:1 turn: no block, no pin.
    run_bot_message_turn(
        &state,
        &beta,
        "hello",
        "Owner",
        &format!("botmsg_{}", beta.id),
        None,
        Vec::new(),
    )
    .await
    .unwrap();
    {
        let seen = seen.lock().unwrap();
        let cap = seen.last().unwrap();
        let prompt = cap.system_prompt.as_deref().unwrap_or("");
        assert!(!prompt.contains(PRIMARY_MARKER));
        assert!(!cap.force_agent);
    }

    // The primary's OWN routine (cron_) turn: no block, no pin —
    // a routine does not turn into coordination on its own.
    run_bot_message_turn(
        &state,
        &alpha,
        "morning digest",
        "Owner",
        &format!("cron_daily_{}", alpha.id),
        None,
        Vec::new(),
    )
    .await
    .unwrap();
    {
        let seen = seen.lock().unwrap();
        let cap = seen.last().unwrap();
        let prompt = cap.system_prompt.as_deref().unwrap_or("");
        assert!(!prompt.contains(PRIMARY_MARKER));
        assert!(!cap.force_agent);
    }
}

#[tokio::test]
async fn primary_block_rides_chat_route_and_botless_chat_is_untouched() {
    let (state, storage, seen) = test_state();
    let (alpha, _beta) = make_bots(&state);
    storage.set_primary_bot_id(Some(&alpha.id)).unwrap();
    let router = router_for(&state);

    // /api/chat with the primary selected: block + pin. (Explicit
    // session ids: the handler's generated `session_<epoch>` id
    // would collide across the two calls within one second, and
    // the session-isolation guard rightly rejects reusing one
    // session across different bots.)
    let (status, v) = call(
        router.clone(),
        "POST",
        "/api/chat",
        Some(json!({ "prompt": "hi", "bot_id": alpha.id, "session_id": "chat-test-primary" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "chat-with-primary body: {v}");
    {
        let seen = seen.lock().unwrap();
        let cap = seen.last().unwrap();
        assert!(cap
            .system_prompt
            .as_deref()
            .unwrap_or("")
            .contains(PRIMARY_MARKER));
        assert!(cap.force_agent);
    }

    // /api/chat with NO bot (the main chat, S3): no block, no pin.
    let (status, _) = call(
        router.clone(),
        "POST",
        "/api/chat",
        Some(json!({ "prompt": "hi", "session_id": "chat-test-main" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    {
        let seen = seen.lock().unwrap();
        let cap = seen.last().unwrap();
        assert!(!cap
            .system_prompt
            .as_deref()
            .unwrap_or("")
            .contains(PRIMARY_MARKER));
        assert!(!cap.force_agent);
    }
}

// ---------------------------------------------------------------------------
// DM results return path (§3.5)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn global_dm_results_reach_the_sender_in_1to1() {
    let (state, storage, seen) = test_state();
    let (alpha, beta) = make_bots(&state);

    // A terminal global DM Alpha sent: its reply must surface in
    // Alpha's next 1:1 turn.
    let sent = seed_dm(storage.as_ref(), &alpha, &beta, "sent task");
    storage
        .resolve_bot_dm(&sent.id, Some("DM-RESULT-TEXT"), DmStatus::Replied)
        .unwrap();
    // A DM addressed TO Alpha (Alpha is the recipient, not the
    // sender): must NOT ride Alpha's block (sender-only delivery).
    let inbound = seed_dm(storage.as_ref(), &beta, &alpha, "inbound task");
    storage
        .resolve_bot_dm(&inbound.id, Some("INBOUND-TEXT"), DmStatus::Replied)
        .unwrap();
    // A still-pending DM Alpha sent: not terminal, not delivered.
    seed_dm(storage.as_ref(), &alpha, &beta, "PENDING-TASK-TEXT");

    run_bot_message_turn(
        &state,
        &alpha,
        "any news?",
        "Owner",
        &format!("botmsg_{}", alpha.id),
        None,
        Vec::new(),
    )
    .await
    .unwrap();
    let seen = seen.lock().unwrap();
    let cap = seen.last().unwrap();
    assert!(
        cap.prompt.contains("outside groups"),
        "global header present: {}",
        cap.prompt
    );
    assert!(cap.prompt.contains("DM-RESULT-TEXT"), "reply delivered");
    assert!(!cap.prompt.contains("INBOUND-TEXT"), "recipient-side DM not leaked");
    assert!(
        !cap.prompt.contains("PENDING-TASK-TEXT"),
        "pending DM not delivered"
    );
}

// ---------------------------------------------------------------------------
// Roster assembly edge cases (§3.2: cap + duplicate names)
// ---------------------------------------------------------------------------

#[test]
fn primary_block_caps_roster_with_overflow_line() {
    let (state, storage, _seen) = test_state();
    let lead = storage
        .create_bot(new_bot("Lead", "coordinator"))
        .unwrap();
    storage.set_primary_bot_id(Some(&lead.id)).unwrap();
    for i in 0..22 {
        storage
            .create_bot(new_bot(&format!("Mate{i:02}"), "helper"))
            .unwrap();
    }
    let block = super::routes::bots::primary_block_for_turn(&state, &lead.id)
        .expect("primary gets a block");
    // 22 teammates, cap 20 listed + one overflow line naming the rest.
    assert!(block.contains("…and 2 more bots"), "overflow line: {block}");
    // A non-primary bot gets no block.
    let other = storage.list_bots().into_iter().find(|b| b.id != lead.id).unwrap();
    assert!(super::routes::bots::primary_block_for_turn(&state, &other.id).is_none());
    // No designation → no block for anyone.
    storage.set_primary_bot_id(None).unwrap();
    assert!(super::routes::bots::primary_block_for_turn(&state, &lead.id).is_none());
}

#[test]
fn primary_block_flags_duplicate_names() {
    let (state, storage, _seen) = test_state();
    let lead = storage
        .create_bot(new_bot("Lead", "coordinator"))
        .unwrap();
    storage.set_primary_bot_id(Some(&lead.id)).unwrap();
    storage.create_bot(new_bot("Twin", "first twin")).unwrap();
    storage.create_bot(new_bot("Twin", "second twin")).unwrap();
    let block = super::routes::bots::primary_block_for_turn(&state, &lead.id)
        .expect("primary gets a block");
    // DM routing resolves by first name match — a shared name is
    // marked on the roster line itself (§3.2/Q29).
    assert!(block.contains("duplicate name"), "flagged: {block}");
    assert!(block.contains("first twin") && block.contains("second twin"));
}

// ---------------------------------------------------------------------------
// P2 — role map: route tally, overlay rendering, primary_note
// ---------------------------------------------------------------------------

use crate::groups::primary_map::{
    overlay_at, set_note_at, tally_dms_at, PrimaryNoteContext, TeammateStats,
    PRIMARY_NOTE_CONTEXT,
};
use crate::security::secret_shield::SecretShield;
use crate::tools::primary_note::PrimaryNote;
use crate::tools::Tool;
use std::path::PathBuf;

fn map_temp_path(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dias-primary-p2-{}-{}",
        std::process::id(),
        tag
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("primary_map.json")
}

#[test]
fn role_map_tally_folds_the_primarys_dms_from_both_lists() {
    let (state, storage, _seen) = test_state();
    let (alpha, beta) = make_bots(&state);
    storage.set_primary_bot_id(Some(&alpha.id)).unwrap();
    let path = map_temp_path("tally");

    // Global rows: one replied, one still pending.
    let done = seed_dm(storage.as_ref(), &alpha, &beta, "finished task");
    storage
        .resolve_bot_dm(&done.id, Some("ok"), DmStatus::Replied)
        .unwrap();
    let pending = seed_dm(storage.as_ref(), &alpha, &beta, "waiting task");
    // An inbound DM (Alpha is the recipient) must never enter
    // Alpha's delegation record.
    let inbound = seed_dm(storage.as_ref(), &beta, &alpha, "inbound task");
    storage
        .resolve_bot_dm(&inbound.id, Some("ok"), DmStatus::Replied)
        .unwrap();
    // A group row: Alpha → Beta inside a group both belong to.
    let group = storage
        .create_bot_group("Team", vec![alpha.id.clone(), beta.id.clone()])
        .unwrap();
    let group_dm = storage
        .create_bot_dm(
            Some(&group.id),
            &alpha.id,
            &alpha.name,
            &beta.id,
            &beta.name,
            "group task",
            "",
            1,
            None,
        )
        .unwrap();
    storage
        .resolve_bot_dm(&group_dm.id, None, DmStatus::Failed)
        .unwrap();

    super::routes::bots::tally_primary_overlay_at(
        storage.as_ref(),
        &alpha.id,
        &path,
    );
    let overlay = overlay_at(&path, &alpha.id);
    let stats = &overlay.teammates[&beta.id];
    assert_eq!(stats.sent, 3, "global replied + global pending + group failed");
    assert_eq!(stats.replied, 1);
    assert_eq!(stats.failed, 1);
    assert_eq!(stats.timeout, 0);
    assert_eq!(stats.last_status, "failed", "the group row is the newest");

    // Re-tallying the same world changes nothing (watermark).
    super::routes::bots::tally_primary_overlay_at(
        storage.as_ref(),
        &alpha.id,
        &path,
    );
    let stats = &overlay_at(&path, &alpha.id).teammates[&beta.id];
    assert_eq!(stats.sent, 3);
    assert_eq!(stats.replied, 1);

    // The pending DM lands later: its outcome counts, its send
    // does not recount.
    storage
        .resolve_bot_dm(&pending.id, Some("late reply"), DmStatus::Replied)
        .unwrap();
    super::routes::bots::tally_primary_overlay_at(
        storage.as_ref(),
        &alpha.id,
        &path,
    );
    let stats = &overlay_at(&path, &alpha.id).teammates[&beta.id];
    assert_eq!(stats.sent, 3);
    assert_eq!(stats.replied, 2);

    // The tally is a no-op for a bot that is not the primary:
    // Beta has no overlay entry even though it sent a DM.
    super::routes::bots::tally_primary_overlay_at(
        storage.as_ref(),
        &beta.id,
        &path,
    );
    assert!(overlay_at(&path, &beta.id).teammates.is_empty());
}

#[test]
fn role_map_overlay_rides_only_the_owning_primarys_block() {
    let (state, storage, _seen) = test_state();
    let (alpha, beta) = make_bots(&state);
    let path = map_temp_path("render");

    // Alpha's overlay: one tallied exchange + a note on Beta, plus
    // an entry for a bot that no longer exists.
    let rows = vec![BotDM {
        id: "dm-render-1".to_string(),
        group_id: None,
        from_bot_id: alpha.id.clone(),
        from_bot_name: alpha.name.clone(),
        to_bot_id: beta.id.clone(),
        to_bot_name: beta.name.clone(),
        task: "review the parser".to_string(),
        context: String::new(),
        reply: Some("done".to_string()),
        status: DmStatus::Replied,
        depth: 1,
        reply_to_msg_id: None,
        created_at: now_epoch(),
        ack_text: None,
        ack_at: None,
        block_class: None,
        block_origin: None,
    }];
    tally_dms_at(&path, &alpha.id, &rows, now_epoch()).unwrap();
    set_note_at(&path, &alpha.id, &beta.id, "slow on big refactors").unwrap();
    set_note_at(&path, &alpha.id, "ghost-bot-id", "GHOST NOTE").unwrap();

    storage.set_primary_bot_id(Some(&alpha.id)).unwrap();
    let block = super::routes::bots::primary_block_with_overlay(
        &state,
        &alpha.id,
        &overlay_at(&path, &alpha.id),
    )
    .expect("the primary gets a block");
    // The rendered suffix shape ("delegation record: sent N — …")
    // is the marker: the block's own instructions also mention
    // "[delegation record]" in prose, so the bare phrase proves
    // nothing.
    assert!(block.contains("delegation record: sent 1"), "record rides: {block}");
    assert!(block.contains("slow on big refactors"), "note rides: {block}");
    // The deleted bot's overlay entry never renders: the render
    // iterates the live roster, and "ghost-bot-id" is not on it.
    assert!(!block.contains("GHOST NOTE"), "deleted bot must not render");

    // Beta, designated instead, reads BETA's overlay (empty) — the
    // previous primary's map is neither inherited nor shared.
    storage.set_primary_bot_id(Some(&beta.id)).unwrap();
    let block = super::routes::bots::primary_block_with_overlay(
        &state,
        &beta.id,
        &overlay_at(&path, &beta.id),
    )
    .expect("the new primary gets a block");
    assert!(
        !block.contains("delegation record: sent"),
        "no inheritance: {block}"
    );
    assert!(!block.contains("slow on big refactors"));
}

/// Run the real `primary_note` tool inside a note context whose
/// executor writes to `path` and scans with `shield` — the
/// production wiring, with the two home-bound pieces injected.
async fn run_primary_note(
    state: &AppState,
    caller_bot_id: &str,
    path: &std::path::Path,
    shield: Arc<SecretShield>,
    args: Value,
) -> Value {
    let ctx = PrimaryNoteContext {
        caller_bot_id: caller_bot_id.to_string(),
        executor: Arc::new(super::routes::bots::StoragePrimaryNote::with_store_path_and_shield(
            state.clone(),
            path.to_path_buf(),
            shield,
        )),
    };
    PRIMARY_NOTE_CONTEXT
        .scope(ctx, async { PrimaryNote.execute(args).await })
        .await
        .expect("the tool returns a structured result")
}

fn empty_shield() -> Arc<SecretShield> {
    Arc::new(SecretShield::empty())
}

#[tokio::test]
async fn primary_note_writes_for_the_primary_and_refuses_everyone_else() {
    let (state, storage, _seen) = test_state();
    let (alpha, beta) = make_bots(&state);
    let path = map_temp_path("note");

    // No designation yet: even Alpha is refused.
    let out = run_primary_note(
        &state,
        &alpha.id,
        &path,
        empty_shield(),
        json!({ "teammate_name": "Beta", "note": "sharp reviewer" }),
    )
    .await;
    assert_eq!(out["ok"], json!(false));
    assert!(out["error"].as_str().unwrap().contains("no primary bot"), "{out}");

    storage.set_primary_bot_id(Some(&alpha.id)).unwrap();

    // A non-primary caller is refused by the executor (the tool is
    // visible to every bot; the write is not).
    let out = run_primary_note(
        &state,
        &beta.id,
        &path,
        empty_shield(),
        json!({ "teammate_name": "Alpha", "note": "sneaky note" }),
    )
    .await;
    assert_eq!(out["ok"], json!(false));
    assert!(
        out["error"].as_str().unwrap().contains("designated primary"),
        "{out}"
    );
    assert!(overlay_at(&path, &beta.id).teammates.is_empty());

    // The primary's note lands, keyed to Alpha's overlay, on Beta.
    let out = run_primary_note(
        &state,
        &alpha.id,
        &path,
        empty_shield(),
        json!({ "teammate_name": "beta", "note": "sharp reviewer, slow on refactors" }),
    )
    .await;
    assert_eq!(out["ok"], json!(true), "{out}");
    let overlay = overlay_at(&path, &alpha.id);
    assert_eq!(
        overlay.teammates[&beta.id].note,
        "sharp reviewer, slow on refactors"
    );

    // Unknown teammate and self-notes are refused.
    let out = run_primary_note(
        &state,
        &alpha.id,
        &path,
        empty_shield(),
        json!({ "teammate_name": "Nobody", "note": "who is this" }),
    )
    .await;
    assert_eq!(out["ok"], json!(false));
    assert!(out["error"].as_str().unwrap().contains("unknown bot"), "{out}");
    let out = run_primary_note(
        &state,
        &alpha.id,
        &path,
        empty_shield(),
        json!({ "teammate_name": "Alpha", "note": "note to self" }),
    )
    .await;
    assert_eq!(out["ok"], json!(false));
    assert!(out["error"].as_str().unwrap().contains("yourself"), "{out}");
}

#[tokio::test]
async fn primary_note_refuses_long_and_secret_bearing_notes() {
    let (state, storage, _seen) = test_state();
    let (alpha, beta) = make_bots(&state);
    storage.set_primary_bot_id(Some(&alpha.id)).unwrap();
    let path = map_temp_path("note-guards");

    // 201 chars: refused, never truncated into the store.
    let long = "x".repeat(201);
    let out = run_primary_note(
        &state,
        &alpha.id,
        &path,
        empty_shield(),
        json!({ "teammate_name": "Beta", "note": long }),
    )
    .await;
    assert_eq!(out["ok"], json!(false));
    assert!(out["error"].as_str().unwrap().contains("max 200"), "{out}");
    assert!(overlay_at(&path, &alpha.id).teammates.is_empty());

    // Exactly 200 chars: accepted whole.
    let exact = "y".repeat(200);
    let out = run_primary_note(
        &state,
        &alpha.id,
        &path,
        empty_shield(),
        json!({ "teammate_name": "Beta", "note": exact }),
    )
    .await;
    assert_eq!(out["ok"], json!(true), "{out}");
    assert_eq!(
        overlay_at(&path, &alpha.id).teammates[&beta.id]
            .note
            .chars()
            .count(),
        200
    );

    // A note carrying a tracked secret value is refused by the
    // shield and never stored (the lessons discipline).
    let home = std::env::temp_dir().join(format!(
        "dias-primary-note-shield-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let secret = "tok_live_1234567890abcdef1234567890";
    std::fs::write(home.join(".api_token"), format!("{secret}\n")).unwrap();
    let shield = Arc::new(SecretShield::build_from_home(&home));
    assert!(!shield.is_empty(), "fixture shield must track the token");
    let out = run_primary_note(
        &state,
        &alpha.id,
        &path,
        shield,
        json!({
            "teammate_name": "Beta",
            "note": format!("Beta always pastes the token {secret} into drafts"),
        }),
    )
    .await;
    assert_eq!(out["ok"], json!(false));
    assert!(
        out["error"].as_str().unwrap().contains("tracked secret"),
        "{out}"
    );
    // The earlier 200-char note is still the stored one.
    assert_eq!(
        overlay_at(&path, &alpha.id).teammates[&beta.id]
            .note
            .chars()
            .count(),
        200
    );
}

#[tokio::test]
async fn primary_note_outside_a_bot_turn_refuses() {
    // No PRIMARY_NOTE_CONTEXT scoped: the tool refuses cleanly
    // instead of panicking (the dm_bot discipline).
    let out = PrimaryNote
        .execute(json!({ "teammate_name": "Beta", "note": "hi" }))
        .await;
    assert!(out.is_err(), "got: {out:?}");
}

// ---------------------------------------------------------------------------
// P3 — tier-A Initiative gate (design §3.6, §10.2-S1)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn primary_gets_no_initiative_exception() {
    // S1, proven at the route: the primary's tier-A signals ride
    // the ORDINARY Initiative gate. With the global default OFF
    // and no per-bot override, the designated primary's canonical
    // conversation gets `enabled: false` and NO card — even with a
    // finished delegated DM sitting in its rows, the designation
    // alone never surfaces anything. (The disabled path returns
    // before any home-based signal source is read, so this test
    // touches no DIAS_HOME state.)
    let (state, storage, _seen) = test_state();
    let (alpha, beta) = make_bots(&state);
    // This test's premise is "no per-bot override" — but bots are
    // now born Super, and creation stamps the Initiative override
    // ON (see `server::super_agent`). Clear it on both bots so the
    // premise holds exactly as stated above; the assertions below
    // are unchanged.
    for bot in [&alpha, &beta] {
        let patch = match json!({ "initiative_enabled": null }) {
            Value::Object(map) => map,
            _ => unreachable!(),
        };
        storage.update_bot(&bot.id, &patch).unwrap();
    }
    let router = router_for(&state);
    storage.set_primary_bot_id(Some(&alpha.id)).unwrap();
    // A terminal delegated DM: the tier-A fact source, present.
    let dm = seed_dm(&*storage, &alpha, &beta, "check the deploy status please");
    storage
        .resolve_bot_dm(&dm.id, Some("done"), crate::groups::dm::DmStatus::Replied)
        .unwrap();

    let (status, v) = call(
        router.clone(),
        "GET",
        &format!(
            "/api/bots/{}/initiative?session=botmsg_{}",
            alpha.id, alpha.id
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["enabled"], json!(false), "primary is not exempt from the default OFF");
    assert_eq!(v["suggestion"], Value::Null, "no card while Initiative is off");

    // Control: a non-primary bot reads the same way.
    let (status, v) = call(
        router.clone(),
        "GET",
        &format!(
            "/api/bots/{}/initiative?session=botmsg_{}",
            beta.id, beta.id
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["enabled"], json!(false));
    assert_eq!(v["suggestion"], Value::Null);
}

#[test]
fn role_map_block_mentions_the_note_tool() {
    // The coordination block is how the primary learns the role
    // map exists: it must name the tool and the record it rides.
    let (state, storage, _seen) = test_state();
    let (alpha, _beta) = make_bots(&state);
    storage.set_primary_bot_id(Some(&alpha.id)).unwrap();
    let block = super::routes::bots::primary_block_for_turn(&state, &alpha.id)
        .expect("primary gets a block");
    assert!(block.contains("primary_note"), "block teaches the tool: {block}");
    assert!(block.contains("delegation record"), "block names the record");
    // Sanity: an overlay entry with counts but no note still
    // renders its record (unit-level twin of the block test).
    let stats = TeammateStats {
        sent: 2,
        replied: 2,
        ..Default::default()
    };
    let suffix = crate::groups::primary_map::overlay_line_suffix(&stats).unwrap();
    assert!(suffix.contains("sent 2 — 2 replied"), "{suffix}");
}
