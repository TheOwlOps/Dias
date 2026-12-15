//! Tests for Proactive Messages: config parsing, the effective
//! gate, the ledger round-trip, the tick's cap / quiet / dedupe /
//! revalidation discipline, the Initiative cross-check, and the
//! bot-note path.

use super::*;
use crate::security::secret_shield::SecretShield;
use crate::server::defaults::MemoryStorage;
use crate::server::goal_runner::{RunnerConfigPatch};
use chrono::{TimeZone, Timelike};
use crate::server::initiative::{Suggestion, SuggestionKind, SuggestionStatus};
use crate::server::park_questions::ParkQuestion;
use crate::server::shift_reports::{ShiftPark, ShiftReport};
use crate::server::state::{NewBot, Storage};
use crate::tools::cron::{AcceptMode, CronJob, CronOutcome, CronOutcomeStatus};
use crate::tools::price_watch::{PriceAlert, RestockEvent};
use serde_json::{json, Value};

fn temp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "boom-proactive-test-{}-{}",
        std::process::id(),
        tag
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn now() -> i64 {
    crate::server::state::now_epoch()
}

fn bot_with(super_agent: Option<bool>, proactive_enabled: Option<bool>) -> Bot {
    Bot {
        id: "bot_a".to_string(),
        name: "A".to_string(),
        description: String::new(),
        system_prompt: "prompt".to_string(),
        avatar_emoji: "🤖".to_string(),
        avatar_variant: None,
        avatar_color: None,
        allowed_tools: Vec::new(),
        denied_tools: Vec::new(),
        channel_bindings: Vec::new(),
        ssh_host_ids: Vec::new(),
        external_agent_ids: Vec::new(),
        skill_names: Vec::new(),
        provider_id: None,
        model: None,
        sender_allowlist: Vec::new(),
        template_key: None,
        initiative_enabled: None,
        super_agent,
        proactive_enabled,
        created_at: "t".to_string(),
        updated_at: "t".to_string(),
        is_active: true,
    }
}

fn storage_with_bot() -> (MemoryStorage, Bot) {
    let storage = MemoryStorage::new();
    let bot = storage
        .create_bot(NewBot {
            name: "Pro".to_string(),
            description: String::new(),
            system_prompt: "You are Pro.".to_string(),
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
        .unwrap();
    (storage, bot)
}

fn patch(storage: &MemoryStorage, bot_id: &str, value: Value) {
    let Value::Object(patch) = value else { unreachable!() };
    storage.update_bot(bot_id, &patch).unwrap();
}

fn enable_global(storage: &MemoryStorage, cap: u32) {
    storage
        .set_proactive_config_raw(Some(&format!(
            "{{\"enabled\":true,\"daily_cap\":{cap}}}"
        )))
        .unwrap();
}

/// A plain bot: no Super, proactive follows the global config.
fn plain_bot(storage: &MemoryStorage) -> Bot {
    let (_, bot) = ((), storage_with_bot_bot(storage));
    bot
}

fn storage_with_bot_bot(storage: &MemoryStorage) -> Bot {
    // Helper kept separate so `plain_bot` reads plainly: creates a
    // bot on `storage` and strips the born-Super package flags so
    // only the global config gates it.
    let bot = storage
        .create_bot(NewBot {
            name: "Plain".to_string(),
            description: String::new(),
            system_prompt: "You are Plain.".to_string(),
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
        .unwrap();
    patch(
        storage,
        &bot.id,
        json!({"super_agent": false, "proactive_enabled": null, "initiative_enabled": null}),
    );
    storage.get_bot(&bot.id).unwrap()
}

fn seed_shift_report(home: &Path, report: ShiftReport) {
    let body = json!({ "reports": [report] });
    std::fs::write(home.join("shift_reports.json"), body.to_string()).unwrap();
}

fn shift_report(bot_id: &str, run_id: &str, status: &str, ended_at: i64, parks: Vec<ShiftPark>) -> ShiftReport {
    ShiftReport {
        id: format!("srep_{run_id}"),
        bot_id: bot_id.to_string(),
        run_id: run_id.to_string(),
        run_kind: "goal_runner".to_string(),
        goal_id: Some("goal_1".to_string()),
        goal_title: "Ship the thing".to_string(),
        session_id: format!("botmsg_{bot_id}"),
        status: status.to_string(),
        started_at: ended_at - 600,
        ended_at,
        turns: 3,
        input_tokens: 10,
        output_tokens: 10,
        total_tokens: 20,
        steps_closed: Vec::new(),
        steps_open: Vec::new(),
        goal_progress: None,
        parks_waiting: parks,
        denies: Vec::new(),
        zero_progress: false,
        outcome: Some("all done".to_string()),
        generated_at: ended_at,
    }
}

fn seed_park(home: &Path, bot_id: &str, id: &str, created_at: i64, expires_at: i64) {
    let record = ParkQuestion {
        id: id.to_string(),
        kind: "payment".to_string(),
        bot_id: bot_id.to_string(),
        session_id: format!("botmsg_{bot_id}"),
        tool: "stripe_create_charge".to_string(),
        text: "Charge a card — Pro plan (49 USD)".to_string(),
        created_at,
        expires_at,
    };
    let body = json!({ "records": [record], "seq": 1 });
    std::fs::write(home.join("park-questions.json"), body.to_string()).unwrap();
}

fn seed_price_alerts(home: &Path, bot_id: &str, count: usize, at: i64) {
    let alerts: Vec<PriceAlert> = (0..count)
        .map(|i| PriceAlert {
            id: format!("alert_{i}"),
            watch_id: format!("watch_{i}"),
            bot_id: bot_id.to_string(),
            url: format!("https://example.com/item-{i}"),
            note: format!("Item {i}"),
            old_price: Some(100.0),
            new_price: 80.0,
            target_price: None,
            currency: Some("USD".to_string()),
            created_at: at,
            seen: false,
        })
        .collect();
    let body = json!({ "watches": [], "alerts": alerts });
    std::fs::write(home.join("price_watches.json"), body.to_string()).unwrap();
}

fn seed_one_price_alert(home: &Path, bot_id: &str, old_price: Option<f64>, new_price: f64, at: i64) {
    let alert = PriceAlert {
        id: "alert_solo".to_string(),
        watch_id: "watch_solo".to_string(),
        bot_id: bot_id.to_string(),
        url: "https://example.com/solo".to_string(),
        note: "Solo item".to_string(),
        old_price,
        new_price,
        target_price: None,
        currency: Some("USD".to_string()),
        created_at: at,
        seen: false,
    };
    let body = json!({ "watches": [], "alerts": [alert] });
    std::fs::write(home.join("price_watches.json"), body.to_string()).unwrap();
}

fn seed_one_restock(home: &Path, bot_id: &str, seen: bool, at: i64) {
    let event = RestockEvent {
        id: "restock_solo".to_string(),
        watch_id: "watch_solo".to_string(),
        bot_id: bot_id.to_string(),
        url: "https://example.com/solo".to_string(),
        note: "Solo gadget".to_string(),
        price: Some(45.0),
        currency: Some("USD".to_string()),
        created_at: at,
        seen,
    };
    let body = json!({ "watches": [], "alerts": [], "restocks": [event] });
    std::fs::write(home.join("price_watches.json"), body.to_string()).unwrap();
}

fn set_quiet_around(home: &Path, bot_id: &str, at: i64) {
    // A two-hour window centred on `at` (local time).
    let local = chrono::Local.timestamp_opt(at, 0).single().unwrap();
    let mins = local.hour() * 60 + local.minute();
    let fmt = |m: u32| format!("{:02}:{:02}", (m % 1440) / 60, (m % 1440) % 60);
    goal_runner::update_config_at(
        home,
        bot_id,
        RunnerConfigPatch {
            quiet_start: Some(Some(fmt(mins + 1380))),
            quiet_end: Some(Some(fmt(mins + 60))),
            ..Default::default()
        },
    );
}

fn dm_messages(storage: &MemoryStorage, bot_id: &str) -> Vec<String> {
    storage
        .list_session_messages(&format!("botmsg_{bot_id}"))
        .into_iter()
        .map(|m| m.content)
        .collect()
}

// ---------------------------------------------------------------------------
// Config + gate
// ---------------------------------------------------------------------------

#[test]
fn config_defaults_off_cap_five_and_parses() {
    let (cfg, bad) = config_from_raw(None);
    assert!(!cfg.enabled);
    assert_eq!(cfg.daily_cap, 5);
    assert!(!bad);
    let (cfg, bad) = config_from_raw(Some(r#"{"enabled":true,"daily_cap":9}"#));
    assert!(cfg.enabled);
    assert_eq!(cfg.daily_cap, 9);
    assert!(!bad);
    let (cfg, _bad) = config_from_raw(Some(r#"{"enabled":true}"#));
    assert_eq!(cfg.daily_cap, 5, "missing cap falls back to the default");
    let (cfg, bad) = config_from_raw(Some("not json"));
    assert!(!cfg.enabled);
    assert_eq!(cfg.daily_cap, 5);
    assert!(bad);
}

#[test]
fn effective_gate_override_super_global() {
    let on = ProactiveConfig { enabled: true, daily_cap: 5 };
    let off = ProactiveConfig { enabled: false, daily_cap: 5 };
    // Override wins over everything.
    assert!(effective_enabled(&off, &bot_with(Some(false), Some(true))));
    assert!(!effective_enabled(&on, &bot_with(Some(true), Some(false))));
    // Super fallback: no override + Super on = on, even globally off.
    assert!(effective_enabled(&off, &bot_with(Some(true), None)));
    // Plain bot follows the global.
    assert!(effective_enabled(&on, &bot_with(Some(false), None)));
    assert!(!effective_enabled(&off, &bot_with(Some(false), None)));
    assert!(!effective_enabled(&off, &bot_with(None, None)));
}

// ---------------------------------------------------------------------------
// Ledger store
// ---------------------------------------------------------------------------

#[test]
fn ledger_round_trip_and_sent_keys() {
    let home = temp_home("roundtrip");
    let entry = ProactiveMessage {
        id: "pmsg_1".to_string(),
        bot_id: "bot_a".to_string(),
        kind: ProactiveKind::GoalCompleted,
        dedupe_key: "goal_done:run_1".to_string(),
        session_id: "botmsg_bot_a".to_string(),
        text: "done".to_string(),
        created_at: 100,
        delivered_at: Some(100),
        status: ProactiveStatus::Sent,
        source: "shift_report".to_string(),
        deliver_after: None,
    };
    save_messages_at(&home, &[entry.clone()]).unwrap();
    assert_eq!(load_messages_at(&home), vec![entry]);
    assert!(sent_dedupe_keys_at(&home).contains("goal_done:run_1"));
    assert!(sent_or_deferred_dedupe_keys_at(&home).contains("goal_done:run_1"));
    let listed = list_for_bot_at(&home, "bot_a", 10);
    assert_eq!(listed.len(), 1);
    let _ = std::fs::remove_dir_all(&home);
}

// ---------------------------------------------------------------------------
// Tick: send + dedupe, cap, quiet, parks
// ---------------------------------------------------------------------------

#[test]
fn tick_sends_goal_completed_once() {
    let home = temp_home("goal-done");
    let storage = MemoryStorage::new();
    let bot = plain_bot(&storage);
    enable_global(&storage, 5);
    let at = now();
    seed_shift_report(&home, shift_report(&bot.id, "run_1", "done", at - 60, Vec::new()));

    let out = tick_at(&home, &storage, at);
    assert_eq!(out.sent, 1);
    let msgs = dm_messages(&storage, &bot.id);
    assert_eq!(msgs.len(), 1);
    assert!(msgs[0].contains("Goal completed"), "text: {}", msgs[0]);

    // Second tick over the same event: dedupe — nothing new.
    let out = tick_at(&home, &storage, at + 60);
    assert_eq!(out.sent, 0);
    assert_eq!(dm_messages(&storage, &bot.id).len(), 1);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn tick_respects_daily_cap_but_not_for_park_class() {
    let home = temp_home("cap");
    let storage = MemoryStorage::new();
    let bot = plain_bot(&storage);
    enable_global(&storage, 5);
    let at = now();
    // Six capped signals (price alerts) + one park-class signal.
    seed_price_alerts(&home, &bot.id, 6, at - 60);
    seed_park(&home, &bot.id, "pq_1", at - 700, at + 3600);

    let out = tick_at(&home, &storage, at);
    // 5 price alerts (cap) + 1 park waiting (exempt) = 6 sent.
    assert_eq!(out.sent, 6, "outcome: {out:?}");
    let ledger = load_messages_at(&home);
    assert_eq!(ledger.len(), 6, "the 6th capped signal leaves NO entry");
    assert_eq!(
        ledger.iter().filter(|m| m.kind == ProactiveKind::PriceAlert).count(),
        5
    );
    assert_eq!(
        ledger.iter().filter(|m| m.kind == ProactiveKind::ParkWaiting).count(),
        1
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn price_alert_text_includes_rounded_drop_percent() {
    let home = temp_home("price-pct");
    let storage = MemoryStorage::new();
    let bot = plain_bot(&storage);
    enable_global(&storage, 5);
    let at = now();
    // 100 → 80 is exactly −20%.
    seed_one_price_alert(&home, &bot.id, Some(100.0), 80.0, at - 60);
    let out = tick_at(&home, &storage, at);
    assert_eq!(out.sent, 1);
    let msgs = dm_messages(&storage, &bot.id);
    assert_eq!(msgs.len(), 1);
    assert_eq!(
        msgs[0], "Price drop: Solo item — 100 → 80 USD (−20%)",
        "text: {}", msgs[0]
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn price_alert_text_without_old_price_has_no_percent() {
    let home = temp_home("price-no-old");
    let storage = MemoryStorage::new();
    let bot = plain_bot(&storage);
    enable_global(&storage, 5);
    let at = now();
    seed_one_price_alert(&home, &bot.id, None, 80.0, at - 60);
    let out = tick_at(&home, &storage, at);
    assert_eq!(out.sent, 1);
    let msgs = dm_messages(&storage, &bot.id);
    assert_eq!(msgs.len(), 1);
    // The no-old branch is unchanged: no arrow, no percent.
    assert_eq!(msgs[0], "Price alert: Solo item — now 80 USD", "text: {}", msgs[0]);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn restock_projects_to_one_message_and_never_resends() {
    let home = temp_home("restock-project");
    let storage = MemoryStorage::new();
    let bot = plain_bot(&storage);
    enable_global(&storage, 5);
    let at = now();
    seed_one_restock(&home, &bot.id, false, at - 60);

    let out = tick_at(&home, &storage, at);
    assert_eq!(out.sent, 1, "outcome: {out:?}");
    let msgs = dm_messages(&storage, &bot.id);
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0], "Back in stock: Solo gadget — now 45 USD", "text: {}", msgs[0]);
    let ledger = load_messages_at(&home);
    let entry = ledger
        .iter()
        .find(|m| m.kind == ProactiveKind::RestockAlert)
        .expect("restock entry ledgered");
    assert_eq!(entry.dedupe_key, "restock:restock_solo");
    assert_eq!(entry.source, "price_watch");
    assert!(entry.kind.counts_toward_cap());

    // Tick 2: the ledger's dedupe key owns the event — no resend.
    let out = tick_at(&home, &storage, at + 60);
    assert_eq!(out.sent, 0, "outcome: {out:?}");
    assert_eq!(dm_messages(&storage, &bot.id).len(), 1);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn seen_restock_is_not_projected() {
    let home = temp_home("restock-seen");
    let storage = MemoryStorage::new();
    let bot = plain_bot(&storage);
    enable_global(&storage, 5);
    let at = now();
    seed_one_restock(&home, &bot.id, true, at - 60);
    let out = tick_at(&home, &storage, at);
    assert_eq!(out.sent, 0, "outcome: {out:?}");
    assert!(dm_messages(&storage, &bot.id).is_empty());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn tick_defers_in_quiet_hours_but_park_waiting_sends() {
    let home = temp_home("quiet");
    let storage = MemoryStorage::new();
    let bot = plain_bot(&storage);
    enable_global(&storage, 5);
    let at = now();
    set_quiet_around(&home, &bot.id, at);
    seed_price_alerts(&home, &bot.id, 1, at - 60);
    seed_park(&home, &bot.id, "pq_1", at - 700, at + 7200);

    let out = tick_at(&home, &storage, at);
    assert_eq!(out.sent, 1, "only the park sends in quiet hours: {out:?}");
    assert_eq!(out.deferred, 1);
    let ledger = load_messages_at(&home);
    let deferred = ledger
        .iter()
        .find(|m| m.kind == ProactiveKind::PriceAlert)
        .expect("price entry deferred");
    assert_eq!(deferred.status, ProactiveStatus::Deferred);
    let config = runner_config_at(&home, &bot.id);
    assert_eq!(deferred.deliver_after, quiet_end_epoch(&config, at));
    assert!(deferred.deliver_after.unwrap() > at);
    // The deferred price text is NOT in the DM yet; the park is.
    let msgs = dm_messages(&storage, &bot.id);
    assert_eq!(msgs.len(), 1);
    assert!(msgs[0].contains("Waiting for you"), "text: {}", msgs[0]);

    // At quiet end the deferred alert delivers (still in projection).
    let end = deferred.deliver_after.unwrap();
    let out = tick_at(&home, &storage, end);
    assert_eq!(out.sent, 1, "deferred delivers at quiet end: {out:?}");
    assert_eq!(dm_messages(&storage, &bot.id).len(), 2);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn deferred_entry_counts_toward_cap() {
    let home = temp_home("deferred-cap");
    let storage = MemoryStorage::new();
    let bot = plain_bot(&storage);
    enable_global(&storage, 1);
    let at = now();
    set_quiet_around(&home, &bot.id, at);
    seed_price_alerts(&home, &bot.id, 2, at - 60);
    let out = tick_at(&home, &storage, at);
    // Cap 1: the first signal defers (spending the slot); the
    // second is also deferred by quiet — quiet deferral precedes
    // the cap check in the tick, so both ledger as Deferred, and
    // the cap assertion lives on the DELIVERY side: capped_count
    // includes Deferred entries.
    assert_eq!(out.deferred, 2, "{out:?}");
    let ledger = load_messages_at(&home);
    assert_eq!(capped_count_for_day(&ledger, &bot.id, at), 2);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn deferred_revalidation_drops_vanished_signal() {
    let home = temp_home("revalidate");
    let storage = MemoryStorage::new();
    let bot = plain_bot(&storage);
    enable_global(&storage, 5);
    let at = now();
    // A deferred run_stopped_park whose event no longer projects
    // (no shift report, no park): delivery time arrives → Dropped.
    let entry = ProactiveMessage {
        id: "pmsg_old".to_string(),
        bot_id: bot.id.clone(),
        kind: ProactiveKind::RunStoppedPark,
        dedupe_key: "run_park:run_gone".to_string(),
        session_id: format!("botmsg_{}", bot.id),
        text: "Run stopped: gone".to_string(),
        created_at: at - 3600,
        delivered_at: None,
        status: ProactiveStatus::Deferred,
        source: "shift_report".to_string(),
        deliver_after: Some(at - 10),
    };
    save_messages_at(&home, &[entry]).unwrap();
    let out = tick_at(&home, &storage, at);
    assert_eq!(out.dropped, 1, "{out:?}");
    assert_eq!(out.sent, 0);
    assert!(dm_messages(&storage, &bot.id).is_empty());
    let ledger = load_messages_at(&home);
    assert_eq!(ledger[0].status, ProactiveStatus::Dropped);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn routine_signal_owned_by_initiative_is_not_proactive() {
    let home = temp_home("cross-ini");
    let storage = MemoryStorage::new();
    let bot = plain_bot(&storage);
    enable_global(&storage, 5);
    let at = now();
    let job = CronJob {
        id: "job_1".to_string(),
        bot_id: bot.id.clone(),
        name: Some("Nightly".to_string()),
        prompt: "do the thing".to_string(),
        schedule: None,
        trigger: None,
        accept_mode: AcceptMode::Auto,
        enabled: true,
        paused: false,
        created_at: at - 86_400,
        last_run_at: Some(at - 120),
        next_run_at: 0,
        deliver_to: None,
        consecutive_failures: 2,
        disabled_reason: None,
        source_stuck: None,
        history: vec![CronOutcome {
            at: at - 120,
            status: CronOutcomeStatus::Error,
            duration_ms: 10,
            reply_excerpt: None,
            error: Some("boom".to_string()),
            delivery: None,
            trigger_source: None,
            ticket_id: None,
        }],
    };
    std::fs::write(
        home.join("crons.json"),
        json!({ "jobs": [job] }).to_string(),
    )
    .unwrap();

    // Without an Initiative suggestion, the routine failure IS a
    // proactive signal.
    let out = tick_at(&home, &storage, at);
    assert_eq!(out.sent, 1, "routine sends when unowned: {out:?}");

    // Fresh home: the same event already owned by an Initiative
    // suggestion (any status) → no proactive entry at all.
    let home2 = temp_home("cross-ini-owned");
    let storage2 = MemoryStorage::new();
    let bot2 = plain_bot(&storage2);
    enable_global(&storage2, 5);
    let mut job2 = CronJob {
        id: "job_1".to_string(),
        bot_id: bot2.id.clone(),
        name: Some("Nightly".to_string()),
        prompt: "do the thing".to_string(),
        schedule: None,
        trigger: None,
        accept_mode: AcceptMode::Auto,
        enabled: true,
        paused: false,
        created_at: at - 86_400,
        last_run_at: Some(at - 120),
        next_run_at: 0,
        deliver_to: None,
        consecutive_failures: 2,
        disabled_reason: None,
        source_stuck: None,
        history: vec![CronOutcome {
            at: at - 120,
            status: CronOutcomeStatus::Error,
            duration_ms: 10,
            reply_excerpt: None,
            error: Some("boom".to_string()),
            delivery: None,
            trigger_source: None,
            ticket_id: None,
        }],
    };
    job2.bot_id = bot2.id.clone();
    std::fs::write(
        home2.join("crons.json"),
        json!({ "jobs": [job2] }).to_string(),
    )
    .unwrap();
    let suggestion = Suggestion {
        id: "init_1".to_string(),
        bot_id: bot2.id.clone(),
        session_id: format!("botmsg_{}", bot2.id),
        kind: SuggestionKind::RoutineFailing,
        dedupe_key: format!("routine_failing:job_1:{}", at - 120),
        title: "t".to_string(),
        detail: "d".to_string(),
        prompt: "p".to_string(),
        created_at: at - 100,
        status: SuggestionStatus::Dismissed,
        decided_at: Some(at - 90),
    };
    std::fs::write(
        home2.join("initiative.json"),
        json!({ "suggestions": [suggestion], "surfaced": [] }).to_string(),
    )
    .unwrap();
    let out = tick_at(&home2, &storage2, at);
    assert_eq!(out.sent, 0, "initiative owns the event: {out:?}");
    assert!(load_messages_at(&home2).is_empty());
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&home2);
}

#[test]
fn disabled_bot_gets_nothing() {
    let home = temp_home("disabled");
    let storage = MemoryStorage::new();
    let bot = plain_bot(&storage);
    // Global stays OFF (default) and the bot is plain → nothing.
    let at = now();
    seed_shift_report(&home, shift_report(&bot.id, "run_1", "done", at - 60, Vec::new()));
    let out = tick_at(&home, &storage, at);
    assert_eq!(out, TickOutcome::default());
    assert!(load_messages_at(&home).is_empty());
    let _ = std::fs::remove_dir_all(&home);
}

// ---------------------------------------------------------------------------
// Bot notes
// ---------------------------------------------------------------------------

#[test]
fn bot_note_dm_session_is_guidance_error() {
    let home = temp_home("note-dm");
    let (storage, bot) = storage_with_bot();
    let err = send_bot_note_at(
        &home,
        &storage,
        &bot,
        &format!("botmsg_{}", bot.id),
        "hello owner",
        now(),
    )
    .unwrap_err();
    assert!(err.contains("just reply normally"), "err: {err}");
    assert!(load_messages_at(&home).is_empty());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn bot_note_disabled_is_error() {
    let home = temp_home("note-off");
    let storage = MemoryStorage::new();
    let bot = plain_bot(&storage);
    let err = send_bot_note_at(&home, &storage, &bot, "cron_job_1", "milestone", now())
        .unwrap_err();
    assert!(err.contains("turned proactive messages off"), "err: {err}");
    assert!(load_messages_at(&home).is_empty());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn bot_note_shield_hit_is_error_without_ledger() {
    let home = temp_home("note-shield");
    let secret = "sk-test-secret-value-1234567890";
    std::fs::write(home.join(".api_token"), format!("{secret}\n")).unwrap();
    let shield = SecretShield::build_from_home(&home);
    assert!(!shield.scan(&format!("key {secret}")).is_empty());
    let (storage, bot) = storage_with_bot();
    let err = send_bot_note_with_shield_at(
        &home,
        &storage,
        &bot,
        "cron_job_1",
        &format!("found key {secret} in the log"),
        now(),
        &shield,
    )
    .unwrap_err();
    assert!(err.contains("sensitive data"), "err: {err}");
    assert!(
        load_messages_at(&home).is_empty(),
        "a shield-blocked note is never ledgered"
    );
    assert!(dm_messages(&storage, &bot.id).is_empty());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn bot_note_sends_and_defers_in_quiet() {
    let home = temp_home("note-send");
    let (storage, bot) = storage_with_bot();
    let at = now();
    let out = send_bot_note_at(&home, &storage, &bot, "cron_job_1", "Milestone reached", at)
        .unwrap();
    assert_eq!(out, NoteOutcome::Sent);
    assert_eq!(dm_messages(&storage, &bot.id), vec!["Milestone reached".to_string()]);
    let ledger = load_messages_at(&home);
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger[0].kind, ProactiveKind::BotNote);
    assert_eq!(ledger[0].status, ProactiveStatus::Sent);

    // Quiet hours: the note defers instead of landing.
    let home2 = temp_home("note-quiet");
    let (storage2, bot2) = storage_with_bot();
    set_quiet_around(&home2, &bot2.id, at);
    let out = send_bot_note_at(&home2, &storage2, &bot2, "cron_job_1", "Quiet milestone", at)
        .unwrap();
    assert_eq!(out, NoteOutcome::Deferred);
    assert!(dm_messages(&storage2, &bot2.id).is_empty());
    let ledger = load_messages_at(&home2);
    assert_eq!(ledger[0].status, ProactiveStatus::Deferred);
    assert!(ledger[0].deliver_after.unwrap() > at);
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&home2);
}

#[test]
fn bot_note_cap_is_error() {
    let home = temp_home("note-cap");
    let storage = MemoryStorage::new();
    let bot = plain_bot(&storage);
    enable_global(&storage, 1);
    let bot = storage.get_bot(&bot.id).unwrap();
    let at = now();
    send_bot_note_at(&home, &storage, &bot, "cron_job_1", "first", at).unwrap();
    let err = send_bot_note_at(&home, &storage, &bot, "cron_job_1", "second", at).unwrap_err();
    assert!(err.contains("cap"), "err: {err}");
    assert_eq!(load_messages_at(&home).len(), 1);
    let _ = std::fs::remove_dir_all(&home);
}

// -- source-stuck pause report (Q19) ------------------------------------------

#[test]
fn stuck_source_pause_reports_exactly_once_with_reason() {
    let home = temp_home("stuck-report");
    let storage = MemoryStorage::new();
    let bot = plain_bot(&storage);
    enable_global(&storage, 5);
    let at = now();
    let job = CronJob {
        id: "job_stuck".to_string(),
        bot_id: bot.id.clone(),
        name: Some("Price watch".to_string()),
        prompt: "watch the price page".to_string(),
        schedule: None,
        trigger: Some(crate::tools::cron::CronTrigger::WebChange {
            url: "https://shop.example/prices".to_string(),
            only_main_content: true,
        }),
        accept_mode: AcceptMode::Auto,
        enabled: true,
        paused: true,
        created_at: at - 86_400,
        last_run_at: None,
        next_run_at: 0,
        deliver_to: None,
        consecutive_failures: 0,
        disabled_reason: None,
        source_stuck: Some(crate::tools::cron::SourceStuck {
            source: "web_change".to_string(),
            label: "https://shop.example/prices".to_string(),
            since: at - 3700,
            paused_at: at - 60,
            checks: 5,
            last_error: "fetch refused with status 403 (possible bot wall)".to_string(),
        }),
        history: Vec::new(),
    };
    std::fs::write(
        home.join("crons.json"),
        json!({ "jobs": [job] }).to_string(),
    )
    .unwrap();

    let out = tick_at(&home, &storage, at);
    assert_eq!(out.sent, 1, "the pause is reported once: {out:?}");
    let msgs = load_messages_at(&home);
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].kind, ProactiveKind::RoutineSourceStuck);
    assert_eq!(
        msgs[0].dedupe_key,
        format!("routine_stuck:job_stuck:{}", at - 60)
    );
    // The report names the routine, the source, and the last
    // error — the three facts the owner needs.
    assert!(msgs[0].text.contains("Price watch"), "text: {}", msgs[0].text);
    assert!(
        msgs[0].text.contains("https://shop.example/prices"),
        "text: {}",
        msgs[0].text
    );
    assert!(msgs[0].text.contains("403"), "text: {}", msgs[0].text);

    // A later tick does not repeat it (ledger dedupe on the
    // pause event, not on the job).
    let out = tick_at(&home, &storage, at + 600);
    assert_eq!(out.sent, 0, "no repeat report: {out:?}");
    assert_eq!(load_messages_at(&home).len(), 1);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn stuck_source_pause_older_than_freshness_window_is_not_reported() {
    let home = temp_home("stuck-stale");
    let storage = MemoryStorage::new();
    let bot = plain_bot(&storage);
    enable_global(&storage, 5);
    let at = now();
    let job = CronJob {
        id: "job_stale".to_string(),
        bot_id: bot.id.clone(),
        name: Some("Old watch".to_string()),
        prompt: "watch".to_string(),
        schedule: None,
        trigger: Some(crate::tools::cron::CronTrigger::WebChange {
            url: "https://shop.example/old".to_string(),
            only_main_content: true,
        }),
        accept_mode: AcceptMode::Auto,
        enabled: true,
        paused: true,
        created_at: at - 900_000,
        last_run_at: None,
        next_run_at: 0,
        deliver_to: None,
        consecutive_failures: 0,
        disabled_reason: None,
        source_stuck: Some(crate::tools::cron::SourceStuck {
            source: "web_change".to_string(),
            label: "https://shop.example/old".to_string(),
            since: at - 900_000,
            paused_at: at - 8 * 86_400,
            checks: 6,
            last_error: "connection refused".to_string(),
        }),
        history: Vec::new(),
    };
    std::fs::write(
        home.join("crons.json"),
        json!({ "jobs": [job] }).to_string(),
    )
    .unwrap();
    let out = tick_at(&home, &storage, at);
    assert_eq!(out.sent, 0, "a week-old pause is not news: {out:?}");
    assert!(load_messages_at(&home).is_empty());
    let _ = std::fs::remove_dir_all(&home);
}
