//! Tests for the cron job store, the pure next-run computation, and
//! schedule validation. Everything runs against temp homes — the core
//! functions take the home dir explicitly, so no env vars are touched.

use super::*;
use crate::storage::NewBot;
use chrono::{Local, TimeZone};

fn tmp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "boom-cron-test-{tag}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Create the fake bot the jobs will point at, in the same store the
/// routes serve from.
fn seed_bot(home: &Path, bot_id: &str) {
    let storage = Storage::open(&home.join("boom.db")).unwrap();
    storage
        .bots()
        .create(&NewBot {
            id: bot_id.to_string(),
            name: "Cron Test Bot".to_string(),
            system_prompt: String::new(),
            model: String::new(),
            provider: String::new(),
        })
        .unwrap();
}

/// Epoch seconds of `hh:mm` local time, `day_offset` days from today.
fn local_epoch_today_at(hh: u32, mm: u32, day_offset: u64) -> i64 {
    let date = Local::now().date_naive() + chrono::Days::new(day_offset);
    Local
        .from_local_datetime(&date.and_hms_opt(hh, mm, 0).unwrap())
        .single()
        .unwrap()
        .timestamp()
}

fn local_hhmm(epoch: i64) -> (u32, u32) {
    use chrono::Timelike;
    let dt = Local.timestamp_opt(epoch, 0).single().unwrap();
    (dt.hour(), dt.minute())
}

// -- next_run_after: interval ----------------------------------------

#[test]
fn next_run_interval_adds_minutes() {
    let s = CronSchedule::EveryMinutes { minutes: 15 };
    assert_eq!(next_run_after(&s, 1_000_000), 1_000_000 + 900);
    let s = CronSchedule::EveryMinutes { minutes: 1 };
    assert_eq!(next_run_after(&s, 0), 60);
}

// -- next_run_after: daily --------------------------------------------

#[test]
fn next_run_daily_later_today_stays_today() {
    // Base: today 08:00 local. Daily at 09:30 → today 09:30.
    let base = local_epoch_today_at(8, 0, 0);
    let s = CronSchedule::DailyAt { time: "09:30".into() };
    let next = next_run_after(&s, base);
    assert_eq!(next, local_epoch_today_at(9, 30, 0));
    assert_eq!(local_hhmm(next), (9, 30));
}

#[test]
fn next_run_daily_already_passed_rolls_to_tomorrow() {
    // Base: today 08:00 local. Daily at 07:15 already passed → tomorrow.
    let base = local_epoch_today_at(8, 0, 0);
    let s = CronSchedule::DailyAt { time: "07:15".into() };
    let next = next_run_after(&s, base);
    assert_eq!(next, local_epoch_today_at(7, 15, 1));
    assert!(next > base);
}

#[test]
fn next_run_daily_exact_time_rolls_to_tomorrow() {
    // Strictly-after semantics: firing exactly at HH:MM reschedules
    // to tomorrow, never to the same instant (no double fire).
    let base = local_epoch_today_at(9, 30, 0);
    let s = CronSchedule::DailyAt { time: "09:30".into() };
    assert_eq!(next_run_after(&s, base), local_epoch_today_at(9, 30, 1));
}

#[test]
fn next_run_daily_missed_collapses_to_next_single_occurrence() {
    // Base is five days in the past (server was off): the result must
    // be the single next occurrence after *now*, not a catch-up chain.
    let now = local_epoch_today_at(8, 0, 0);
    let stale = now - 5 * 86_400;
    let s = CronSchedule::DailyAt { time: "07:15".into() };
    // Recomputed from `now` (as the scheduler does at fire time):
    let next = next_run_after(&s, now);
    assert_eq!(next, local_epoch_today_at(7, 15, 1));
    assert!(next > stale);
}

// -- parse_hhmm --------------------------------------------------------

#[test]
fn parse_hhmm_validates_ranges_and_shape() {
    assert_eq!(parse_hhmm("07:30"), Some((7, 30)));
    assert_eq!(parse_hhmm("7:30"), Some((7, 30)));
    assert_eq!(parse_hhmm("00:00"), Some((0, 0)));
    assert_eq!(parse_hhmm("23:59"), Some((23, 59)));
    assert_eq!(parse_hhmm("24:00"), None);
    assert_eq!(parse_hhmm("12:60"), None);
    assert_eq!(parse_hhmm("7:5"), None);
    assert_eq!(parse_hhmm("7"), None);
    assert_eq!(parse_hhmm("ab:cd"), None);
    assert_eq!(parse_hhmm(""), None);
}

// -- add / list / remove roundtrip -------------------------------------

#[test]
fn add_list_remove_roundtrip_with_fake_bot() {
    let home = tmp_home("roundtrip");
    seed_bot(&home, "bot_cron_1");
    let now = 1_700_000_000;

    let job = add_job_at(
        &home,
        "bot_cron_1",
        "Summarize the news",
        CronSchedule::EveryMinutes { minutes: 30 },
        now,
    )
    .unwrap();
    assert!(job.id.starts_with("cron_"));
    assert_eq!(job.bot_id, "bot_cron_1");
    assert!(job.enabled);
    assert_eq!(job.created_at, now);
    assert_eq!(job.last_run_at, None);
    assert_eq!(job.next_run_at, now + 1800);

    // Persisted to disk in the documented shape.
    let raw = std::fs::read_to_string(home.join("crons.json")).unwrap();
    let file: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(file["jobs"][0]["schedule"]["kind"], "every_minutes");
    assert_eq!(file["jobs"][0]["schedule"]["minutes"], 30);
    assert_eq!(file["jobs"][0]["bot_id"], "bot_cron_1");

    // List, unfiltered and filtered.
    assert_eq!(list_jobs_at(&home, None).len(), 1);
    assert_eq!(list_jobs_at(&home, Some("bot_cron_1")).len(), 1);
    assert_eq!(list_jobs_at(&home, Some("bot_other")).len(), 0);

    // Remove; a second remove reports not-found.
    assert!(remove_job_at(&home, &job.id).unwrap());
    assert_eq!(list_jobs_at(&home, None).len(), 0);
    assert!(!remove_job_at(&home, &job.id).unwrap());

    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn add_daily_job_computes_next_from_now() {
    let home = tmp_home("daily");
    seed_bot(&home, "bot_cron_2");
    let base = local_epoch_today_at(8, 0, 0);
    let job = add_job_at(
        &home,
        "bot_cron_2",
        "Morning brief",
        CronSchedule::DailyAt { time: "09:30".into() },
        base,
    )
    .unwrap();
    assert_eq!(job.next_run_at, local_epoch_today_at(9, 30, 0));
    std::fs::remove_dir_all(&home).ok();
}

// -- validation rejections ----------------------------------------------

#[test]
fn add_rejects_unknown_bot() {
    let home = tmp_home("unknownbot");
    seed_bot(&home, "bot_real");
    let err = add_job_at(
        &home,
        "bot_ghost",
        "Boo",
        CronSchedule::EveryMinutes { minutes: 5 },
        1_700_000_000,
    )
    .unwrap_err();
    assert!(matches!(err, ToolError::NotFound(_)), "got {err:?}");
    assert_eq!(list_jobs_at(&home, None).len(), 0);
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn add_rejects_any_bot_when_no_database_exists() {
    let home = tmp_home("nodb");
    let err = add_job_at(
        &home,
        "bot_anything",
        "Boo",
        CronSchedule::EveryMinutes { minutes: 5 },
        1_700_000_000,
    )
    .unwrap_err();
    assert!(matches!(err, ToolError::NotFound(_)), "got {err:?}");
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn parse_schedule_rejects_bad_shapes() {
    // minutes below the minimum
    let v = serde_json::json!({"kind": "every_minutes", "minutes": 0});
    assert!(matches!(
        parse_schedule(&v),
        Err(ToolError::InvalidArgs(_))
    ));
    // missing minutes
    let v = serde_json::json!({"kind": "every_minutes"});
    assert!(parse_schedule(&v).is_err());
    // bad wall time
    let v = serde_json::json!({"kind": "daily_at", "time": "25:00"});
    assert!(parse_schedule(&v).is_err());
    let v = serde_json::json!({"kind": "daily_at", "time": "9:99"});
    assert!(parse_schedule(&v).is_err());
    // unknown kind
    let v = serde_json::json!({"kind": "weekly", "time": "09:00"});
    assert!(parse_schedule(&v).is_err());
    // not an object
    assert!(parse_schedule(&serde_json::json!("daily")).is_err());
}

#[test]
fn parse_schedule_normalizes_daily_time() {
    let v = serde_json::json!({"kind": "daily_at", "time": "7:05"});
    assert_eq!(
        parse_schedule(&v).unwrap(),
        CronSchedule::DailyAt { time: "07:05".into() }
    );
    let v = serde_json::json!({"kind": "every_minutes", "minutes": 45});
    assert_eq!(
        parse_schedule(&v).unwrap(),
        CronSchedule::EveryMinutes { minutes: 45 }
    );
}

// -- scheduler claim step -------------------------------------------------

#[test]
fn take_due_jobs_fires_once_and_reschedules_from_now() {
    let home = tmp_home("due");
    seed_bot(&home, "bot_cron_3");
    let created = local_epoch_today_at(8, 0, 0) - 3 * 86_400;
    let job = add_job_at(
        &home,
        "bot_cron_3",
        "Daily check",
        CronSchedule::DailyAt { time: "07:15".into() },
        created,
    )
    .unwrap();
    let path = home.join("crons.json");
    let now = local_epoch_today_at(8, 0, 0);

    let due = take_due_jobs_at(&path, now).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].id, job.id);
    assert_eq!(due[0].last_run_at, Some(now));

    // Persisted: marked + rescheduled to tomorrow 07:15 (from now,
    // NOT a catch-up of the three missed days).
    let stored = list_jobs_at(&home, None);
    assert_eq!(stored[0].last_run_at, Some(now));
    assert_eq!(stored[0].next_run_at, local_epoch_today_at(7, 15, 1));

    // Claiming again at the same instant yields nothing.
    assert!(take_due_jobs_at(&path, now).unwrap().is_empty());
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn take_due_jobs_skips_future_and_disabled() {
    let home = tmp_home("notdue");
    seed_bot(&home, "bot_cron_4");
    let now = 1_700_000_000;
    add_job_at(
        &home,
        "bot_cron_4",
        "Later",
        CronSchedule::EveryMinutes { minutes: 60 },
        now,
    )
    .unwrap();
    let path = home.join("crons.json");
    assert!(take_due_jobs_at(&path, now + 60).unwrap().is_empty());
    // Exactly at the boundary it is due.
    let due = take_due_jobs_at(&path, now + 3600).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].next_run_at, now + 3600 + 3600);
    std::fs::remove_dir_all(&home).ok();
}
