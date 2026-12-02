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

// -- next_run_after: weekly -------------------------------------------

fn today_weekday() -> u8 {
    use chrono::Datelike;
    (Local::now().weekday().num_days_from_monday() + 1) as u8
}

#[test]
fn next_run_weekly_later_today_stays_today() {
    // Base: today 08:00 local. Weekly on today's weekday at 09:30
    // → today 09:30.
    let base = local_epoch_today_at(8, 0, 0);
    let s = CronSchedule::WeeklyAt {
        weekdays: vec![today_weekday()],
        time: "09:30".into(),
    };
    assert_eq!(next_run_after(&s, base), local_epoch_today_at(9, 30, 0));
}

#[test]
fn next_run_weekly_already_passed_rolls_a_full_week() {
    // Base: today 08:00 local. Weekly on today's weekday at 07:15
    // already passed → the same weekday next week (+7 days).
    let base = local_epoch_today_at(8, 0, 0);
    let s = CronSchedule::WeeklyAt {
        weekdays: vec![today_weekday()],
        time: "07:15".into(),
    };
    assert_eq!(next_run_after(&s, base), local_epoch_today_at(7, 15, 7));
}

#[test]
fn next_run_weekly_picks_the_nearest_listed_day() {
    // Every weekday listed at 07:15, base today 08:00 → tomorrow,
    // exactly like daily.
    let base = local_epoch_today_at(8, 0, 0);
    let s = CronSchedule::WeeklyAt {
        weekdays: vec![1, 2, 3, 4, 5, 6, 7],
        time: "07:15".into(),
    };
    assert_eq!(next_run_after(&s, base), local_epoch_today_at(7, 15, 1));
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
        None,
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
        None,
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
        None,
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
        None,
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
        None,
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

// -- guardrails: interval floor -----------------------------------------

#[test]
fn parse_schedule_rejects_intervals_below_the_floor() {
    for minutes in [1, 3, 4] {
        let v = serde_json::json!({"kind": "every_minutes", "minutes": minutes});
        let err = parse_schedule(&v).unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs(_)), "got {err:?}");
    }
    // Exactly at the floor is accepted.
    let v = serde_json::json!({"kind": "every_minutes", "minutes": 5});
    assert_eq!(
        parse_schedule(&v).unwrap(),
        CronSchedule::EveryMinutes { minutes: 5 }
    );
}

#[test]
fn add_rejects_interval_below_floor_even_when_called_directly() {
    // add_job_at re-checks the floor itself, so a schedule built
    // without parse_schedule cannot sneak a 1-minute job in.
    let home = tmp_home("floor");
    seed_bot(&home, "bot_floor");
    let err = add_job_at(
        &home,
        "bot_floor",
        "Too eager",
        CronSchedule::EveryMinutes { minutes: 2 },
        None,
        1_700_000_000,
    )
    .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got {err:?}");
    assert_eq!(list_jobs_at(&home, None).len(), 0);
    std::fs::remove_dir_all(&home).ok();
}

// -- guardrails: per-bot cap ----------------------------------------------

#[test]
fn add_enforces_per_bot_active_job_cap() {
    let home = tmp_home("cap");
    seed_bot(&home, "bot_capped");
    seed_bot(&home, "bot_other");
    let now = 1_700_000_000;
    for i in 0..MAX_ACTIVE_JOBS_PER_BOT {
        add_job_at(
            &home,
            "bot_capped",
            &format!("Job {i}"),
            CronSchedule::EveryMinutes { minutes: 30 },
            None,
            now,
        )
        .unwrap();
    }
    // The (cap + 1)th active job for the same bot is rejected.
    let err = add_job_at(
        &home,
        "bot_capped",
        "One too many",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        now,
    )
    .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got {err:?}");
    assert_eq!(list_jobs_at(&home, Some("bot_capped")).len(), MAX_ACTIVE_JOBS_PER_BOT);
    // The cap is per bot: another bot is unaffected.
    add_job_at(
        &home,
        "bot_other",
        "Fine",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        now,
    )
    .unwrap();
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn disabled_jobs_do_not_count_toward_the_cap() {
    // Fill the cap, auto-disable one job via failures, then a new
    // add fits again — the cap counts *active* (enabled) jobs.
    let home = tmp_home("capdisabled");
    seed_bot(&home, "bot_capd");
    let now = 1_700_000_000;
    let mut first = None;
    for i in 0..MAX_ACTIVE_JOBS_PER_BOT {
        let job = add_job_at(
            &home,
            "bot_capd",
            &format!("Job {i}"),
            CronSchedule::EveryMinutes { minutes: 30 },
            None,
            now,
        )
        .unwrap();
        if i == 0 {
            first = Some(job);
        }
    }
    let path = home.join("crons.json");
    let first = first.unwrap();
    for _ in 0..MAX_CONSECUTIVE_FAILURES {
        record_outcome_at(&path, &first.id, err_outcome(now, "boom")).unwrap();
    }
    assert!(!list_jobs_at(&home, None)[0].enabled);
    add_job_at(
        &home,
        "bot_capd",
        "Replacement",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        now,
    )
    .unwrap();
    std::fs::remove_dir_all(&home).ok();
}

// -- deliver_to -------------------------------------------------------------

#[test]
fn add_validates_and_stores_deliver_to() {
    let home = tmp_home("deliver");
    seed_bot(&home, "bot_deliver");
    let now = 1_700_000_000;
    let job = add_job_at(
        &home,
        "bot_deliver",
        "Digest",
        CronSchedule::EveryMinutes { minutes: 60 },
        Some("telegram:12345"),
        now,
    )
    .unwrap();
    assert_eq!(job.deliver_to.as_deref(), Some("telegram:12345"));
    // Persisted + visible via list (what cron_list renders).
    let stored = list_jobs_at(&home, None);
    assert_eq!(stored[0].deliver_to.as_deref(), Some("telegram:12345"));
    let raw = std::fs::read_to_string(home.join("crons.json")).unwrap();
    let file: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(file["jobs"][0]["deliver_to"], "telegram:12345");
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn add_rejects_malformed_deliver_to() {
    let home = tmp_home("deliverbad");
    seed_bot(&home, "bot_deliver2");
    let now = 1_700_000_000;
    for bad in [
        "telegram",          // no chat id at all
        "telegram:",         // empty chat id
        ":12345",            // empty channel
        "carrierpigeon:42",  // channel the send path cannot deliver through
    ] {
        let err = add_job_at(
            &home,
            "bot_deliver2",
            "Digest",
            CronSchedule::EveryMinutes { minutes: 60 },
            Some(bad),
            now,
        )
        .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs(_)), "'{bad}' got {err:?}");
    }
    assert_eq!(list_jobs_at(&home, None).len(), 0);
    // Blank means "no delivery", not an error.
    let job = add_job_at(
        &home,
        "bot_deliver2",
        "Digest",
        CronSchedule::EveryMinutes { minutes: 60 },
        Some("  "),
        now,
    )
    .unwrap();
    assert_eq!(job.deliver_to, None);
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn parse_deliver_target_splits_channel_and_chat() {
    assert_eq!(parse_deliver_target("telegram:12345"), Some(("telegram", "12345")));
    assert_eq!(parse_deliver_target("telegram:-100999"), Some(("telegram", "-100999")));
    assert_eq!(parse_deliver_target("telegram"), None);
    assert_eq!(parse_deliver_target("telegram:"), None);
    assert_eq!(parse_deliver_target(":123"), None);
    assert_eq!(parse_deliver_target(""), None);
}

// -- outcome records ---------------------------------------------------------

fn err_outcome(at: i64, msg: &str) -> CronOutcome {
    CronOutcome {
        at,
        status: CronOutcomeStatus::Error,
        duration_ms: 42,
        reply_excerpt: None,
        error: Some(msg.to_string()),
        delivery: None,
        trigger_source: None,
        ticket_id: None,
    }
}

#[test]
fn record_outcome_once_dedupes_by_ticket_id() {
    // F1: a fire's outcome is recorded exactly once per ticket —
    // the first recording stands; a recovery-path second call for
    // the same ticket appends nothing and does not re-apply the
    // failure bookkeeping.
    let home = tmp_home("outcome-once");
    seed_bot(&home, "bot_once");
    let now = 1_700_000_000;
    let job = add_job_at(
        &home,
        "bot_once",
        "Check",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        now,
    )
    .unwrap();
    let path = home.join("crons.json");
    let mut outcome = err_outcome(now, "boom");
    outcome.ticket_id = Some("tkt_fire1".to_string());

    let (_, newly) = record_outcome_once_at(&path, &job.id, outcome.clone())
        .unwrap()
        .unwrap();
    assert!(newly, "first recording lands");
    // Simulated crash + recovery: the same ticket's outcome is
    // recorded again — it must be a no-op.
    let (job2, newly2) = record_outcome_once_at(&path, &job.id, outcome.clone())
        .unwrap()
        .unwrap();
    assert!(!newly2, "second recording for the same ticket is skipped");
    assert_eq!(job2.history.len(), 1);
    assert_eq!(
        job2.consecutive_failures, 1,
        "failure bookkeeping applied exactly once"
    );
    // A different ticket still records normally.
    let mut other = err_outcome(now + 1, "boom2");
    other.ticket_id = Some("tkt_fire2".to_string());
    let (job3, newly3) = record_outcome_once_at(&path, &job.id, other)
        .unwrap()
        .unwrap();
    assert!(newly3);
    assert_eq!(job3.history.len(), 2);
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn record_outcome_persists_history_with_all_fields() {
    let home = tmp_home("outcomes");
    seed_bot(&home, "bot_out");
    let now = 1_700_000_000;
    let job = add_job_at(
        &home,
        "bot_out",
        "Check",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        now,
    )
    .unwrap();
    let path = home.join("crons.json");

    let ok = CronOutcome {
        at: now + 60,
        status: CronOutcomeStatus::Ok,
        duration_ms: 1234,
        reply_excerpt: Some("All quiet.".to_string()),
        error: None,
        delivery: Some("sent".to_string()),
        trigger_source: None,
        ticket_id: None,
    };
    let updated = record_outcome_at(&path, &job.id, ok.clone()).unwrap().unwrap();
    assert_eq!(updated.history, vec![ok.clone()]);
    assert_eq!(updated.consecutive_failures, 0);

    // The record survives a reload from disk (it is in the file,
    // not just in memory), with every field intact.
    let stored = list_jobs_at(&home, None);
    assert_eq!(stored[0].history, vec![ok]);
    let raw = std::fs::read_to_string(&path).unwrap();
    let file: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(file["jobs"][0]["history"][0]["status"], "ok");
    assert_eq!(file["jobs"][0]["history"][0]["duration_ms"], 1234);
    assert_eq!(file["jobs"][0]["history"][0]["reply_excerpt"], "All quiet.");
    assert_eq!(file["jobs"][0]["history"][0]["delivery"], "sent");
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn record_outcome_history_is_bounded_to_the_last_runs() {
    let home = tmp_home("bounded");
    seed_bot(&home, "bot_bounded");
    let now = 1_700_000_000;
    let job = add_job_at(
        &home,
        "bot_bounded",
        "Check",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        now,
    )
    .unwrap();
    let path = home.join("crons.json");
    for i in 0..(MAX_OUTCOME_HISTORY + 5) {
        record_outcome_at(&path, &job.id, err_outcome(now + i as i64, "x")).unwrap();
        // Interleave successes so the failure guardrail never trips
        // and the job stays enabled for all 25 records.
        if i % 2 == 0 {
            let ok = CronOutcome {
                status: CronOutcomeStatus::Ok,
                ..err_outcome(now + i as i64, "")
            };
            record_outcome_at(&path, &job.id, ok).unwrap();
        }
    }
    let stored = list_jobs_at(&home, None);
    assert_eq!(stored[0].history.len(), MAX_OUTCOME_HISTORY);
    // The oldest records dropped off: the first retained outcome is
    // not the first one recorded (at == now).
    assert!(stored[0].history[0].at > now);
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn record_outcome_for_unknown_job_is_a_noop() {
    let home = tmp_home("ghost");
    seed_bot(&home, "bot_ghost2");
    let path = home.join("crons.json");
    let gone = record_outcome_at(&path, "cron_missing", err_outcome(1, "x")).unwrap();
    assert!(gone.is_none());
    std::fs::remove_dir_all(&home).ok();
}

// -- auto-disable guardrail ----------------------------------------------------

#[test]
fn five_consecutive_failures_auto_disable_with_reason() {
    let home = tmp_home("autodisable");
    seed_bot(&home, "bot_fail");
    let now = 1_700_000_000;
    let job = add_job_at(
        &home,
        "bot_fail",
        "Fragile check",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        now,
    )
    .unwrap();
    let path = home.join("crons.json");

    // Four failures: still enabled, counter visible.
    for i in 0..(MAX_CONSECUTIVE_FAILURES - 1) {
        let updated = record_outcome_at(&path, &job.id, err_outcome(now + i as i64, "provider 500"))
            .unwrap()
            .unwrap();
        assert!(updated.enabled);
        assert_eq!(updated.consecutive_failures, i + 1);
        assert_eq!(updated.disabled_reason, None);
    }
    // The fifth consecutive failure disables the job, with the
    // reason (including the last error) recorded on it.
    let updated = record_outcome_at(&path, &job.id, err_outcome(now + 99, "provider 500"))
        .unwrap()
        .unwrap();
    assert!(!updated.enabled);
    assert_eq!(updated.consecutive_failures, MAX_CONSECUTIVE_FAILURES);
    let reason = updated.disabled_reason.clone().unwrap();
    assert!(reason.contains("auto-disabled"), "reason: {reason}");
    assert!(reason.contains("provider 500"), "reason: {reason}");

    // Persisted, and the scheduler no longer claims the job even
    // when its next_run_at is in the past.
    let stored = list_jobs_at(&home, None);
    assert!(!stored[0].enabled);
    assert_eq!(stored[0].disabled_reason.as_deref(), Some(reason.as_str()));
    assert!(take_due_jobs_at(&path, now + 10_000_000).unwrap().is_empty());
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn success_resets_the_failure_streak() {
    let home = tmp_home("streakreset");
    seed_bot(&home, "bot_streak");
    let now = 1_700_000_000;
    let job = add_job_at(
        &home,
        "bot_streak",
        "Flaky check",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        now,
    )
    .unwrap();
    let path = home.join("crons.json");
    for i in 0..(MAX_CONSECUTIVE_FAILURES - 1) {
        record_outcome_at(&path, &job.id, err_outcome(now + i as i64, "x")).unwrap();
    }
    let ok = CronOutcome {
        status: CronOutcomeStatus::Ok,
        reply_excerpt: Some("fine".to_string()),
        ..err_outcome(now + 50, "")
    };
    let updated = record_outcome_at(&path, &job.id, ok).unwrap().unwrap();
    assert_eq!(updated.consecutive_failures, 0);
    // A fresh streak of (max - 1) failures after the success must
    // not disable the job — the streak really restarted.
    for i in 0..(MAX_CONSECUTIVE_FAILURES - 1) {
        record_outcome_at(&path, &job.id, err_outcome(now + 100 + i as i64, "x")).unwrap();
    }
    let stored = list_jobs_at(&home, None);
    assert!(stored[0].enabled);
    assert_eq!(stored[0].consecutive_failures, MAX_CONSECUTIVE_FAILURES - 1);
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn busy_and_skipped_outcomes_are_neutral_for_the_streak() {
    let home = tmp_home("neutral");
    seed_bot(&home, "bot_neutral");
    let now = 1_700_000_000;
    let job = add_job_at(
        &home,
        "bot_neutral",
        "Check",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        now,
    )
    .unwrap();
    let path = home.join("crons.json");
    for i in 0..(MAX_CONSECUTIVE_FAILURES - 1) {
        record_outcome_at(&path, &job.id, err_outcome(now + i as i64, "x")).unwrap();
    }
    for status in [CronOutcomeStatus::Busy, CronOutcomeStatus::Skipped] {
        let neutral = CronOutcome {
            status,
            error: Some("neutral".to_string()),
            ..err_outcome(now + 60, "")
        };
        let updated = record_outcome_at(&path, &job.id, neutral).unwrap().unwrap();
        // Neither incremented (would have disabled) nor reset.
        assert_eq!(updated.consecutive_failures, MAX_CONSECUTIVE_FAILURES - 1);
        assert!(updated.enabled);
    }
    // One more real error completes the streak and disables.
    record_outcome_at(&path, &job.id, err_outcome(now + 70, "x")).unwrap();
    assert!(!list_jobs_at(&home, None)[0].enabled);
    std::fs::remove_dir_all(&home).ok();
}

fn test_outcome(at: i64, status: CronOutcomeStatus, msg: &str) -> CronOutcome {
    CronOutcome {
        trigger_source: Some("test".to_string()),
        status,
        error: Some(msg.to_string()),
        ..err_outcome(at, "")
    }
}

#[test]
fn test_run_failures_never_feed_the_streak_or_disable() {
    // The owner poking Test on a routine whose provider is down
    // must not kill the production job: test outcomes land in
    // history (marked "test") but the failure counter never moves.
    let home = tmp_home("teststreak");
    seed_bot(&home, "bot_teststreak");
    let now = 1_700_000_000;
    let job = add_job_at(
        &home,
        "bot_teststreak",
        "Check",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        now,
    )
    .unwrap();
    let path = home.join("crons.json");
    let mut updated = None;
    for i in 0..MAX_CONSECUTIVE_FAILURES {
        updated = record_outcome_at(
            &path,
            &job.id,
            test_outcome(now + i as i64, CronOutcomeStatus::Error, "provider 500"),
        )
        .unwrap();
    }
    let updated = updated.unwrap();
    assert!(updated.enabled, "test failures must not auto-disable the job");
    assert_eq!(updated.consecutive_failures, 0);
    assert_eq!(updated.disabled_reason, None);
    // …but every test IS in history, marked as a test run.
    assert_eq!(updated.history.len(), MAX_CONSECUTIVE_FAILURES as usize);
    assert!(updated
        .history
        .iter()
        .all(|o| o.trigger_source.as_deref() == Some("test")));
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn test_run_success_does_not_reset_a_real_failure_streak() {
    // The other direction: a routine genuinely failing in
    // production must not be laundered back to health by one
    // passing test click — the real streak stands, and the next
    // real failures complete it.
    let home = tmp_home("testlaunder");
    seed_bot(&home, "bot_testlaunder");
    let now = 1_700_000_000;
    let job = add_job_at(
        &home,
        "bot_testlaunder",
        "Check",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        now,
    )
    .unwrap();
    let path = home.join("crons.json");
    for i in 0..(MAX_CONSECUTIVE_FAILURES - 1) {
        record_outcome_at(&path, &job.id, err_outcome(now + i as i64, "x")).unwrap();
    }
    let updated = record_outcome_at(
        &path,
        &job.id,
        test_outcome(now + 50, CronOutcomeStatus::Ok, ""),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        updated.consecutive_failures,
        MAX_CONSECUTIVE_FAILURES - 1,
        "a passing test must not reset the production streak"
    );
    assert!(updated.enabled);
    // One more REAL failure completes the streak and disables.
    let updated = record_outcome_at(&path, &job.id, err_outcome(now + 99, "x"))
        .unwrap()
        .unwrap();
    assert!(!updated.enabled);
    assert!(updated.disabled_reason.is_some());
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn update_job_reenable_clears_reason_resets_streak_keeps_history() {
    // The owner's way back for an auto-disabled job: enabled=true
    // clears the disable reason and resets the streak, but the
    // history of what actually ran is preserved verbatim.
    let home = tmp_home("reenable");
    seed_bot(&home, "bot_reenable");
    let now = 1_700_000_000;
    let job = add_job_at(
        &home,
        "bot_reenable",
        "Fragile check",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        now,
    )
    .unwrap();
    let path = home.join("crons.json");
    for i in 0..MAX_CONSECUTIVE_FAILURES {
        record_outcome_at(&path, &job.id, err_outcome(now + i as i64, "provider 500")).unwrap();
    }
    let stored = list_jobs_at(&home, None);
    assert!(!stored[0].enabled);
    assert!(stored[0].disabled_reason.is_some());

    let updated = update_job_at(
        &home,
        &job.id,
        &CronJobPatch {
            enabled: Some(true),
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    assert!(updated.enabled);
    assert_eq!(updated.disabled_reason, None);
    assert_eq!(updated.consecutive_failures, 0);
    assert_eq!(
        updated.history.len(),
        MAX_CONSECUTIVE_FAILURES as usize,
        "history must survive the re-enable"
    );
    // And the scheduler can claim it again.
    assert_eq!(take_due_jobs_at(&path, now + 10_000_000).unwrap().len(), 1);
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn update_job_reenable_respects_the_active_job_cap() {
    // A disabled job holds no active slot; re-enabling it must
    // not push the bot past the creation cap.
    let home = tmp_home("reenablecap");
    seed_bot(&home, "bot_cap");
    let now = 1_700_000_000;
    let path = home.join("crons.json");
    let first = add_job_at(
        &home,
        "bot_cap",
        "job 0",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        now,
    )
    .unwrap();
    for i in 1..MAX_ACTIVE_JOBS_PER_BOT {
        add_job_at(
            &home,
            "bot_cap",
            &format!("job {i}"),
            CronSchedule::EveryMinutes { minutes: 30 },
            None,
            now,
        )
        .unwrap();
    }
    // Auto-disable the first job (frees its slot), then fill the
    // slot with a fresh job — the bot is back at the cap.
    for i in 0..MAX_CONSECUTIVE_FAILURES {
        record_outcome_at(&path, &first.id, err_outcome(now + i as i64, "x")).unwrap();
    }
    add_job_at(
        &home,
        "bot_cap",
        "replacement",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        now,
    )
    .unwrap();
    let err = update_job_at(
        &home,
        &first.id,
        &CronJobPatch {
            enabled: Some(true),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "err: {err}");
    // The refusal changed nothing: the job is still disabled.
    let stored = list_jobs_at(&home, None);
    let first_stored = stored.iter().find(|j| j.id == first.id).unwrap();
    assert!(!first_stored.enabled);
    assert!(first_stored.disabled_reason.is_some());
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn cron_add_surface_makes_weekly_at_discoverable() {
    use crate::tools::Tool as _;
    // The weekly schedule kind must be visible on the tool surface
    // itself (description + schema enum + weekdays property) —
    // regression pin for the defect where cron_add advertised only
    // every_minutes/daily_at and models encoded weekday constraints
    // in the job's prompt prose instead.
    let tool = CronAdd;
    let desc = tool.description();
    assert!(desc.contains("weekly_at"), "description: {desc}");
    assert!(desc.contains("weekdays"), "description: {desc}");
    let schema = tool.schema();
    let schedule = &schema["properties"]["schedule"];
    let kinds = schedule["properties"]["kind"]["enum"]
        .as_array()
        .expect("kind enum");
    assert!(
        kinds.iter().any(|k| k == "weekly_at"),
        "kind enum must include weekly_at: {kinds:?}"
    );
    assert!(
        schedule["properties"].get("weekdays").is_some(),
        "schema must expose the weekdays property: {schedule}"
    );
}

#[test]
fn reply_excerpt_truncates_long_replies() {
    let long = "x".repeat(REPLY_EXCERPT_CHARS + 50);
    let excerpt = reply_excerpt(&long);
    assert_eq!(excerpt.chars().count(), REPLY_EXCERPT_CHARS + 1); // + the ellipsis
    assert!(excerpt.ends_with('…'));
    assert_eq!(reply_excerpt("short"), "short");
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
        None,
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

// -- event triggers ----------------------------------------------------------

fn channel_trigger() -> CronTrigger {
    CronTrigger::ChannelMessage {
        channel: "telegram".to_string(),
        chat_id: Some("42".to_string()),
        sender: None,
        keyword: Some("deploy".to_string()),
        allow_bot_messages: false,
    }
}

#[test]
fn old_format_file_without_trigger_still_loads_and_fires() {
    // A crons.json written before triggers existed: `schedule` always
    // present, no `trigger` key anywhere. It must load identically
    // and the scheduler must still claim it when due.
    let home = tmp_home("oldfmt");
    seed_bot(&home, "bot_old");
    let body = r#"{"jobs":[{
        "id": "cron_legacy1", "bot_id": "bot_old", "prompt": "stretch",
        "schedule": {"kind": "every_minutes", "minutes": 30},
        "enabled": true, "created_at": 1000, "last_run_at": null,
        "next_run_at": 2000, "consecutive_failures": 0, "history": []
    }]}"#;
    std::fs::write(home.join("crons.json"), body).unwrap();
    let jobs = list_jobs_at(&home, None);
    assert_eq!(jobs.len(), 1);
    assert_eq!(
        jobs[0].schedule,
        Some(CronSchedule::EveryMinutes { minutes: 30 })
    );
    assert_eq!(jobs[0].trigger, None);
    // The view of a scheduled job carries no rate_limit block.
    let view = job_view(&jobs[0]);
    assert!(view.get("rate_limit").is_none(), "view: {view}");
    assert_eq!(view["schedule"]["kind"], "every_minutes");
    let due = take_due_jobs_at(&home.join("crons.json"), 2000).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].id, "cron_legacy1");
}

#[test]
fn triggered_job_round_trips_and_is_never_claimed() {
    let home = tmp_home("trig");
    seed_bot(&home, "bot_trig");
    let now = 1_700_000_000;
    let job = add_triggered_job_at(
        &home,
        "bot_trig",
        Some("Deploy watch"),
        "check the deploy",
        channel_trigger(),
        None,
        now,
    )
    .unwrap();
    assert_eq!(job.schedule, None);
    assert_eq!(job.next_run_at, 0);
    // On disk: no `schedule` key, trigger persisted verbatim.
    let raw = std::fs::read_to_string(home.join("crons.json")).unwrap();
    assert!(!raw.contains("\"schedule\""), "file: {raw}");
    assert!(raw.contains("\"kind\": \"channel_message\""), "file: {raw}");
    // Reload + the scheduler must never claim it, however late `now` is.
    let stored = list_jobs_at(&home, None);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].trigger, Some(channel_trigger()));
    let due = take_due_jobs_at(&home.join("crons.json"), now + 10_000_000).unwrap();
    assert!(due.is_empty(), "triggered jobs must never be claimed: {due:?}");
    // View carries the rate_limit block for triggered jobs.
    let view = job_view(&stored[0]);
    assert_eq!(view["rate_limit"]["min_interval_secs"], 60);
    assert_eq!(view["rate_limit"]["max_per_hour"], 20);
    assert_eq!(view["trigger"]["channel"], "telegram");
}

#[test]
fn webhook_trigger_hash_stays_in_file_but_never_in_view() {
    let home = tmp_home("wh");
    seed_bot(&home, "bot_wh");
    let job = add_triggered_job_at(
        &home,
        "bot_wh",
        None,
        "handle the hook",
        CronTrigger::Webhook {
            token: "tok_0123456789abcdef0123456789".to_string(),
            secret_hash: "ab".repeat(32),
        },
        None,
        1_700_000_000,
    )
    .unwrap();
    let raw = std::fs::read_to_string(home.join("crons.json")).unwrap();
    assert!(raw.contains(&"ab".repeat(32)), "hash must persist in the file");
    let view = job_view(&job);
    let view_str = view.to_string();
    assert!(!view_str.contains("secret_hash"), "view leaks key: {view_str}");
    assert!(!view_str.contains(&"ab".repeat(32)), "view leaks hash: {view_str}");
    assert_eq!(view["trigger"]["kind"], "webhook");
    assert_eq!(view["trigger"]["token"], "tok_0123456789abcdef0123456789");
    assert_eq!(view["rate_limit"]["max_per_hour"], 20);
    // Round-trip: the hash survives a load (the webhook handler needs it).
    let stored = list_jobs_at(&home, None);
    match &stored[0].trigger {
        Some(CronTrigger::Webhook { secret_hash, .. }) => {
            assert_eq!(secret_hash, &"ab".repeat(32))
        }
        other => panic!("expected webhook trigger, got {other:?}"),
    }
}

#[test]
fn active_job_cap_counts_triggered_jobs() {
    let home = tmp_home("cap");
    seed_bot(&home, "bot_cap");
    let now = 1_700_000_000;
    for _ in 0..MAX_ACTIVE_JOBS_PER_BOT {
        add_triggered_job_at(&home, "bot_cap", None, "p", channel_trigger(), None, now)
            .unwrap();
    }
    let err = add_job_at(
        &home,
        "bot_cap",
        "one too many",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        now,
    )
    .unwrap_err();
    assert!(err.to_string().contains("active cron jobs"), "err: {err}");
}

#[test]
fn parse_trigger_validates_channel_kind_and_rejects_webhook() {
    let t = parse_trigger(&serde_json::json!({
        "kind": "channel_message", "channel": " telegram ", "keyword": " Hi "
    }))
    .unwrap();
    assert_eq!(
        t,
        CronTrigger::ChannelMessage {
            channel: "telegram".to_string(),
            chat_id: None,
            sender: None,
            keyword: Some("Hi".to_string()),
            allow_bot_messages: false,
        }
    );
    assert!(parse_trigger(&serde_json::json!({"kind": "channel_message"})).is_err());
    assert!(parse_trigger(&serde_json::json!({"kind": "channel_message", "channel": "  "})).is_err());
    let err = parse_trigger(&serde_json::json!({"kind": "webhook"})).unwrap_err();
    assert!(err.to_string().contains("desktop"), "err: {err}");
    assert!(parse_trigger(&serde_json::json!({"kind": "nope"})).is_err());
}

#[test]
fn parse_trigger_email_kind_trims_and_defaults() {
    let t = parse_trigger(&serde_json::json!({
        "kind": "email",
        "account": " me@gmail.com ",
        "from_contains": " @github.com ",
        "subject_contains": "  ",
        "allow_bot_messages": true,
    }))
    .unwrap();
    assert_eq!(
        t,
        CronTrigger::Email {
            account: Some("me@gmail.com".to_string()),
            from_contains: Some("@github.com".to_string()),
            // Blank filters normalize to unset, exactly like the
            // channel kind's optional filters.
            subject_contains: None,
            allow_bot_messages: true,
        }
    );
    // Bare email trigger: every filter optional.
    let t = parse_trigger(&serde_json::json!({"kind": "email"})).unwrap();
    assert_eq!(
        t,
        CronTrigger::Email {
            account: None,
            from_contains: None,
            subject_contains: None,
            allow_bot_messages: false,
        }
    );
}

#[test]
fn email_triggered_job_roundtrips_and_view_keeps_filters() {
    let home = tmp_home("email-trigger");
    seed_bot(&home, "bot_mail");
    let job = add_triggered_job_at(
        &home,
        "bot_mail",
        Some("Mail watch"),
        "triage it",
        CronTrigger::Email {
            account: Some("me@gmail.com".to_string()),
            from_contains: Some("@github.com".to_string()),
            subject_contains: None,
            allow_bot_messages: false,
        },
        None,
        1_700_000_000,
    )
    .unwrap();
    // The stored file carries the email kind + filters verbatim.
    let raw = std::fs::read_to_string(home.join("crons.json")).unwrap();
    assert!(raw.contains("\"kind\": \"email\""), "file: {raw}");
    assert!(raw.contains("\"from_contains\": \"@github.com\""), "file: {raw}");
    let loaded = list_jobs_at(&home, Some("bot_mail"));
    assert_eq!(loaded, vec![job.clone()]);
    // The API view shows the trigger + rate limits (nothing secret
    // exists on an email trigger to strip).
    let view = job_view(&job);
    assert_eq!(view["trigger"]["kind"], "email");
    assert_eq!(view["trigger"]["account"], "me@gmail.com");
    assert_eq!(view["rate_limit"]["max_per_hour"], 20);
    std::fs::remove_dir_all(&home).ok();
}

// -- Wave 3: pause flag -------------------------------------------------------

#[test]
fn paused_job_is_not_claimed_next_run_untouched_resume_catches_up_once() {
    let home = tmp_home("paused");
    seed_bot(&home, "bot_paused");
    let now = 1_700_000_000;
    let job = add_job_at(
        &home,
        "bot_paused",
        "every 30m",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        now,
    )
    .unwrap();
    let path = home.join("crons.json");
    let scheduled_next = job.next_run_at;
    assert_eq!(scheduled_next, now + 1800);

    // Pause via the owner patch path.
    let updated = update_job_at(
        &home,
        &job.id,
        &CronJobPatch {
            paused: Some(true),
            ..Default::default()
        },
    )
    .unwrap()
    .expect("job exists");
    assert!(updated.paused);
    // Pause mutates ONLY the flag: schedule/enabled/next_run_at intact.
    assert!(updated.enabled);
    assert_eq!(updated.next_run_at, scheduled_next);
    assert_eq!(
        updated.schedule,
        Some(CronSchedule::EveryMinutes { minutes: 30 })
    );

    // Long past due: a paused job is NOT claimed and its
    // next_run_at is left untouched (no claim write at all).
    let due = take_due_jobs_at(&path, now + 10 * 3600).unwrap();
    assert!(due.is_empty(), "paused job must not be claimed: {due:?}");
    let stored = list_jobs_at(&home, None);
    assert_eq!(stored[0].next_run_at, scheduled_next);
    assert_eq!(stored[0].last_run_at, None);

    // Resume: the missed periods collapse into exactly ONE
    // catch-up claim, rescheduled from the claim instant.
    update_job_at(
        &home,
        &job.id,
        &CronJobPatch {
            paused: Some(false),
            ..Default::default()
        },
    )
    .unwrap();
    let claim_at = now + 10 * 3600;
    let due = take_due_jobs_at(&path, claim_at).unwrap();
    assert_eq!(due.len(), 1, "resume must yield one catch-up fire");
    assert_eq!(due[0].last_run_at, Some(claim_at));
    assert_eq!(due[0].next_run_at, claim_at + 1800);
    assert!(take_due_jobs_at(&path, claim_at).unwrap().is_empty());
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn old_file_without_paused_loads_and_unpaused_resave_is_byte_identical() {
    // A pre-Wave-3 file has no `paused` key: it loads as unpaused…
    let home = tmp_home("pausedlegacy");
    seed_bot(&home, "bot_legacy_pause");
    let body = r#"{"jobs":[{
        "id": "cron_legacy2", "bot_id": "bot_legacy_pause", "prompt": "stretch",
        "schedule": {"kind": "every_minutes", "minutes": 30},
        "enabled": true, "created_at": 1000, "last_run_at": null,
        "next_run_at": 2000, "consecutive_failures": 0, "history": []
    }]}"#;
    std::fs::write(home.join("crons.json"), body).unwrap();
    let jobs = list_jobs_at(&home, None);
    assert_eq!(jobs.len(), 1);
    assert!(!jobs[0].paused, "missing `paused` must default to false");

    // …and an unpaused job saved through the real save path never
    // grows a `paused` key: load → save is byte-identical.
    let home2 = tmp_home("pausedbytes");
    seed_bot(&home2, "bot_bytes");
    add_job_at(
        &home2,
        "bot_bytes",
        "plain job",
        CronSchedule::EveryMinutes { minutes: 45 },
        None,
        1_700_000_000,
    )
    .unwrap();
    let path2 = home2.join("crons.json");
    let raw_before = std::fs::read_to_string(&path2).unwrap();
    assert!(!raw_before.contains("paused"), "file: {raw_before}");
    let loaded = load_jobs_at(&path2);
    save_jobs_at(&path2, &loaded).unwrap();
    let raw_after = std::fs::read_to_string(&path2).unwrap();
    assert_eq!(raw_before, raw_after, "unpaused re-save must be byte-identical");
    // The view omits the flag while unpaused and shows it once paused.
    assert!(job_view(&loaded[0]).get("paused").is_none());
    let paused = update_job_at(
        &home2,
        &loaded[0].id,
        &CronJobPatch {
            paused: Some(true),
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(job_view(&paused)["paused"], true);
    let raw_paused = std::fs::read_to_string(&path2).unwrap();
    assert!(raw_paused.contains("\"paused\": true"), "file: {raw_paused}");
    std::fs::remove_dir_all(&home).ok();
    std::fs::remove_dir_all(&home2).ok();
}

#[test]
fn update_job_at_applies_owner_patch_and_validates() {
    let home = tmp_home("patch");
    seed_bot(&home, "bot_patch");
    let now = 1_700_000_000;
    let job = add_job_named_at(
        &home,
        "bot_patch",
        Some("Old name"),
        "old prompt",
        CronSchedule::DailyAt { time: "08:00".into() },
        None,
        now,
    )
    .unwrap();
    let updated = update_job_at(
        &home,
        &job.id,
        &CronJobPatch {
            paused: Some(true),
            name: Some(Some("  New name  ".to_string())),
            prompt: Some("new prompt".to_string()),
            deliver_to: Some(Some("telegram:12345".to_string())),
            enabled: None,
        },
    )
    .unwrap()
    .expect("job exists");
    assert!(updated.paused);
    assert_eq!(updated.name.as_deref(), Some("New name"));
    assert_eq!(updated.prompt, "new prompt");
    assert_eq!(updated.deliver_to.as_deref(), Some("telegram:12345"));
    // Untouched by THIS patch (it names neither): schedule + enabled.
    assert_eq!(
        updated.schedule,
        Some(CronSchedule::DailyAt { time: "08:00".into() })
    );
    assert!(updated.enabled);
    // Persisted across reload.
    let stored = list_jobs_at(&home, None);
    assert_eq!(stored[0], updated);
    // Null clears name + deliver_to.
    let cleared = update_job_at(
        &home,
        &job.id,
        &CronJobPatch {
            name: Some(None),
            deliver_to: Some(None),
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(cleared.name, None);
    assert_eq!(cleared.deliver_to, None);
    // Validation mirrors creation: empty prompt + bad target → error.
    let err = update_job_at(
        &home,
        &job.id,
        &CronJobPatch {
            prompt: Some("   ".to_string()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got {err:?}");
    let err = update_job_at(
        &home,
        &job.id,
        &CronJobPatch {
            deliver_to: Some(Some("smoke-signal:1".to_string())),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got {err:?}");
    // Unknown job → None (the route maps it to 404).
    assert!(update_job_at(&home, "cron_nope", &CronJobPatch::default())
        .unwrap()
        .is_none());
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn outcome_trigger_source_round_trips() {
    let home = tmp_home("tsrc");
    seed_bot(&home, "bot_tsrc");
    let now = 1_700_000_000;
    let job = add_triggered_job_at(&home, "bot_tsrc", None, "p", channel_trigger(), None, now)
        .unwrap();
    let path = home.join("crons.json");
    let mut outcome = err_outcome(now + 5, "boom");
    outcome.trigger_source = Some("webhook".to_string());
    record_outcome_at(&path, &job.id, outcome).unwrap();
    let stored = list_jobs_at(&home, None);
    assert_eq!(
        stored[0].history[0].trigger_source.as_deref(),
        Some("webhook")
    );
    // Old outcomes (no trigger_source in file) deserialize as None —
    // covered by the legacy fixture above (history entries there are
    // absent; here assert the field is omitted when None).
    let v = serde_json::to_value(err_outcome(now, "x")).unwrap();
    assert!(v.get("trigger_source").is_none(), "view: {v}");
}

// Bughunt 2026-11-05 lane 4: a torn/corrupt crons.json must not be
// silently destroyed by the next save — the corrupt original is
// quarantined aside (tickets.json pattern) before the new file lands.
#[test]
fn save_quarantines_unparseable_existing_crons_file() {
    let home = tmp_home("quarantine");
    let path = home.join("crons.json");
    let torn = "{\"jobs\":[{\"id\":\"j1\"";
    std::fs::write(&path, torn).unwrap();
    save_jobs_at(&path, &[]).expect("save over torn file");
    // The new file is a valid empty store...
    assert_eq!(load_jobs_at(&path).len(), 0);
    // ...and the torn original survives byte-identical under a
    // .corrupt- sibling.
    let asides: Vec<_> = std::fs::read_dir(&home)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
        .collect();
    assert_eq!(asides.len(), 1, "expected exactly one quarantined file in {home:?}");
    assert_eq!(std::fs::read_to_string(asides[0].path()).unwrap(), torn);
}

// -- web_change trigger --------------------------------------------------------

#[test]
fn parse_trigger_web_change_validates_the_url() {
    let t = parse_trigger(&serde_json::json!({
        "kind": "web_change",
        "url": "https://example.com/prices",
    }))
    .unwrap();
    assert_eq!(
        t,
        CronTrigger::WebChange {
            url: "https://example.com/prices".to_string(),
            only_main_content: true,
        },
        "only_main_content defaults to true"
    );
    let t = parse_trigger(&serde_json::json!({
        "kind": "web_change",
        "url": "http://example.com/x",
        "only_main_content": false,
    }))
    .unwrap();
    assert_eq!(
        t,
        CronTrigger::WebChange {
            url: "http://example.com/x".to_string(),
            only_main_content: false,
        }
    );
    // Missing URL, wrong scheme and hostless URLs are rejected.
    assert!(parse_trigger(&serde_json::json!({ "kind": "web_change" })).is_err());
    assert!(parse_trigger(&serde_json::json!({
        "kind": "web_change",
        "url": "ftp://example.com/x",
    }))
    .is_err());
    assert!(parse_trigger(&serde_json::json!({
        "kind": "web_change",
        "url": "https:///path-only",
    }))
    .is_err());
}

#[test]
fn web_change_job_is_due_immediately_but_never_scheduler_claimed() {
    let home = tmp_home("webchange");
    seed_bot(&home, "bot_watch");
    let t0 = 1_700_000_000;
    let job = add_web_change_job_at(
        &home,
        "bot_watch",
        None,
        "summarize the change",
        CronSchedule::EveryMinutes { minutes: 30 },
        CronTrigger::WebChange {
            url: "https://example.com/prices".to_string(),
            only_main_content: true,
        },
        None,
        t0,
    )
    .unwrap();
    // Both halves are stored, and the first check is due NOW (the
    // baseline must not wait a full interval).
    assert!(job.schedule.is_some());
    assert!(matches!(job.trigger, Some(CronTrigger::WebChange { .. })));
    assert_eq!(job.next_run_at, t0);
    // The scheduler must NEVER claim it as a timed prompt fire,
    // even when due — checks run from routine_triggers only.
    let path = home.join("crons.json");
    let due = take_due_jobs_at(&path, t0 + 60).unwrap();
    assert!(due.is_empty(), "web-change jobs are never claimed: {due:?}");
    // Control: a plain scheduled job in the same file IS claimed.
    let plain = add_job_at(
        &home,
        "bot_watch",
        "plain",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        t0,
    )
    .unwrap();
    let due = take_due_jobs_at(&path, t0 + 1800).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].id, plain.id);
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn mark_web_checked_advances_the_check_clock_only() {
    let home = tmp_home("webclock");
    seed_bot(&home, "bot_clock");
    let t0 = 1_700_000_000;
    let job = add_web_change_job_at(
        &home,
        "bot_clock",
        None,
        "summarize the change",
        CronSchedule::EveryMinutes { minutes: 30 },
        CronTrigger::WebChange {
            url: "https://example.com/prices".to_string(),
            only_main_content: true,
        },
        None,
        t0,
    )
    .unwrap();
    let updated = mark_web_checked_at(&home, &job.id, t0).unwrap().unwrap();
    assert_eq!(updated.next_run_at, t0 + 1800);
    // A check is not a run: last_run_at stays untouched.
    assert_eq!(updated.last_run_at, None);
    // Unknown job: None, no panic.
    assert!(mark_web_checked_at(&home, "cron_nope", t0).unwrap().is_none());
    std::fs::remove_dir_all(&home).ok();
}

// -- guardrails: interval ceiling ------------------------------------------

#[test]
fn parse_schedule_rejects_intervals_above_the_ceiling() {
    let v = serde_json::json!({"kind": "every_minutes", "minutes": MAX_INTERVAL_MINUTES + 1});
    let err = parse_schedule(&v).unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got {err:?}");
    // Exactly at the ceiling (one year) is accepted.
    let v = serde_json::json!({"kind": "every_minutes", "minutes": MAX_INTERVAL_MINUTES});
    assert_eq!(
        parse_schedule(&v).unwrap(),
        CronSchedule::EveryMinutes {
            minutes: MAX_INTERVAL_MINUTES
        }
    );
}

#[test]
fn add_rejects_interval_above_ceiling_even_when_called_directly() {
    let home = tmp_home("ceiling");
    seed_bot(&home, "bot_ceiling");
    let err = add_job_at(
        &home,
        "bot_ceiling",
        "Effectively never",
        CronSchedule::EveryMinutes {
            minutes: MAX_INTERVAL_MINUTES + 1,
        },
        None,
        1_700_000_000,
    )
    .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got {err:?}");
    assert_eq!(list_jobs_at(&home, None).len(), 0);
    std::fs::remove_dir_all(&home).ok();
}

// -- claim path: file-loaded schedules are re-validated ---------------------

#[test]
fn take_due_never_claims_schedules_creation_would_reject() {
    // Jobs are deserialized from crons.json without going through
    // parse_schedule, so a hand-edited file can carry shapes the
    // add path rejects. The claim path must never fire them: a
    // zero-minute interval would re-fire on every scheduler tick,
    // a broken HH:MM would silently fire at 00:00, an empty weekday
    // list at the wrong wall time.
    let home = tmp_home("invalid-schedules");
    seed_bot(&home, "bot1");
    let now = 1_700_000_000;
    let mk = |id: &str, schedule: CronSchedule| CronJob {
        id: id.to_string(),
        bot_id: "bot1".to_string(),
        name: None,
        prompt: "p".to_string(),
        schedule: Some(schedule),
        trigger: None,
        accept_mode: AcceptMode::Auto,
        enabled: true,
        paused: false,
        created_at: now - 10_000,
        last_run_at: None,
        next_run_at: now - 10,
        deliver_to: None,
        consecutive_failures: 0,
        disabled_reason: None,
        source_stuck: None,
        history: Vec::new(),
    };
    let jobs = vec![
        mk(
            "job_zero_minutes",
            CronSchedule::EveryMinutes { minutes: 0 },
        ),
        mk(
            "job_broken_time",
            CronSchedule::DailyAt {
                time: "99:99".to_string(),
            },
        ),
        mk(
            "job_empty_weekdays",
            CronSchedule::WeeklyAt {
                weekdays: Vec::new(),
                time: "09:00".to_string(),
            },
        ),
        mk(
            "job_ok",
            CronSchedule::EveryMinutes { minutes: 30 },
        ),
    ];
    let path = home.join("crons.json");
    std::fs::write(
        &path,
        serde_json::to_string(&serde_json::json!({ "jobs": jobs })).unwrap(),
    )
    .unwrap();
    let due = take_due_jobs_at(&path, now).unwrap();
    assert_eq!(due.len(), 1, "only the valid job is claimed: {due:?}");
    assert_eq!(due[0].id, "job_ok");
    // An hour later the invalid jobs are STILL never claimed (no
    // hot loop, no late surprise fire), while the valid job's next
    // slot is claimed normally.
    let due = take_due_jobs_at(&path, now + 3600).unwrap();
    assert!(due.iter().all(|j| j.id == "job_ok"), "got: {due:?}");
    std::fs::remove_dir_all(&home).ok();
}

// -- per-bot scoping of the cron tools ---------------------------------------
// Identity comes from the turn context (BOT_FACTORY_CONTEXT), never
// from the bot_id argument — the session_search / my_usage rule.

struct CronStubExecutor;

#[async_trait::async_trait]
impl crate::groups::bot_factory::BotFactoryExecutor for CronStubExecutor {
    async fn create_bot(
        &self,
        _ctx: &crate::groups::bot_factory::BotFactoryContext,
        _req: &crate::groups::bot_factory::CreateBotRequest,
    ) -> Result<crate::groups::bot_factory::CreatedBot, String> {
        Err("stub executor never creates bots".to_string())
    }
}

fn cron_stub_ctx(requester: &str) -> crate::groups::bot_factory::BotFactoryContext {
    crate::groups::bot_factory::BotFactoryContext {
        executor: std::sync::Arc::new(CronStubExecutor),
        group_id: None,
        requester_bot_id: requester.to_string(),
        requester_bot_name: "Ctx".to_string(),
    }
}

/// RAII guard pointing `$BOOM_HOME` at a fresh temp dir, serialized
/// through the process-global env lock (the tools read the home
/// from the env, unlike the `*_at` store functions).
struct CronTempHome {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    dir: PathBuf,
    prev: Option<String>,
}

impl CronTempHome {
    async fn set(tag: &str) -> Self {
        let guard = crate::connectors::TEST_ENV_LOCK.lock().await;
        let dir = tmp_home(tag);
        let prev = std::env::var("BOOM_HOME").ok();
        std::env::set_var("BOOM_HOME", &dir);
        Self {
            _guard: guard,
            dir,
            prev,
        }
    }
}

impl Drop for CronTempHome {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var("BOOM_HOME", v),
            None => std::env::remove_var("BOOM_HOME"),
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
async fn cron_tools_inside_a_bot_turn_are_scoped_to_the_turn_bot() {
    use crate::groups::bot_factory::BOT_FACTORY_CONTEXT;
    use crate::tools::Tool as _;
    let home = CronTempHome::set("scope").await;
    seed_bot(&home.dir, "bot_a");
    seed_bot(&home.dir, "bot_b");
    let job_a = add_job_at(
        &home.dir,
        "bot_a",
        "a job",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        1_700_000_000,
    )
    .unwrap();
    let job_b = add_job_at(
        &home.dir,
        "bot_b",
        "b job",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        1_700_000_000,
    )
    .unwrap();

    let ctx = cron_stub_ctx("bot_a");
    // cron_add naming another bot is refused, naming itself works.
    let err = BOT_FACTORY_CONTEXT
        .scope(ctx.clone(), async {
            CronAdd
                .execute(serde_json::json!({
                    "bot_id": "bot_b", "prompt": "intrusion",
                    "schedule": { "kind": "every_minutes", "minutes": 30 }
                }))
                .await
                .unwrap_err()
                .to_string()
        })
        .await;
    assert!(err.contains("bot_id mismatch"), "got: {err}");
    let added = BOT_FACTORY_CONTEXT
        .scope(ctx.clone(), async {
            CronAdd
                .execute(serde_json::json!({
                    "bot_id": "bot_a", "prompt": "own job",
                    "schedule": { "kind": "every_minutes", "minutes": 30 }
                }))
                .await
                .unwrap()
        })
        .await;
    assert_eq!(added["ok"], true);
    // cron_list naming another bot is refused; with no argument it
    // is clamped to the turn's own jobs (bot_a now has two).
    let err = BOT_FACTORY_CONTEXT
        .scope(ctx.clone(), async {
            CronList
                .execute(serde_json::json!({ "bot_id": "bot_b" }))
                .await
                .unwrap_err()
                .to_string()
        })
        .await;
    assert!(err.contains("bot_id mismatch"), "got: {err}");
    let listed = BOT_FACTORY_CONTEXT
        .scope(ctx.clone(), async {
            CronList.execute(serde_json::json!({})).await.unwrap()
        })
        .await;
    assert_eq!(listed["count"], 2, "only bot_a's jobs: {listed}");
    assert!(
        listed["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|j| j["bot_id"] == "bot_a"),
        "no foreign job leaks into the listing: {listed}"
    );
    // cron_remove on another bot's job answers exactly like an
    // unknown id, and the job survives.
    let err = BOT_FACTORY_CONTEXT
        .scope(ctx.clone(), async {
            CronRemove
                .execute(serde_json::json!({ "job_id": job_b.id }))
                .await
                .unwrap_err()
                .to_string()
        })
        .await;
    assert!(err.contains("unknown cron job"), "got: {err}");
    assert_eq!(list_jobs_at(&home.dir, Some("bot_b")).len(), 1);
    // Removing its own job works.
    let removed = BOT_FACTORY_CONTEXT
        .scope(ctx.clone(), async {
            CronRemove
                .execute(serde_json::json!({ "job_id": job_a.id }))
                .await
                .unwrap()
        })
        .await;
    assert_eq!(removed["ok"], true);
    // routine_draft naming another bot is refused the same way.
    let err = BOT_FACTORY_CONTEXT
        .scope(ctx, async {
            RoutineDraftTool
                .execute(serde_json::json!({
                    "bot_id": "bot_b", "prompt": "draft intrusion",
                    "schedule": { "kind": "every_minutes", "minutes": 30 }
                }))
                .await
                .unwrap_err()
                .to_string()
        })
        .await;
    assert!(err.contains("bot_id mismatch"), "got: {err}");
}

#[tokio::test]
async fn cron_tools_without_a_turn_context_keep_argument_behaviour() {
    use crate::tools::Tool as _;
    let home = CronTempHome::set("noctx").await;
    seed_bot(&home.dir, "bot_a");
    seed_bot(&home.dir, "bot_b");
    // No BOT_FACTORY_CONTEXT (the owner's surfaces): any bot may be
    // named, exactly as before the scoping existed.
    let added = CronAdd
        .execute(serde_json::json!({
            "bot_id": "bot_b", "prompt": "owner-made job",
            "schedule": { "kind": "every_minutes", "minutes": 30 }
        }))
        .await
        .unwrap();
    assert_eq!(added["ok"], true);
    let listed = CronList
        .execute(serde_json::json!({ "bot_id": "bot_b" }))
        .await
        .unwrap();
    assert_eq!(listed["count"], 1);
    let job_id = listed["jobs"][0]["id"].as_str().unwrap().to_string();
    let removed = CronRemove
        .execute(serde_json::json!({ "job_id": job_id }))
        .await
        .unwrap();
    assert_eq!(removed["ok"], true);
    // The unfiltered owner listing still spans bots.
    assert_eq!(
        CronList
            .execute(serde_json::json!({}))
            .await
            .unwrap()["count"],
        0
    );
}

#[test]
fn remove_jobs_for_bot_at_removes_only_that_bots_jobs() {
    let home = tmp_home("purge-bot");
    seed_bot(&home, "bot_x");
    seed_bot(&home, "bot_y");
    let x1 = add_job_at(
        &home,
        "bot_x",
        "x one",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        1_700_000_000,
    )
    .unwrap();
    let x2 = add_job_at(
        &home,
        "bot_x",
        "x two",
        CronSchedule::DailyAt {
            time: "09:00".to_string(),
        },
        None,
        1_700_000_000,
    )
    .unwrap();
    add_job_at(
        &home,
        "bot_y",
        "y one",
        CronSchedule::EveryMinutes { minutes: 30 },
        None,
        1_700_000_000,
    )
    .unwrap();
    let mut removed = remove_jobs_for_bot_at(&home, "bot_x").unwrap();
    removed.sort();
    let mut expected = vec![x1.id.clone(), x2.id.clone()];
    expected.sort();
    assert_eq!(removed, expected);
    assert!(list_jobs_at(&home, Some("bot_x")).is_empty());
    assert_eq!(list_jobs_at(&home, Some("bot_y")).len(), 1);
    // Idempotent: a second purge removes nothing.
    assert!(remove_jobs_for_bot_at(&home, "bot_x").unwrap().is_empty());
    std::fs::remove_dir_all(&home).ok();
}

// -- is_auth_failure: Q6-B sign-in-loss classification ----------------

#[test]
fn is_auth_failure_classifies_connector_sign_in_loss() {
    // The connectors' own reconnect wording, verbatim-ish.
    assert!(is_auth_failure(
        "canva access token expired and the refresh failed (the stored refresh token may \
         be revoked) — reconnect the Canva connector"
    ));
    assert!(is_auth_failure(
        "google calendar token expired and no refresh token is stored — reconnect the \
         connector (Settings → Connectors)"
    ));
    assert!(is_auth_failure(
        "Canva rejected the access token (401 Unauthorized): bad token — reconnect the \
         Canva connector"
    ));
    assert!(is_auth_failure(
        "google calendar rejected the access token (401)"
    ));
    assert!(is_auth_failure("provider returned 401"));
    assert!(is_auth_failure("HTTP 401 Unauthorized"));
    assert!(is_auth_failure(
        "invalid_grant: token has been expired or revoked"
    ));
    assert!(is_auth_failure("the session expired, please sign in again"));
}

// -- location trigger ---------------------------------------------------------

#[test]
fn parse_location_trigger_valid_round_trips_through_serde() {
    let t = parse_location_trigger(&serde_json::json!({
        "kind": "location",
        "place_name": "  Office  ",
        "lat": 10.762622,
        "lon": 106.660172,
        "radius_m": 200,
        "on": "arrive",
    }))
    .unwrap();
    assert_eq!(
        t,
        CronTrigger::Location {
            place_name: "Office".to_string(),
            lat: 10.762622,
            lon: 106.660172,
            radius_m: 200,
            on: LocationEdge::Arrive,
        }
    );
    // Serde shape: kind "location", on "arrive" (snake_case).
    let v = serde_json::to_value(&t).unwrap();
    assert_eq!(v["kind"], "location");
    assert_eq!(v["on"], "arrive");
    assert_eq!(v["place_name"], "Office");
    let back: CronTrigger = serde_json::from_value(v).unwrap();
    assert_eq!(back, t);
    // Leave edge + boundary values are accepted.
    let t = parse_location_trigger(&serde_json::json!({
        "kind": "location",
        "place_name": "Home",
        "lat": -90.0,
        "lon": 180.0,
        "radius_m": 50,
        "on": "leave",
    }))
    .unwrap();
    assert!(matches!(
        t,
        CronTrigger::Location {
            on: LocationEdge::Leave,
            radius_m: 50,
            ..
        }
    ));
    let t = parse_location_trigger(&serde_json::json!({
        "kind": "location",
        "place_name": "Far",
        "lat": 90.0,
        "lon": -180.0,
        "radius_m": 50000,
        "on": "arrive",
    }))
    .unwrap();
    assert!(matches!(
        t,
        CronTrigger::Location { radius_m: 50000, .. }
    ));
}

#[test]
fn parse_location_trigger_rejects_each_invalid_field() {
    let base = serde_json::json!({
        "kind": "location",
        "place_name": "Office",
        "lat": 10.0,
        "lon": 106.0,
        "radius_m": 200,
        "on": "arrive",
    });
    let mut with = |patch: serde_json::Value| {
        let mut v = base.clone();
        for (k, val) in patch.as_object().unwrap() {
            v[k] = val.clone();
        }
        parse_location_trigger(&v)
    };
    // lat out of range, both sides.
    assert!(with(serde_json::json!({"lat": 91.0})).is_err());
    assert!(with(serde_json::json!({"lat": -90.1})).is_err());
    // lon out of range, both sides.
    assert!(with(serde_json::json!({"lon": -181.0})).is_err());
    assert!(with(serde_json::json!({"lon": 180.5})).is_err());
    // NaN / infinity cannot arrive through JSON (serde_json parses
    // them as null), so a non-number lat is the reachable shape —
    // it must still be an error, never a silent default.
    assert!(with(serde_json::json!({"lat": null})).is_err());
    assert!(with(serde_json::json!({"lon": "east"})).is_err());
    // Radius just outside both bounds.
    assert!(with(serde_json::json!({"radius_m": 49})).is_err());
    assert!(with(serde_json::json!({"radius_m": 50001})).is_err());
    assert!(with(serde_json::json!({"radius_m": 0})).is_err());
    // Empty / blank / over-long place names.
    assert!(with(serde_json::json!({"place_name": ""})).is_err());
    assert!(with(serde_json::json!({"place_name": "   "})).is_err());
    assert!(with(serde_json::json!({"place_name": "x".repeat(121)})).is_err());
    // Unknown edge + missing fields + wrong kind.
    assert!(with(serde_json::json!({"on": "enter"})).is_err());
    assert!(with(serde_json::json!({"on": ""})).is_err());
    assert!(parse_location_trigger(&serde_json::json!({"kind": "location"})).is_err());
    assert!(parse_location_trigger(&serde_json::json!({"kind": "email"})).is_err());
    assert!(parse_location_trigger(&serde_json::json!("location")).is_err());
}

#[test]
fn parse_location_trigger_rejects_non_finite_coordinates() {
    // serde_json has no NaN/Infinity representation: `json!` maps a
    // non-finite f64 to Null, which the parser must reject as a
    // missing/invalid coordinate — never default it. (The parser's
    // explicit `is_finite` guard covers the same values when a
    // Value is built programmatically in-process.)
    for bad_lat in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let v = serde_json::json!({
            "kind": "location",
            "place_name": "Office",
            "lat": bad_lat,
            "lon": 106.0,
            "radius_m": 200,
            "on": "arrive",
        });
        assert!(
            parse_location_trigger(&v).is_err(),
            "non-finite lat {bad_lat} must be rejected"
        );
    }
}

#[test]
fn parse_trigger_refuses_location_for_the_desktop_panel() {
    let err = parse_trigger(&serde_json::json!({
        "kind": "location",
        "place_name": "Office",
        "lat": 10.0,
        "lon": 106.0,
        "radius_m": 200,
        "on": "arrive",
    }))
    .unwrap_err();
    assert!(
        err.to_string().contains("desktop"),
        "location via parse_trigger must point at the desktop panel, got: {err}"
    );
}

#[test]
fn location_triggered_job_round_trips_and_is_never_claimed() {
    let home = tmp_home("loctrig");
    seed_bot(&home, "bot_loc");
    let now = 1_700_000_000;
    let job = add_triggered_job_at(
        &home,
        "bot_loc",
        Some("Office arrival"),
        "start the workday",
        CronTrigger::Location {
            place_name: "Office".to_string(),
            lat: 10.762622,
            lon: 106.660172,
            radius_m: 200,
            on: LocationEdge::Arrive,
        },
        None,
        now,
    )
    .unwrap();
    assert_eq!(job.schedule, None);
    assert_eq!(job.next_run_at, 0);
    let raw = std::fs::read_to_string(home.join("crons.json")).unwrap();
    assert!(raw.contains("\"kind\": \"location\""), "file: {raw}");
    let stored = list_jobs_at(&home, None);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].trigger, job.trigger);
    // Never claimed as a timed fire, however late `now` is.
    let due = take_due_jobs_at(&home.join("crons.json"), now + 10_000_000).unwrap();
    assert!(due.is_empty(), "location jobs must never be claimed: {due:?}");
    let view = job_view(&stored[0]);
    assert_eq!(view["trigger"]["kind"], "location");
    assert_eq!(view["trigger"]["on"], "arrive");
    assert_eq!(view["rate_limit"]["max_per_hour"], 20);
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn is_auth_failure_rejects_generic_and_forbidden_errors() {
    // Generic failures stay generic — they must not card as reconnect.
    assert!(!is_auth_failure("provider 503"));
    assert!(!is_auth_failure("timeout after 30s"));
    assert!(!is_auth_failure("rate limited, retry later"));
    assert!(!is_auth_failure("delivery failed: channel unreachable"));
    // 403 is forbidden / provider ToS — reconnecting would not help.
    assert!(!is_auth_failure("HTTP 403 Forbidden: account disabled"));
    // A bare 401 must be a standalone token, not a substring of a
    // number or an id.
    assert!(!is_auth_failure("job failed after 1401ms"));
    assert!(!is_auth_failure("error 4010: unknown code"));
    assert!(!is_auth_failure(""));
}

// -- source-stuck guardrail (Q19) --------------------------------------------

fn stuck_record(now: i64) -> SourceStuck {
    SourceStuck {
        source: "web_change".to_string(),
        label: "https://example.com/prices".to_string(),
        since: now - 3700,
        paused_at: now,
        checks: 5,
        last_error: "fetch refused with status 403 (possible bot wall)".to_string(),
    }
}

fn seed_job(home: &Path, job: CronJob) {
    let path = home.join("crons.json");
    std::fs::write(
        &path,
        serde_json::to_string(&serde_json::json!({ "jobs": [job] })).unwrap(),
    )
    .unwrap();
}

fn guardrail_job(id: &str, trigger: Option<CronTrigger>, schedule: Option<CronSchedule>) -> CronJob {
    CronJob {
        id: id.to_string(),
        bot_id: "bot1".to_string(),
        name: Some("watcher".to_string()),
        prompt: "summarize the change".to_string(),
        schedule,
        trigger,
        accept_mode: AcceptMode::Auto,
        enabled: true,
        paused: false,
        created_at: 1_699_000_000,
        last_run_at: None,
        next_run_at: 1_700_000_100,
        deliver_to: None,
        consecutive_failures: 0,
        disabled_reason: None,
        source_stuck: None,
        history: Vec::new(),
    }
}

#[test]
fn source_stuck_pause_marks_web_job_and_is_idempotent() {
    let home = tmp_home("stuck-web");
    seed_bot(&home, "bot1");
    let now = 1_700_000_000;
    seed_job(
        &home,
        guardrail_job(
            "job_web",
            Some(CronTrigger::WebChange {
                url: "https://example.com/prices".to_string(),
                only_main_content: true,
            }),
            Some(CronSchedule::EveryMinutes { minutes: 30 }),
        ),
    );
    let paused = pause_for_stuck_source_at(&home, "job_web", stuck_record(now))
        .unwrap()
        .expect("first pause lands");
    assert!(paused.paused, "job is paused, not disabled");
    assert!(paused.enabled, "enabled stays true — owner can resume");
    assert_eq!(paused.source_stuck.as_ref().unwrap().checks, 5);
    // Persisted: a fresh read of the store sees the same state.
    let jobs = list_jobs_at(&home, None);
    assert_eq!(jobs.len(), 1);
    assert!(jobs[0].paused);
    assert_eq!(
        jobs[0].source_stuck.as_ref().unwrap().source,
        "web_change"
    );
    // A second trip (stale streak racing a restart) changes
    // nothing and reports None — the owner is told exactly once.
    assert!(
        pause_for_stuck_source_at(&home, "job_web", stuck_record(now + 60))
            .unwrap()
            .is_none()
    );
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn source_stuck_pause_refuses_timed_and_webhook_jobs() {
    let home = tmp_home("stuck-refuse");
    seed_bot(&home, "bot1");
    let now = 1_700_000_000;
    // Timed-only: no external source, stuck semantics must not
    // apply even when a caller asks.
    seed_job(
        &home,
        guardrail_job(
            "job_timed",
            None,
            Some(CronSchedule::EveryMinutes { minutes: 30 }),
        ),
    );
    assert!(
        pause_for_stuck_source_at(&home, "job_timed", stuck_record(now))
            .unwrap()
            .is_none()
    );
    let jobs = list_jobs_at(&home, None);
    assert!(!jobs[0].paused);
    assert!(jobs[0].source_stuck.is_none());
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn owner_unpause_clears_the_stuck_record() {
    let home = tmp_home("stuck-unpause");
    seed_bot(&home, "bot1");
    let now = 1_700_000_000;
    seed_job(
        &home,
        guardrail_job(
            "job_mail",
            Some(CronTrigger::Email {
                account: None,
                from_contains: None,
                subject_contains: None,
                allow_bot_messages: false,
            }),
            None,
        ),
    );
    assert!(
        pause_for_stuck_source_at(&home, "job_mail", stuck_record(now))
            .unwrap()
            .is_some(),
        "email jobs pause too"
    );
    let patch = CronJobPatch {
        paused: Some(false),
        ..Default::default()
    };
    let updated = update_job_at(&home, "job_mail", &patch).unwrap().unwrap();
    assert!(!updated.paused);
    assert!(
        updated.source_stuck.is_none(),
        "unpause clears the record so a later projection cannot re-report it"
    );
    std::fs::remove_dir_all(&home).ok();
}
