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
        daemon_wired: false,
        api_port: 18080,
        instance_id: "primary-test-instance".to_string(),
        mcp: boom_mcp::McpManager::new(),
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
