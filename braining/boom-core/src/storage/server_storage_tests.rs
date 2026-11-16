use super::*;
use crate::server::state::{GroupMessageMeta, Storage as _};

fn test_store() -> SqliteStorage {
    let dir = std::env::temp_dir().join(format!(
        "boom-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::create_dir_all(&dir);
    SqliteStorage::new(DbStorage::open(&dir.join("test.db")).expect("open test db"))
}

#[test]
fn session_messages_roundtrip() {
    let store = test_store();
    let sid = "botmsg_test_bot";
    store.append_session_message(sid, "user", "hello");
    store.append_session_message(sid, "assistant", "hi there");
    let msgs = store.list_session_messages(sid);
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].role, "user");
    assert_eq!(msgs[0].content, "hello");
    assert_eq!(msgs[1].role, "assistant");
    // Isolation: another session sees nothing.
    assert!(store.list_session_messages("botmsg_other_bot").is_empty());
    // Clear works.
    store.clear_session_messages(sid);
    assert!(store.list_session_messages(sid).is_empty());
}

#[test]
fn claim_session_messages_moves_legacy_history_once() {
    let store = test_store();
    store.append_session_message("dm", "user", "legacy plant");
    store.append_session_message("dm", "assistant", "noted");
    // First claim (bot A's scoped session) wins the legacy history.
    assert!(store.claim_session_messages("dm", "botchat_bot-a_dm"));
    let moved = store.list_session_messages("botchat_bot-a_dm");
    assert_eq!(moved.len(), 2);
    assert_eq!(moved[0].content, "legacy plant");
    assert!(store.list_session_messages("dm").is_empty());
    // A second bot claiming the same plain name gets nothing.
    assert!(!store.claim_session_messages("dm", "botchat_bot-b_dm"));
    assert!(store.list_session_messages("botchat_bot-b_dm").is_empty());
}
use super::super::open_test_db;
use super::*;
use crate::server::state::NewBot as ApiNewBot;

fn test_storage() -> SqliteStorage {
    SqliteStorage::new(open_test_db())
}

fn new_bot_input(name: &str) -> ApiNewBot {
    ApiNewBot {
        name: name.to_string(),
        description: "test bot".to_string(),
        system_prompt: "You are helpful.".to_string(),
        avatar_emoji: "🧪".to_string(),
        avatar_variant: Some("oval".to_string()),
        avatar_color: Some("#22c55e".to_string()),
        allowed_tools: Some(vec!["shell_run".to_string()]),
        denied_tools: None,
        channel_bindings: Some(vec!["telegram".to_string()]),
        skill_names: vec!["research".to_string()],
        provider_id: None,
        model: None,
        template_key: None,
    }
}

fn test_group(channel: &str, group_id: &str) -> ApiGroup {
    ApiGroup {
        channel: channel.to_string(),
        group_id: group_id.to_string(),
        name: "Test Group".to_string(),
        settings: serde_json::json!({}),
        message_count: 7,
        member_count: 3,
        policy: serde_json::json!({}),
        created_at: now_iso(),
        last_active: now_iso(),
    }
}

fn test_plugin(name: &str) -> ApiPluginMeta {
    ApiPluginMeta {
        name: name.to_string(),
        description: format!("{name} plugin"),
        icon: None,
        version: "1.0.0".to_string(),
        author: "tester".to_string(),
        enabled: false,
    }
}

#[test]
fn bot_template_key_round_trips_through_sqlite() {
    let s = test_storage();
    let mut input = new_bot_input("Templated");
    input.template_key = Some("coder".to_string());
    let bot = s.create_bot(input).expect("create bot");
    assert_eq!(bot.template_key.as_deref(), Some("coder"));
    let fetched = s.get_bot(&bot.id).expect("bot must reload from storage");
    assert_eq!(fetched.template_key.as_deref(), Some("coder"));
    // Direct-created bots keep None.
    let plain = s.create_bot(new_bot_input("Plain")).expect("create bot");
    assert_eq!(plain.template_key, None);
    assert_eq!(s.get_bot(&plain.id).unwrap().template_key, None);
}

#[test]
fn storage_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SqliteStorage>();
}

// -- bots --

#[test]
fn bot_crud_round_trip() {
    let s = test_storage();

    let created = s.create_bot(new_bot_input("Helper")).expect("create");
    assert!(created.is_active);
    assert_eq!(created.name, "Helper");
    assert_eq!(created.description, "test bot");
    assert_eq!(created.system_prompt, "You are helpful.");
    assert_eq!(created.avatar_emoji, "🧪");
    assert_eq!(created.allowed_tools, vec!["shell_run".to_string()]);
    assert!(created.denied_tools.is_empty());
    assert_eq!(created.channel_bindings, vec!["telegram".to_string()]);
    assert!(!created.created_at.is_empty());
    assert!(!created.updated_at.is_empty());

    let fetched = s.get_bot(&created.id).expect("get");
    assert_eq!(fetched.id, created.id);
    assert_eq!(fetched.name, "Helper");
    assert!(s.get_bot("nope").is_none());

    let list = s.list_bots();
    assert_eq!(list.len(), 1);

    // Update a mix of table fields and meta fields.
    let mut patch = Map::new();
    patch.insert("name".to_string(), Value::String("Super Helper".to_string()));
    patch.insert("avatar_emoji".to_string(), Value::String(String::new())); // -> default
    patch.insert(
        "denied_tools".to_string(),
        serde_json::json!(["dangerous_tool"]),
    );
    patch.insert("bogus".to_string(), Value::String("ignored".to_string()));
    let updated = s.update_bot(&created.id, &patch).expect("update");
    assert_eq!(updated.name, "Super Helper");
    assert_eq!(updated.avatar_emoji, "🤖");
    assert_eq!(updated.denied_tools, vec!["dangerous_tool".to_string()]);
    // Untouched fields keep their values.
    assert_eq!(updated.system_prompt, "You are helpful.");
    assert_eq!(updated.description, "test bot");
    assert_eq!(updated.allowed_tools, vec!["shell_run".to_string()]);

    assert!(s.set_active_bot(&created.id));
    assert_eq!(s.active_bot().expect("active").id, created.id);
    // All bots stay active; list sorts by name.
    let second = s.create_bot(new_bot_input("Zed")).expect("create");
    let names: Vec<String> = s.list_bots().into_iter().map(|b| b.name).collect();
    assert_eq!(names, vec!["Super Helper".to_string(), "Zed".to_string()]);

    assert!(!s.set_active_bot("ghost"));
    assert!(!s.set_active_bot("   "));
    assert!(s.delete_bot(&second.id));
    assert!(s.get_bot(&second.id).is_none());
    assert!(!s.delete_bot(&second.id));
    assert!(!s.delete_bot(""));
}

#[test]
fn bot_validation_errors_match_memory_storage() {
    let s = test_storage();

    // Empty name on create.
    let bad = new_bot_input("  ");
    match s.create_bot(bad) {
        Err(ApiError::Invalid(msg)) => assert_eq!(msg, "name is required"),
        other => panic!("expected Invalid, got {other:?}"),
    }

    // Empty id on update.
    let empty_patch = Map::new();
    match s.update_bot(" ", &empty_patch) {
        Err(ApiError::Invalid(msg)) => {
            assert_eq!(msg, "bot_id must be a non-empty string")
        }
        other => panic!("expected Invalid, got {other:?}"),
    }

    // Unknown id.
    let created = s.create_bot(new_bot_input("One")).expect("create");
    let mut patch = Map::new();
    patch.insert("name".to_string(), Value::String("X".to_string()));
    match s.update_bot("ghost", &patch) {
        Err(ApiError::NotFound(_)) => {}
        other => panic!("expected NotFound, got {other:?}"),
    }

    // No updatable fields (unknown keys only).
    let mut unknown_only = Map::new();
    unknown_only.insert("nope".to_string(), Value::Bool(true));
    match s.update_bot(&created.id, &unknown_only) {
        Err(ApiError::Invalid(msg)) => assert_eq!(msg, "no updatable fields given"),
        other => panic!("expected Invalid, got {other:?}"),
    }

    // Empty patch map.
    match s.update_bot(&created.id, &Map::new()) {
        Err(ApiError::Invalid(msg)) => assert_eq!(msg, "no updatable fields given"),
        other => panic!("expected Invalid, got {other:?}"),
    }

    // Bad field types.
    let mut bad_name = Map::new();
    bad_name.insert("name".to_string(), Value::Number(1.into()));
    assert!(matches!(
        s.update_bot(&created.id, &bad_name),
        Err(ApiError::Invalid(_))
    ));
    let mut bad_list = Map::new();
    bad_list.insert("allowed_tools".to_string(), Value::String("x".to_string()));
    assert!(matches!(
        s.update_bot(&created.id, &bad_list),
        Err(ApiError::Invalid(_))
    ));
}

#[test]
fn bots_survive_reopen() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("boom.db");
    let id = {
        let s = SqliteStorage::new(DbStorage::open(&db_path).expect("open"));
        let bot = s.create_bot(new_bot_input("Persistent")).expect("create");
        assert!(s.set_active_bot(&bot.id));
        bot.id
    };
    // New handle on the same file: everything is still there.
    let s2 = SqliteStorage::new(DbStorage::open(&db_path).expect("reopen"));
    let fetched = s2.get_bot(&id).expect("get after reopen");
    assert_eq!(fetched.name, "Persistent");
    assert_eq!(fetched.description, "test bot");
    assert!(fetched.is_active);
    assert_eq!(s2.active_bot().expect("active").id, id);
    assert_eq!(s2.list_bots().len(), 1);
}

#[test]
fn concurrent_bot_creation_has_unique_ids() {
    use std::sync::Arc;
    use std::thread;

    let s = Arc::new(test_storage());
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let s = Arc::clone(&s);
            thread::spawn(move || {
                for _ in 0..10 {
                    let bot = s
                        .create_bot(new_bot_input(&format!("t{i}")))
                        .expect("create");
                    assert!(!bot.id.is_empty());
                }
            })
        })
        .collect();
    for h in handles {
        h.join().expect("thread");
    }
    let bots = s.list_bots();
    assert_eq!(bots.len(), 80);
    let mut ids: Vec<String> = bots.into_iter().map(|b| b.id).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 80, "bot ids must be unique");
}

// -- groups --

#[test]
fn group_mute_and_policy() {
    let s = test_storage();
    assert!(s.list_groups().is_empty());
    assert!(s.get_group("telegram", "g1").is_none());

    s.register_group(&test_group("telegram", "g1")).expect("register");
    s.register_group(&test_group("discord", "g2")).expect("register");
    let groups = s.list_groups();
    assert_eq!(groups.len(), 2);
    // Ordered by (channel, group_id).
    assert_eq!(groups[0].channel, "discord");
    assert_eq!(groups[1].channel, "telegram");
    let g1 = s.get_group("telegram", "g1").expect("get");
    assert_eq!(g1.name, "Test Group");
    assert_eq!(g1.message_count, 7);

    s.set_group_muted("telegram", "g1", true).expect("mute");
    let muted = s.get_group("telegram", "g1").expect("get");
    assert_eq!(muted.settings.get("muted"), Some(&Value::Bool(true)));
    s.set_group_muted("telegram", "g1", false).expect("unmute");
    let unmuted = s.get_group("telegram", "g1").expect("get");
    assert_eq!(unmuted.settings.get("muted"), Some(&Value::Bool(false)));

    let policy = serde_json::json!({"allow": ["chat"], "max_messages": 100});
    let back = s
        .set_group_policy("telegram", "g1", &policy)
        .expect("policy");
    assert_eq!(back, policy);
    assert_eq!(s.get_group("telegram", "g1").expect("get").policy, policy);

    // Unknown groups.
    assert!(matches!(
        s.set_group_muted("telegram", "ghost", true),
        Err(ApiError::NotFound(_))
    ));
    assert!(matches!(
        s.set_group_policy("telegram", "ghost", &policy),
        Err(ApiError::NotFound(_))
    ));
}

#[test]
fn groups_survive_reopen() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("boom.db");
    {
        let s = SqliteStorage::new(DbStorage::open(&db_path).expect("open"));
        s.register_group(&test_group("telegram", "g1")).expect("register");
        s.set_group_muted("telegram", "g1", true).expect("mute");
    }
    let s2 = SqliteStorage::new(DbStorage::open(&db_path).expect("reopen"));
    let g = s2.get_group("telegram", "g1").expect("get after reopen");
    assert_eq!(g.message_count, 7);
    assert_eq!(g.settings.get("muted"), Some(&Value::Bool(true)));
}

// -- bot groups --

#[test]
fn bot_group_crud_via_trait() {
    let s = test_storage();
    let b1 = s.create_bot(new_bot_input("One")).expect("create bot");
    let b2 = s.create_bot(new_bot_input("Two")).expect("create bot");

    // Unknown bot id → NotFound.
    match s.create_bot_group("Team", vec!["ghost".to_string()]) {
        Err(ApiError::NotFound(msg)) => assert!(msg.contains("ghost"), "{msg}"),
        other => panic!("expected NotFound, got {other:?}"),
    }
    // Blank name → Invalid.
    match s.create_bot_group("  ", vec![]) {
        Err(ApiError::Invalid(msg)) => assert_eq!(msg, "name is required"),
        other => panic!("expected Invalid, got {other:?}"),
    }

    let g = s
        .create_bot_group("Team", vec![b1.id.clone(), b2.id.clone()])
        .expect("create");
    assert_eq!(g.name, "Team");
    assert_eq!(g.bot_ids, vec![b1.id.clone(), b2.id.clone()]);
    assert!(g.created_at > 0);

    let fetched = s.get_bot_group(&g.id).expect("get");
    assert_eq!(fetched.id, g.id);
    assert!(s.get_bot_group("nope").is_none());
    assert_eq!(s.list_bot_groups().len(), 1);

    // Adding is idempotent.
    let g2 = s.add_bot_to_group(&g.id, &b1.id).expect("add dup");
    assert_eq!(g2.bot_ids.len(), 2);
    // Unknown bot / unknown group.
    assert!(matches!(
        s.add_bot_to_group(&g.id, "ghost"),
        Err(ApiError::NotFound(_))
    ));
    assert!(matches!(
        s.add_bot_to_group("ghost", &b1.id),
        Err(ApiError::NotFound(_))
    ));
    assert!(matches!(
        s.remove_bot_from_group("ghost", &b1.id),
        Err(ApiError::NotFound(_))
    ));

    // Removing a non-member → NotFound.
    let b3 = s.create_bot(new_bot_input("Three")).expect("create bot");
    assert!(matches!(
        s.remove_bot_from_group(&g.id, &b3.id),
        Err(ApiError::NotFound(_))
    ));
    let g3 = s.remove_bot_from_group(&g.id, &b1.id).expect("remove");
    assert_eq!(g3.bot_ids, vec![b2.id.clone()]);

    // Messages.
    let m1 = s
        .add_bot_group_message(&g.id, "", "user", "hello", &GroupMessageMeta::default())
        .expect("message");
    let m2 = s
        .add_bot_group_message(&g.id, &b2.id, "Two", "hi", &GroupMessageMeta::default())
        .expect("message");
    assert_ne!(m1.id, m2.id);
    assert_eq!(m1.bot_name, "user");
    let messages = s.list_bot_group_messages(&g.id);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].id, m1.id);
    assert_eq!(messages[1].text, "hi");
    assert!(matches!(
        s.add_bot_group_message("ghost", "", "user", "x", &GroupMessageMeta::default()),
        Err(ApiError::NotFound(_))
    ));
    assert!(s.list_bot_group_messages("ghost").is_empty());

    // Deleting the group deletes its messages too.
    assert!(s.delete_bot_group(&g.id));
    assert!(s.get_bot_group(&g.id).is_none());
    assert!(s.list_bot_group_messages(&g.id).is_empty());
    assert!(!s.delete_bot_group(&g.id));
    assert!(!s.delete_bot_group(""));
}

#[test]
fn bot_group_last_message_via_trait() {
    // SQLite parity through the server trait (preview-design §2.3):
    // list/get carry the embedded preview, create/empty carry null.
    let s = test_storage();
    let b1 = s.create_bot(new_bot_input("One")).expect("create bot");
    let g = s
        .create_bot_group("Team", vec![b1.id.clone()])
        .expect("create");
    assert_eq!(g.last_message, None);
    assert_eq!(s.get_bot_group(&g.id).expect("get").last_message, None);
    assert_eq!(s.list_bot_groups()[0].last_message, None);

    s.add_bot_group_message(&g.id, "", "user", "hello", &GroupMessageMeta::default())
        .expect("message");
    let last = s
        .add_bot_group_message(&g.id, &b1.id, "One", "latest", &GroupMessageMeta::default())
        .expect("message");

    let messages = s.list_bot_group_messages(&g.id);
    assert_eq!(messages.last().expect("has messages").id, last.id);

    let fetched = s.get_bot_group(&g.id).expect("get");
    let lm = fetched.last_message.as_ref().expect("preview");
    assert_eq!(lm.id, last.id);
    assert_eq!(lm.text, "latest");
    assert_eq!(lm.bot_id, b1.id);
    assert_eq!(lm.created_at, last.created_at);

    let listed = s.list_bot_groups();
    assert_eq!(
        listed[0].last_message.as_ref().map(|m| &m.id),
        Some(&last.id)
    );
}

#[test]
fn bot_group_message_meta_on_returned_message() {
    // Trait-level contract on this branch: the message returned by
    // add_bot_group_message carries the (normalized) meta that was
    // passed in. Durable column persistence + list round-trip land
    // with the persist-sqlite slice (add/list_messages_with_meta) —
    // (An integrator note in Vietnamese: "the drift is the
    // integrator's to resolve".)
    use crate::server::state::{GroupMessageMeta as Meta, GroupPlanStep as Step};
    let s = test_storage();
    let bot = s.create_bot(new_bot_input("One")).expect("create bot");
    let g = s
        .create_bot_group("Team", vec![bot.id.clone()])
        .expect("create group");
    let meta = Meta {
        plan: vec![Step {
            text: "Bước 1".to_string(),
            status: "done".to_string(),
            error: None,
        }],
        thought: Some("nghĩ".to_string()),
        narration: None,
        synthesis: true,
        dm_id: None,
        reply_to_id: None,
    };
    let m = s
        .add_bot_group_message(&g.id, &bot.id, "One", "Câu tổng hợp", &meta)
        .expect("message with meta");
    assert_eq!(m.meta(), meta);
    assert!(m.synthesis);
    assert_eq!(m.plan.len(), 1);
}

#[test]
fn bot_groups_survive_reopen() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("boom.db");
    let (group_id, bot_id) = {
        let s = SqliteStorage::new(DbStorage::open(&db_path).expect("open"));
        let bot = s.create_bot(new_bot_input("One")).expect("create bot");
        let g = s
            .create_bot_group("Team", vec![bot.id.clone()])
            .expect("create");
        s.add_bot_group_message(&g.id, &bot.id, "One", "hello", &GroupMessageMeta::default())
            .expect("message");
        (g.id, bot.id)
    };
    let s2 = SqliteStorage::new(DbStorage::open(&db_path).expect("reopen"));
    let g = s2.get_bot_group(&group_id).expect("get after reopen");
    assert_eq!(g.name, "Team");
    assert_eq!(g.bot_ids, vec![bot_id]);
    let messages = s2.list_bot_group_messages(&group_id);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].text, "hello");
}

/// Wave-2 integration proof (REPORT2 §3.7): a message written with a
/// full turn trace through the SqliteStorage trait must come back with
/// all five trace fields intact after the DB is closed and reopened —
/// the slices were only verified on return values / MemoryStorage.
#[test]
fn bot_group_message_trace_survives_reopen() {
    use crate::server::state::GroupPlanStep;
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("boom.db");
    let group_id = {
        let s = SqliteStorage::new(DbStorage::open(&db_path).expect("open"));
        let bot = s.create_bot(new_bot_input("Chief")).expect("create bot");
        let g = s
            .create_bot_group("TraceTeam", vec![bot.id.clone()])
            .expect("create");
        let meta = GroupMessageMeta {
            plan: vec![
                GroupPlanStep { text: "step one".into(), status: "done".into(), error: None },
                GroupPlanStep { text: "step two".into(), status: "in_progress".into(), error: None },
            ],
            thought: Some("reasoning tail".into()),
            narration: Some("working on it".into()),
            synthesis: true,
            dm_id: None,
            reply_to_id: None,
        };
        s.add_bot_group_message(&g.id, &bot.id, "Chief", "final answer", &meta)
            .expect("message with trace");
        let dm_meta = GroupMessageMeta {
            dm_id: Some("dm_123".into()),
            ..Default::default()
        };
        s.add_bot_group_message(&g.id, "__dm__", "DM", "[dm:dm_123] handoff", &dm_meta)
            .expect("dm marker message");
        g.id
    };
    let s2 = SqliteStorage::new(DbStorage::open(&db_path).expect("reopen"));
    let messages = s2.list_bot_group_messages(&group_id);
    assert_eq!(messages.len(), 2);
    let m = &messages[0];
    assert_eq!(m.text, "final answer");
    assert_eq!(m.plan.len(), 2);
    assert_eq!(m.plan[0].text, "step one");
    assert_eq!(m.plan[0].status, "done");
    assert_eq!(m.plan[1].status, "in_progress");
    assert_eq!(m.thought.as_deref(), Some("reasoning tail"));
    assert_eq!(m.narration.as_deref(), Some("working on it"));
    assert!(m.synthesis);
    assert_eq!(m.dm_id, None);
    let dm = &messages[1];
    assert_eq!(dm.dm_id.as_deref(), Some("dm_123"));
    assert!(dm.plan.is_empty());
    assert!(!dm.synthesis);
}

// -- marketplace --

#[test]
fn plugin_enable_and_uninstall() {
    let s = test_storage();
    assert!(s.plugins().is_empty());

    s.install_plugin(&test_plugin("alpha")).expect("install");
    s.install_plugin(&test_plugin("beta")).expect("install");
    let names: Vec<String> =
        s.plugins().into_iter().map(|p| p.name).collect();
    assert_eq!(names, vec!["alpha".to_string(), "beta".to_string()]);

    // Enabling an unknown plugin is a 404.
    assert!(matches!(
        s.enable_plugin("ghost"),
        Err(ApiError::NotFound(_))
    ));

    s.enable_plugin("alpha").expect("enable");
    let alpha = s.plugins().into_iter().find(|p| p.name == "alpha").expect("alpha");
    assert!(alpha.enabled);
    assert_eq!(alpha.version, "1.0.0");
    assert_eq!(alpha.author, "tester");

    assert!(s.uninstall_plugin("beta"));
    assert_eq!(s.plugins().len(), 1);
    assert!(!s.uninstall_plugin("beta"));
}

#[test]
fn disabled_tools_round_trip() {
    let s = test_storage();
    assert!(s.disabled_tools().is_empty());

    s.set_tool_disabled("shell_run", true);
    s.set_tool_disabled("web_search", true);
    let disabled = s.disabled_tools();
    assert!(disabled.contains("shell_run"));
    assert!(disabled.contains("web_search"));

    s.set_tool_disabled("shell_run", false);
    let disabled = s.disabled_tools();
    assert!(!disabled.contains("shell_run"));
    assert!(disabled.contains("web_search"));

    // Disabling an already-disabled tool is idempotent.
    s.set_tool_disabled("web_search", true);
    assert_eq!(s.disabled_tools().len(), 1);
}

#[test]
fn marketplace_state_survives_reopen() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("boom.db");
    {
        let s = SqliteStorage::new(DbStorage::open(&db_path).expect("open"));
        s.install_plugin(&test_plugin("alpha")).expect("install");
        s.enable_plugin("alpha").expect("enable");
        s.set_tool_disabled("shell_run", true);
    }
    let s2 = SqliteStorage::new(DbStorage::open(&db_path).expect("reopen"));
    let plugins = s2.plugins();
    assert_eq!(plugins.len(), 1);
    assert!(plugins[0].enabled);
    assert!(s2.disabled_tools().contains("shell_run"));
}

#[test]
fn compact_watermark_roundtrip() {
    let s = test_store();
    // Never compacted: no watermark.
    assert_eq!(s.compact_watermark("sess1"), None);
    s.set_compact_watermark("sess1", 123).expect("set");
    assert_eq!(s.compact_watermark("sess1"), Some(123));
    // Overwrites, and sessions are isolated.
    s.set_compact_watermark("sess1", 200).expect("set again");
    assert_eq!(s.compact_watermark("sess1"), Some(200));
    assert_eq!(s.compact_watermark("sess2"), None);
}

// ---------------------------------------------------------------------------
// A2-W2-03 / W2-04 race + format tests. Every race test binds ONLY to
// the pre-fix trait surface, so they compile — and fail — on base.
// ---------------------------------------------------------------------------

fn distinct_bot_input(tag: &str) -> ApiNewBot {
    ApiNewBot {
        name: format!("Bot-{tag}"),
        description: format!("desc-{tag}"),
        system_prompt: format!("prompt-{tag}"),
        avatar_emoji: "🧪".to_string(),
        avatar_variant: Some("oval".to_string()),
        avatar_color: Some("#22c55e".to_string()),
        allowed_tools: Some(vec![format!("tool-{tag}")]),
        denied_tools: None,
        channel_bindings: Some(vec!["telegram".to_string()]),
        skill_names: vec![format!("skill-{tag}")],
        provider_id: Some(format!("prov-{tag}")),
        model: Some(format!("model-{tag}")),
        template_key: None,
    }
}

/// One fresh-state iteration of the disjoint-field update race:
/// 10 barrier-released threads each patch a DIFFERENT field of the
/// same bot; afterwards every field must carry its raced value.
fn assert_disjoint_update_bot_race(iter: usize) {
    use std::sync::{Arc, Barrier};
    use std::thread;
    let s = Arc::new(test_storage());
    let bot = s.create_bot(new_bot_input("Race")).expect("create");
    let cases: Vec<(&str, Value)> = vec![
        ("description", Value::String("desc-raced".to_string())),
        ("avatar_emoji", Value::String("🚀".to_string())),
        ("avatar_variant", Value::String("nova".to_string())),
        ("avatar_color", Value::String("#112233".to_string())),
        (
            "allowed_tools",
            serde_json::json!(["tool-a"]),
        ),
        (
            "denied_tools",
            serde_json::json!(["tool-b"]),
        ),
        (
            "channel_bindings",
            serde_json::json!(["discord"]),
        ),
        (
            "skill_names",
            serde_json::json!(["skill-x"]),
        ),
        ("provider_id", Value::String("prov-race".to_string())),
        ("model", Value::String("model-race".to_string())),
    ];
    let barrier = Arc::new(Barrier::new(cases.len()));
    let mut handles = Vec::new();
    for (key, value) in cases {
        let s = Arc::clone(&s);
        let b = Arc::clone(&barrier);
        let id = bot.id.clone();
        handles.push(thread::spawn(move || {
            let mut patch = Map::new();
            patch.insert(key.to_string(), value);
            b.wait();
            s.update_bot(&id, &patch).expect("disjoint update");
        }));
    }
    for h in handles {
        h.join().expect("updater thread");
    }
    let got = s.get_bot(&bot.id).expect("bot still exists");
    assert_eq!(got.description, "desc-raced", "iteration {iter}");
    assert_eq!(got.avatar_emoji, "🚀", "iteration {iter}");
    assert_eq!(got.avatar_variant.as_deref(), Some("nova"), "iteration {iter}");
    assert_eq!(got.avatar_color.as_deref(), Some("#112233"), "iteration {iter}");
    assert_eq!(got.allowed_tools, vec!["tool-a".to_string()], "iteration {iter}");
    assert_eq!(got.denied_tools, vec!["tool-b".to_string()], "iteration {iter}");
    assert_eq!(
        got.channel_bindings,
        vec!["discord".to_string()],
        "iteration {iter}"
    );
    assert_eq!(got.skill_names, vec!["skill-x".to_string()], "iteration {iter}");
    assert_eq!(got.provider_id.as_deref(), Some("prov-race"), "iteration {iter}");
    assert_eq!(got.model.as_deref(), Some("model-race"), "iteration {iter}");
}

#[test]
fn w2_03_parallel_disjoint_update_bot_all_fields_survive() {
    for iter in 0..10 {
        assert_disjoint_update_bot_race(iter);
    }
}

#[test]
fn w2_03_parallel_group_muted_vs_policy_both_survive() {
    use std::sync::{Arc, Barrier};
    use std::thread;
    // 10 fresh-state iterations: muting a registered group races
    // setting its policy — disjoint fields of the SAME kv blob.
    for iter in 0..10 {
        let s = Arc::new(test_storage());
        s.register_group(&test_group("telegram", "g1")).expect("register");
        let policy = serde_json::json!({"allow": ["chat"], "max_messages": 42});
        let barrier = Arc::new(Barrier::new(2));
        let s1 = Arc::clone(&s);
        let b1 = Arc::clone(&barrier);
        let muter = thread::spawn(move || {
            b1.wait();
            s1.set_group_muted("telegram", "g1", true).expect("mute");
        });
        let s2 = Arc::clone(&s);
        let p = policy.clone();
        let policier = thread::spawn(move || {
            barrier.wait();
            s2.set_group_policy("telegram", "g1", &p).expect("policy");
        });
        muter.join().expect("muter thread");
        policier.join().expect("policier thread");
        let g = s.get_group("telegram", "g1").expect("group exists");
        assert_eq!(
            g.settings.get("muted"),
            Some(&Value::Bool(true)),
            "iteration {iter}: mute was lost"
        );
        assert_eq!(g.policy, policy, "iteration {iter}: policy was lost");
    }
}

#[test]
fn w2_03_parallel_set_tool_disabled_distinct_tools_all_survive() {
    use std::sync::{Arc, Barrier};
    use std::thread;
    // 10 fresh-state iterations: 12 threads each disable a distinct
    // tool; the persisted disabled set must contain all 12.
    for iter in 0..10 {
        let s = Arc::new(test_storage());
        let barrier = Arc::new(Barrier::new(12));
        let mut handles = Vec::new();
        for t in 0..12 {
            let s = Arc::clone(&s);
            let b = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                b.wait();
                s.set_tool_disabled(&format!("tool-{t}"), true);
            }));
        }
        for h in handles {
            h.join().expect("disabler thread");
        }
        let disabled = s.disabled_tools();
        assert_eq!(disabled.len(), 12, "iteration {iter}: disables were lost: {disabled:?}");
        for t in 0..12 {
            assert!(
                disabled.contains(&format!("tool-{t}")),
                "iteration {iter}: tool-{t} missing"
            );
        }
    }
}

#[test]
fn w2_04_parallel_create_bot_storm_each_bot_has_own_meta() {
    use std::sync::{Arc, Barrier};
    use std::thread;
    // 10 fresh-state iterations: 8 threads × 5 creates; every bot
    // must list with its OWN exact meta, never a neighbour's or a
    // defaulted one.
    for iter in 0..10 {
        let s = Arc::new(test_storage());
        let barrier = Arc::new(Barrier::new(8));
        let mut handles = Vec::new();
        for t in 0..8 {
            let s = Arc::clone(&s);
            let b = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                b.wait();
                let mut made = Vec::new();
                for j in 0..5 {
                    let tag = format!("{t}-{j}");
                    let bot = s
                        .create_bot(distinct_bot_input(&tag))
                        .expect("create in storm");
                    made.push((bot.id, tag));
                }
                made
            }));
        }
        let mut all: Vec<(String, String)> = Vec::new();
        for h in handles {
            all.extend(h.join().expect("creator thread"));
        }
        assert_eq!(all.len(), 40, "iteration {iter}");
        assert_eq!(s.list_bots().len(), 40, "iteration {iter}");
        for (id, tag) in &all {
            let got = s.get_bot(id).expect("created bot lists");
            assert_eq!(got.name, format!("Bot-{tag}"), "iteration {iter}");
            assert_eq!(got.description, format!("desc-{tag}"), "iteration {iter}");
            assert_eq!(got.system_prompt, format!("prompt-{tag}"), "iteration {iter}");
            assert_eq!(
                got.allowed_tools,
                vec![format!("tool-{tag}")],
                "iteration {iter}"
            );
            assert_eq!(
                got.skill_names,
                vec![format!("skill-{tag}")],
                "iteration {iter}"
            );
            assert_eq!(
                got.provider_id.as_deref(),
                Some(format!("prov-{tag}").as_str()),
                "iteration {iter}"
            );
            assert_eq!(
                got.model.as_deref(),
                Some(format!("model-{tag}").as_str()),
                "iteration {iter}"
            );
        }
    }
}

#[test]
fn w2_04_parallel_disjoint_update_bot_storm_all_patches_present() {
    // Same race as W2-03 by design (the findings overlap in
    // update_bot): a storm of disjoint patches must apply atomically
    // — all of them, never a subset presented as success.
    for iter in 0..10 {
        assert_disjoint_update_bot_race(iter);
    }
}

#[test]
fn w2_04_update_vs_delete_race_leaves_no_orphan_meta() {
    use std::sync::{Arc, Barrier};
    use std::thread;
    // 10 fresh-state iterations: a wide update (a 20k-entry tool list
    // keeps the patch loop busy, widening the pre-fix window between
    // the meta read and the meta write) races a delete. Afterwards
    // the bot must be gone AND its meta blob must be gone — a
    // surviving blob means the update wrote meta for a deleted bot
    // (torn state) instead of failing with NotFound.
    for iter in 0..10 {
        let s = Arc::new(test_storage());
        let bot = s.create_bot(new_bot_input("Doomed")).expect("create");
        let tools: Vec<Value> = (0..20_000)
            .map(|i| Value::String(format!("tool-{i}")))
            .collect();
        let mut patch = Map::new();
        patch.insert("allowed_tools".to_string(), Value::Array(tools));
        patch.insert(
            "description".to_string(),
            Value::String("raced-desc".to_string()),
        );
        let barrier = Arc::new(Barrier::new(2));
        let s1 = Arc::clone(&s);
        let b1 = Arc::clone(&barrier);
        let id1 = bot.id.clone();
        let updater = thread::spawn(move || {
            b1.wait();
            match s1.update_bot(&id1, &patch) {
                Ok(_) => {}
                Err(ApiError::NotFound(_)) => {}
                Err(e) => panic!("unexpected update error: {e:?}"),
            }
        });
        let s2 = Arc::clone(&s);
        let id2 = bot.id.clone();
        let deleter = thread::spawn(move || {
            barrier.wait();
            s2.delete_bot(&id2)
        });
        updater.join().expect("updater thread");
        assert!(deleter.join().expect("deleter thread"), "iteration {iter}: delete must win the bot");
        assert!(s.get_bot(&bot.id).is_none(), "iteration {iter}: bot resurrected");
        let meta = s
            .inner()
            .kv()
            .get(&format!("bots.meta.{}", bot.id))
            .expect("kv get");
        assert!(
            meta.is_none(),
            "iteration {iter}: orphan meta blob survived the update/delete race"
        );
    }
}

#[test]
fn w2_format_compat_literal_prefix_blobs_load_unchanged() {
    // Literal fixtures in the exact shapes the pre-fix code wrote:
    // a BotMeta blob, a seen-ids array and a registered-group blob
    // must load through the new code paths with every field intact.
    let s = test_storage();
    let kv = s.inner().kv();

    // -- BotMeta blob (bots row + literal meta JSON) --
    let bot_id = "bot_1700000000_4242_7";
    s.inner()
        .bots()
        .create(&super::super::NewBot {
            id: bot_id.to_string(),
            name: "Fixture".to_string(),
            system_prompt: "fixture prompt".to_string(),
            model: String::new(),
            provider: String::new(),
        })
        .expect("create fixture row");
    kv.set(
        &format!("bots.meta.{bot_id}"),
        r##"{"description":"fixture desc","avatar_emoji":"🦉","avatar_variant":"oval","avatar_color":"#22c55e","allowed_tools":["shell_run"],"denied_tools":["danger"],"channel_bindings":["telegram"],"skill_names":["research"],"provider_id":"prov-1","model":"model-1","created_at":"2026-01-01T00:00:00","updated_at":"2026-01-02T00:00:00"}"##,
    )
    .expect("write fixture meta");
    let bot = s.get_bot(bot_id).expect("fixture bot loads");
    assert_eq!(bot.name, "Fixture");
    assert_eq!(bot.description, "fixture desc");
    assert_eq!(bot.avatar_emoji, "🦉");
    assert_eq!(bot.avatar_variant.as_deref(), Some("oval"));
    assert_eq!(bot.avatar_color.as_deref(), Some("#22c55e"));
    assert_eq!(bot.allowed_tools, vec!["shell_run".to_string()]);
    assert_eq!(bot.denied_tools, vec!["danger".to_string()]);
    assert_eq!(bot.channel_bindings, vec!["telegram".to_string()]);
    assert_eq!(bot.skill_names, vec!["research".to_string()]);
    assert_eq!(bot.provider_id.as_deref(), Some("prov-1"));
    assert_eq!(bot.model.as_deref(), Some("model-1"));
    assert_eq!(bot.created_at, "2026-01-01T00:00:00");
    assert_eq!(bot.updated_at, "2026-01-02T00:00:00");

    // -- seen-ids array --
    kv.set("channels.runner_seen.telegram", r#"["m-1","m-2","m-3"]"#)
        .expect("write fixture seen ids");
    assert_eq!(
        s.channel_seen_ids("telegram"),
        vec!["m-1".to_string(), "m-2".to_string(), "m-3".to_string()]
    );
    s.set_channel_seen_ids(
        "telegram",
        vec![
            "m-1".to_string(),
            "m-2".to_string(),
            "m-3".to_string(),
            "m-4".to_string(),
        ],
    )
    .expect("rewrite seen ids");
    assert_eq!(
        kv.get("channels.runner_seen.telegram").expect("read back").as_deref(),
        Some(r#"["m-1","m-2","m-3","m-4"]"#),
        "seen-ids array format must stay a plain JSON array"
    );

    // -- registered-group blob --
    kv.set(
        "groups.registered.telegram/g-fixture",
        r#"{"channel":"telegram","group_id":"g-fixture","name":"Fixture Group","settings":{"muted":false},"message_count":7,"member_count":3,"policy":{"allow":["chat"]},"created_at":"2026-01-01T00:00:00","last_active":"2026-01-01T01:00:00"}"#,
    )
    .expect("write fixture group");
    let g = s.get_group("telegram", "g-fixture").expect("fixture group loads");
    assert_eq!(g.name, "Fixture Group");
    assert_eq!(g.message_count, 7);
    assert_eq!(g.member_count, 3);
    assert_eq!(g.policy, serde_json::json!({"allow": ["chat"]}));
    // The new one-lock mute path must preserve every other field.
    s.set_group_muted("telegram", "g-fixture", true).expect("mute fixture");
    let g = s.get_group("telegram", "g-fixture").expect("group after mute");
    assert_eq!(g.settings.get("muted"), Some(&Value::Bool(true)));
    assert_eq!(g.name, "Fixture Group");
    assert_eq!(g.message_count, 7);
    assert_eq!(g.policy, serde_json::json!({"allow": ["chat"]}));
}

// ---------------------------------------------------------------------------
// A2-W2-06: deleting a bot / bot group must cascade to its derived
// sessions (and their messages) — and to NOTHING else. Correctness
// tests on pre-existing surface only: they fail on base, where the
// sessions were orphaned.
// ---------------------------------------------------------------------------

fn seed_session(s: &SqliteStorage, session_id: &str, text: &str) {
    s.append_session_message(session_id, "user", text);
}

fn live_session_ids(s: &SqliteStorage) -> Vec<String> {
    s.list_sessions().into_iter().map(|x| x.id).collect()
}

#[test]
fn w2_06_delete_bot_removes_only_own_derived_sessions() {
    let s = test_storage();
    let owner = s.create_bot(new_bot_input("Owner")).expect("create owner");
    let other = s.create_bot(new_bot_input("Other")).expect("create other");
    let g = s
        .create_bot_group("Team", vec![owner.id.clone(), other.id.clone()])
        .expect("create group");
    let g2 = s
        .create_bot_group("Second", vec![owner.id.clone()])
        .expect("create group 2");
    // A different bot id that shares a string prefix with the owner's
    // (the owner's counter component plus one extra digit).
    let lookalike = format!("{}9", owner.id);

    let owner_sessions = vec![
        format!("botmsg_{}", owner.id),
        format!("botmsg_dm_{}", owner.id),
        format!("botmsg_{}_{}", g.id, owner.id),
        format!("botmsg_{}_{}", g2.id, owner.id),
    ];
    let survivor_sessions = vec![
        format!("botmsg_{}", other.id),
        format!("botmsg_dm_{}", other.id),
        format!("botmsg_{}_{}", g.id, other.id),
        format!("botmsg_{lookalike}"),
        format!("botmsg_dm_{lookalike}"),
        format!("botmsg_{}_{lookalike}", g.id),
        "chan_telegram_123".to_string(),
        "cron_job_weekly".to_string(),
        "plain-session".to_string(),
    ];
    for (i, sid) in owner_sessions.iter().enumerate() {
        seed_session(&s, sid, &format!("ownersecret-{i}"));
    }
    for sid in &survivor_sessions {
        seed_session(&s, sid, &format!("keep-{sid}"));
    }
    let before = live_session_ids(&s);
    for sid in owner_sessions.iter().chain(survivor_sessions.iter()) {
        assert!(before.contains(sid), "seeded session {sid} must exist");
    }
    assert_eq!(
        s.inner()
            .sessions()
            .search_messages("ownersecret", 50)
            .expect("search before")
            .len(),
        4,
        "owner sessions are FTS-searchable before deletion"
    );

    assert!(s.delete_bot(&owner.id));

    let after = live_session_ids(&s);
    for sid in &owner_sessions {
        assert!(!after.contains(sid), "owner session {sid} survived delete_bot");
        assert!(
            s.list_session_messages(sid).is_empty(),
            "owner session {sid} messages survived delete_bot"
        );
    }
    assert!(
        s.inner()
            .sessions()
            .search_messages("ownersecret", 50)
            .expect("search after")
            .is_empty(),
        "owner messages must leave the FTS index with their sessions"
    );
    for sid in &survivor_sessions {
        assert!(after.contains(sid), "survivor session {sid} was deleted");
        let msgs = s.list_session_messages(sid);
        assert_eq!(msgs.len(), 1, "survivor session {sid} lost its message");
        assert_eq!(msgs[0].content, format!("keep-{sid}"));
    }
    // The other bot and both groups still exist.
    assert!(s.get_bot(&other.id).is_some());
    assert!(s.get_bot_group(&g.id).is_some());
    assert!(s.get_bot_group(&g2.id).is_some());
}

#[test]
fn w2_06_delete_bot_group_removes_only_its_member_sessions() {
    let s = test_storage();
    let a = s.create_bot(new_bot_input("Aaa")).expect("create a");
    let b = s.create_bot(new_bot_input("Bbb")).expect("create b");
    // A real bot that is not a member of the doomed group but HAS a
    // group-context session in it (a former member's leftover).
    let c = s.create_bot(new_bot_input("Ccc")).expect("create c");
    let g = s
        .create_bot_group("Doomed", vec![a.id.clone(), b.id.clone()])
        .expect("create group");
    let h = s
        .create_bot_group("Surviving", vec![a.id.clone(), b.id.clone()])
        .expect("create group 2");
    // A different group id sharing a string prefix with the doomed
    // group's (counter component plus one extra digit).
    let lookalike_group = format!("{}9", g.id);

    let doomed_sessions = vec![
        format!("botmsg_{}_{}", g.id, a.id),
        format!("botmsg_{}_{}", g.id, b.id),
        format!("botmsg_{}_{}", g.id, c.id),
    ];
    let survivor_sessions = vec![
        format!("botmsg_{}_{}", h.id, a.id),
        format!("botmsg_{}_{}", h.id, b.id),
        format!("botmsg_{}", a.id),
        format!("botmsg_dm_{}", a.id),
        format!("botmsg_{}_{}", lookalike_group, a.id),
        "chan_discord_9".to_string(),
    ];
    for sid in &doomed_sessions {
        seed_session(&s, sid, "groupsecret");
    }
    for sid in &survivor_sessions {
        seed_session(&s, sid, &format!("keep-{sid}"));
    }

    assert!(s.delete_bot_group(&g.id));

    let after = live_session_ids(&s);
    for sid in &doomed_sessions {
        assert!(!after.contains(sid), "group session {sid} survived delete_bot_group");
        assert!(s.list_session_messages(sid).is_empty());
    }
    for sid in &survivor_sessions {
        assert!(after.contains(sid), "survivor session {sid} was deleted");
        let msgs = s.list_session_messages(sid);
        assert_eq!(msgs.len(), 1, "survivor session {sid} lost its message");
        assert_eq!(msgs[0].content, format!("keep-{sid}"));
    }
    // Bots and the surviving group are untouched.
    assert!(s.get_bot(&a.id).is_some());
    assert!(s.get_bot(&b.id).is_some());
    assert!(s.get_bot_group(&h.id).is_some());
}