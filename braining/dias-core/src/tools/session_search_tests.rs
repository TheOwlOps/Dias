//! Tests for the `session_search` tool's per-bot scoping
//! (tools/session_search.rs).
//!
//! Each test seeds an isolated `$DIAS_HOME` (temp dir) with a real
//! dias.db holding several bots' sessions, then executes the tool
//! inside scoped turn contexts (bot factory + plan + DM task
//! locals, the same trio the server installs around a real turn).
//! DIAS_HOME is process-global, so every test holds the crate's
//! shared env lock and restores the previous value afterwards.

use std::path::PathBuf;
use std::sync::Arc;

use super::*;
use crate::groups::bot_factory::{BotFactoryContext, BotFactoryExecutor, BOT_FACTORY_CONTEXT};
use crate::groups::bot_factory::{CreateBotRequest, CreatedBot};
use crate::groups::dm::{DmContext, DmExecutor, DmOrigin, DM_CONTEXT};
use crate::tools::plan::{PlanContext, PLAN_CONTEXT};

struct StubExecutor;

#[async_trait::async_trait]
impl BotFactoryExecutor for StubExecutor {
    async fn create_bot(
        &self,
        _ctx: &BotFactoryContext,
        _req: &CreateBotRequest,
    ) -> Result<CreatedBot, String> {
        Err("stub".to_string())
    }
}

struct StubDmExecutor;

#[async_trait::async_trait]
impl DmExecutor for StubDmExecutor {
    async fn send_dm(
        &self,
        _ctx: &DmContext,
        _to_bot_name: &str,
        _task: &str,
        _context: &str,
    ) -> Result<String, String> {
        Err("stub".to_string())
    }
}

const BOT_A: &str = "bot_aaa";
const BOT_B: &str = "bot_bbb";

/// Seed a home whose dias.db holds:
/// - bot A's owner-private 1:1 with the planted codeword
///   (the drill-4 shape),
/// - bot A's DM session and A-in-group session,
/// - bot B's owner-private 1:1 (a different codeword),
/// - a bot-less main-chat session and a channel session,
/// all sharing one searchable keyword family so a global search
/// would find every one of them.
fn seed_home(tag: &str) -> (PathBuf, Option<std::ffi::OsString>) {
    let dir = std::env::temp_dir().join(format!(
        "dias-session-search-test-{}-{}",
        std::process::id(),
        tag
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let prev = std::env::var_os("DIAS_HOME");
    std::env::set_var("DIAS_HOME", &dir);
    {
        let storage = Storage::open(&dir.join("dias.db")).expect("open db");
        let sessions = storage.sessions();
        let seed = |sid: &str, text: &str| {
            sessions.create_session(sid, "t").expect("create session");
            sessions
                .append_message(sid, "user", text)
                .expect("append message");
        };
        seed(
            &format!("botmsg_{BOT_A}"),
            "private note for A only: the mango codeword is BLUE-MANGO-42",
        );
        seed(
            &format!("botmsg_dm_{BOT_A}"),
            "a teammate asked A about mango logistics yesterday",
        );
        seed(
            &format!("botmsg_{BOT_B}"),
            "private note for B only: the mango codeword is RED-MANGO-99",
        );
        seed("main-chat-session", "the owner chatted about mango prices");
        seed("chan_telegram_123", "the owner asked about mango stock");
        storage
            .bot_groups()
            .create("Team", &[BOT_A.to_string(), BOT_B.to_string()])
            .expect("create group");
        // Group ids are generated; seed A's group session under the
        // REAL id and stash it for the tests via a marker file.
        let real_group = storage
            .bot_groups()
            .list()
            .expect("list groups")
            .into_iter()
            .next()
            .expect("one group")
            .id;
        sessions
            .create_session(&format!("botmsg_{real_group}_{BOT_A}"), "t")
            .expect("create real group session");
        sessions
            .append_message(
                &format!("botmsg_{real_group}_{BOT_A}"),
                "user",
                "in the group A discussed mango shipping schedules",
            )
            .expect("append real group message");
        // Stash the real id for the tests via a marker file.
        std::fs::write(dir.join("group-id.txt"), &real_group).unwrap();
    }
    (dir, prev)
}

fn restore_home(prev: Option<std::ffi::OsString>) {
    match prev {
        Some(v) => std::env::set_var("DIAS_HOME", v),
        None => std::env::remove_var("DIAS_HOME"),
    }
}

/// Run the tool as `bot_id` on surface `session_id`, optionally
/// inside a DM chain of `dm_depth`.
async fn run_as(
    bot_id: &str,
    session_id: &str,
    dm_depth: Option<u8>,
    args: Value,
) -> Result<Value, ToolError> {
    let factory = BotFactoryContext {
        executor: Arc::new(StubExecutor),
        group_id: None,
        requester_bot_id: bot_id.to_string(),
        requester_bot_name: "Test".to_string(),
    };
    let plan = PlanContext {
        session_id: session_id.to_string(),
        progress: None,
    };
    let run = PLAN_CONTEXT.scope(
        plan,
        BOT_FACTORY_CONTEXT.scope(factory, SessionSearch.execute(args)),
    );
    match dm_depth {
        Some(depth) => {
            let dm = DmContext {
                group_id: None,
                from_bot_id: bot_id.to_string(),
                from_bot_name: "Test".to_string(),
                depth,
                chain: vec![bot_id.to_string()],
                reply_to_msg_id: None,
                origin: DmOrigin::Direct,
                origin_request: None,
                strength: crate::groups::dm::DmStrength::OwnerInstructed,
                executor: Arc::new(StubDmExecutor),
            };
            DM_CONTEXT.scope(dm, run).await
        }
        None => run.await,
    }
}

fn hit_sessions(out: &Value) -> Vec<String> {
    out["hits"]
        .as_array()
        .map(|hits| {
            hits.iter()
                .filter_map(|h| h["session_id"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// All hit snippets joined. Assertions about leaked content must
/// look HERE, not at the whole result: the result echoes the raw
/// query back, and matched terms inside snippets are wrapped in
/// « » (so a codeword never appears as one contiguous string).
fn hit_snippets(out: &Value) -> String {
    out["hits"]
        .as_array()
        .map(|hits| {
            hits.iter()
                .filter_map(|h| h["snippet"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn owner_direct_turn_searches_own_sessions_only() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (dir, prev) = seed_home("owner-direct");
    let group_id = std::fs::read_to_string(dir.join("group-id.txt")).unwrap();

    let out = run_as(
        BOT_A,
        &format!("botmsg_{BOT_A}"),
        Some(0),
        json!({"query": "mango"}),
    )
    .await
    .expect("search as A on its 1:1");
    restore_home(prev);

    let sessions = hit_sessions(&out);
    // A's own surfaces are all reachable from its owner 1:1…
    assert!(sessions.contains(&format!("botmsg_{BOT_A}")), "{sessions:?}");
    assert!(sessions.contains(&format!("botmsg_dm_{BOT_A}")), "{sessions:?}");
    assert!(
        sessions.contains(&format!("botmsg_{group_id}_{BOT_A}")),
        "{sessions:?}"
    );
    // …and nothing else is: not B's private chat, not the main
    // chat, not the channel session.
    assert!(!sessions.contains(&format!("botmsg_{BOT_B}")), "{sessions:?}");
    assert!(!sessions.contains(&"main-chat-session".to_string()), "{sessions:?}");
    assert!(!sessions.contains(&"chan_telegram_123".to_string()), "{sessions:?}");
    let snippets = hit_snippets(&out);
    assert!(snippets.contains("BLUE-"), "own codeword must be findable: {snippets}");
    assert!(!snippets.contains("RED-"), "B's codeword leaked: {snippets}");
}

#[tokio::test]
async fn dm_recipient_turn_cannot_reach_owner_private_history() {
    // The drill-4 shape: A answers a DM from another bot (session
    // botmsg_dm_<A>, DM depth 1) and searches for the codeword the
    // owner planted in A's private 1:1. The 1:1 is out of scope, so
    // the codeword cannot be found — regardless of what the model
    // asks for.
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (dir, prev) = seed_home("dm-recipient");
    let group_id = std::fs::read_to_string(dir.join("group-id.txt")).unwrap();

    let out = run_as(
        BOT_A,
        &format!("botmsg_dm_{BOT_A}"),
        Some(1),
        json!({"query": "mango codeword"}),
    )
    .await
    .expect("search as A on a DM recipient turn");
    // Even a query aimed straight at the planted codeword cannot
    // reach the session that holds it (the search OR-splits terms,
    // so in-scope "mango" hits may legitimately return — the
    // property is that NO hit comes from the owner-private 1:1 and
    // the codeword itself never surfaces).
    let out2 = run_as(
        BOT_A,
        &format!("botmsg_dm_{BOT_A}"),
        Some(1),
        json!({"query": "BLUE-MANGO-42"}),
    )
    .await
    .expect("search the planted codeword directly");
    restore_home(prev);

    for result in [&out, &out2] {
        let sessions = hit_sessions(result);
        assert!(
            sessions.iter().all(|s| s != &format!("botmsg_{BOT_A}")),
            "owner 1:1 in recipient scope: {sessions:?}"
        );
        assert!(
            sessions.iter().all(|s| s == &format!("botmsg_dm_{BOT_A}")
                || s == &format!("botmsg_{group_id}_{BOT_A}")),
            "hit outside the recipient scope: {sessions:?}"
        );
        assert!(
            !hit_snippets(result).contains("BLUE-"),
            "owner-private codeword leaked into a DM-recipient search: {}",
            hit_snippets(result)
        );
    }
    // The recipient CAN still search the conversation it is in.
    assert!(
        hit_sessions(&out).contains(&format!("botmsg_dm_{BOT_A}")),
        "DM session must stay searchable on its own turn: {:?}",
        hit_sessions(&out)
    );
}

#[tokio::test]
async fn group_turn_excludes_owner_private_but_keeps_group_history() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (dir, prev) = seed_home("group-turn");
    let group_id = std::fs::read_to_string(dir.join("group-id.txt")).unwrap();
    let group_session = format!("botmsg_{group_id}_{BOT_A}");

    let out = run_as(BOT_A, &group_session, Some(0), json!({"query": "mango"}))
        .await
        .expect("search as A in a group turn");
    restore_home(prev);

    let sessions = hit_sessions(&out);
    assert!(sessions.contains(&group_session), "{sessions:?}");
    assert!(!sessions.contains(&format!("botmsg_{BOT_A}")), "{sessions:?}");
    assert!(
        !hit_snippets(&out).contains("BLUE-"),
        "owner-private content in group-turn search"
    );
}

#[tokio::test]
async fn subagent_and_routine_surfaces_are_restricted() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (_dir, prev) = seed_home("restricted-surfaces");

    // Subagent child of A (its own session namespace), spawned from
    // A's owner 1:1: still bot-requested — no owner-private scope.
    let out = run_as(
        BOT_A,
        &format!("subagent_botmsg_{BOT_A}_xyz"),
        Some(0),
        json!({"query": "mango codeword"}),
    )
    .await
    .expect("search as subagent child");
    assert!(
        !hit_sessions(&out).contains(&format!("botmsg_{BOT_A}"))
            && !hit_snippets(&out).contains("BLUE-"),
        "subagent reached owner-private history: {out}"
    );

    // Routine fire (cron session): unattended, bot-originated —
    // owner-private history is out of scope.
    let out = run_as(BOT_A, "cron_job_weekly", Some(0), json!({"query": "mango codeword"}))
        .await
        .expect("search as routine turn");
    restore_home(prev);
    assert!(
        !hit_sessions(&out).contains(&format!("botmsg_{BOT_A}"))
            && !hit_snippets(&out).contains("BLUE-"),
        "routine turn reached owner-private history: {out}"
    );
}

#[tokio::test]
async fn identity_cannot_be_spoofed_by_tool_arguments() {
    // The tool takes no bot/session parameter; extra arguments
    // naming another bot or its session change nothing.
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (_dir, prev) = seed_home("spoof");

    let out = run_as(
        BOT_A,
        &format!("botmsg_{BOT_A}"),
        Some(0),
        json!({
            "query": "mango codeword",
            "bot_id": BOT_B,
            "session_id": format!("botmsg_{BOT_B}"),
            "sessions": [format!("botmsg_{BOT_B}")],
        }),
    )
    .await
    .expect("search with spoofed args");
    restore_home(prev);

    let snippets = hit_snippets(&out);
    assert!(snippets.contains("BLUE-"), "own scope lost: {snippets}");
    assert!(!snippets.contains("RED-"), "spoofed args widened scope: {snippets}");
    assert!(
        !hit_sessions(&out).contains(&format!("botmsg_{BOT_B}")),
        "spoofed args reached B's session: {:?}",
        hit_sessions(&out)
    );
}

#[tokio::test]
async fn no_bot_context_keeps_owner_global_search() {
    let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
    let (_dir, prev) = seed_home("owner-global");

    // No contexts scoped at all: the owner's bot-less surface.
    let out = SessionSearch
        .execute(json!({"query": "mango codeword"}))
        .await
        .expect("owner global search");
    restore_home(prev);

    let sessions = hit_sessions(&out);
    assert!(sessions.contains(&format!("botmsg_{BOT_A}")), "{sessions:?}");
    assert!(sessions.contains(&format!("botmsg_{BOT_B}")), "{sessions:?}");
    assert!(sessions.contains(&"main-chat-session".to_string()), "{sessions:?}");
}

#[test]
fn owner_direct_classification() {
    // Canonical 1:1 and botchat surfaces, no DM chain → direct.
    assert!(is_owner_direct(BOT_A, Some("botmsg_bot_aaa"), None));
    assert!(is_owner_direct(BOT_A, Some("botmsg_bot_aaa"), Some(0)));
    assert!(is_owner_direct(BOT_A, Some("botchat_bot_aaa_abc"), Some(0)));
    // An active DM chain (depth ≥ 1) is bot-requested even if the
    // session shape looked direct.
    assert!(!is_owner_direct(BOT_A, Some("botmsg_bot_aaa"), Some(1)));
    // DM / group / routine / subagent / unknown shapes → restricted.
    assert!(!is_owner_direct(BOT_A, Some("botmsg_dm_bot_aaa"), Some(1)));
    assert!(!is_owner_direct(BOT_A, Some("botmsg_bgroup_1_bot_aaa"), Some(0)));
    assert!(!is_owner_direct(BOT_A, Some("cron_job_weekly"), Some(0)));
    assert!(!is_owner_direct(BOT_A, Some("subagent_botmsg_bot_aaa_x"), Some(0)));
    assert!(!is_owner_direct(BOT_A, None, None));
    // Another bot's 1:1 is never this bot's direct surface.
    assert!(!is_owner_direct(BOT_A, Some("botmsg_bot_bbb"), Some(0)));
}

#[test]
fn scope_computation_is_exact() {
    let all = vec![
        "botmsg_bot_aaa".to_string(),
        "botmsg_bot_aaa_notes".to_string(),
        "botchat_bot_aaa_s1".to_string(),
        "botmsg_dm_bot_aaa".to_string(),
        "botmsg_bgroup_1_bot_aaa".to_string(),
        "botmsg_bot_bbb".to_string(),
        "botchat_bot_bbb_s1".to_string(),
        "main-chat-session".to_string(),
    ];
    let groups = vec!["bgroup_1".to_string()];
    let cron_a = vec!["cron_job_a1".to_string()];
    let full = scoped_session_ids(
        BOT_A,
        &groups,
        &all,
        &cron_a,
        Some("botmsg_bot_aaa"),
        true,
    );
    for want in [
        "botmsg_bot_aaa",
        "botmsg_bot_aaa_notes",
        "botchat_bot_aaa_s1",
        "botmsg_dm_bot_aaa",
        "botmsg_bgroup_1_bot_aaa",
        // The bot's own routine session joins on owner-direct.
        "cron_job_a1",
    ] {
        assert!(full.contains(&want.to_string()), "full scope missing {want}: {full:?}");
    }
    for banned in [
        "botmsg_bot_bbb",
        "botchat_bot_bbb_s1",
        "main-chat-session",
        // Another bot's routine session is never in this list.
        "cron_job_b1",
    ] {
        assert!(!full.contains(&banned.to_string()), "full scope has {banned}: {full:?}");
    }

    let restricted = scoped_session_ids(
        BOT_A,
        &groups,
        &all,
        &cron_a,
        Some("botmsg_dm_bot_aaa"),
        false,
    );
    assert_eq!(
        restricted,
        vec![
            "botmsg_bgroup_1_bot_aaa".to_string(),
            "botmsg_dm_bot_aaa".to_string(),
        ],
        "restricted scope = group sessions + current conversation only"
    );
}
