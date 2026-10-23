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
    // see REPORT-persist-memory.md, "lệch cần integrator xử lý".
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
                GroupPlanStep { text: "step one".into(), status: "done".into() },
                GroupPlanStep { text: "step two".into(), status: "in_progress".into() },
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