//! Tests for Initiative-lite: config parsing, day-part windows,
//! signal projection from durable records, the planner's gates
//! (pending wins, day-part rate limit, dismiss memory), decisions,
//! and the file store's round-trip.

use super::*;
use crate::harness::subagent::JobStatus;
use crate::tools::cron::{AcceptMode, CronOutcome};

// A fixed "now": 2026-11-12 10:00 UTC. Day-part assertions use
// relative properties (same instant = same key; +7h crosses at
// least one 6-hour boundary) so they hold in any local timezone.
const NOW: i64 = 1_763_596_800;

fn sub_job(
    id: &str,
    status: JobStatus,
    parent_session: Option<&str>,
    finished_at: i64,
    result: Option<&str>,
    error: Option<&str>,
) -> SubagentJob {
    SubagentJob {
        id: id.to_string(),
        status,
        task_digest: format!("task {id}"),
        parent_session: parent_session.map(str::to_string),
        parent_bot_id: Some("bot_a".to_string()),
        ticket_id: None,
        started_at: finished_at - 60,
        updated_at: finished_at,
        finished_at: Some(finished_at),
        result: result.map(str::to_string),
        error: error.map(str::to_string),
        full_task: None,
        context: None,
        deliverable: None,
        resume_count: 0,
        was_boot_interrupted: false,
    }
}

fn cron_job(
    id: &str,
    last_status: CronOutcomeStatus,
    last_error: Option<&str>,
    last_run_at: i64,
    consecutive_failures: u32,
    disabled_reason: Option<&str>,
) -> CronJob {
    CronJob {
        id: id.to_string(),
        bot_id: "bot_a".to_string(),
        name: Some(format!("Routine {id}")),
        prompt: "do the thing".to_string(),
        schedule: None,
        trigger: None,
        accept_mode: AcceptMode::Auto,
        enabled: disabled_reason.is_none(),
        paused: false,
        created_at: last_run_at - 86_400,
        last_run_at: Some(last_run_at),
        next_run_at: 0,
        deliver_to: None,
        consecutive_failures,
        disabled_reason: disabled_reason.map(str::to_string),
        source_stuck: None,
        history: vec![CronOutcome {
            at: last_run_at,
            status: last_status,
            duration_ms: 10,
            reply_excerpt: None,
            error: last_error.map(str::to_string),
            delivery: None,
            trigger_source: None,
            ticket_id: None,
        }],
    }
}

fn signal(dedupe_key: &str, at: i64) -> Signal {
    Signal {
        kind: SuggestionKind::JobFailed,
        dedupe_key: dedupe_key.to_string(),
        title: format!("title {dedupe_key}"),
        detail: "detail".to_string(),
        prompt: "prompt".to_string(),
        at,
    }
}

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

#[test]
fn config_defaults_to_off_and_parses() {
    let (cfg, bad) = config_from_raw(None);
    assert!(!cfg.enabled, "global default must be OFF (opt-in)");
    assert!(!bad);
    let (cfg, bad) = config_from_raw(Some(r#"{"enabled":true}"#));
    assert!(cfg.enabled);
    assert!(!bad);
    let (cfg, bad) = config_from_raw(Some("not json"));
    assert!(!cfg.enabled, "unusable stored value falls back to default OFF");
    assert!(bad, "unusable value is reported, not swallowed");
}

#[test]
fn effective_enabled_prefers_bot_override() {
    let on = InitiativeConfig { enabled: true };
    let off = InitiativeConfig { enabled: false };
    assert!(effective_enabled(&on, None));
    assert!(!effective_enabled(&off, None));
    assert!(effective_enabled(&off, Some(true)), "owner may enable one bot");
    assert!(!effective_enabled(&on, Some(false)), "owner may silence one bot");
}

// ---------------------------------------------------------------------------
// Day-parts
// ---------------------------------------------------------------------------

#[test]
fn day_part_key_is_stable_within_a_window_and_rolls() {
    assert_eq!(day_part_key(NOW), day_part_key(NOW + 60));
    assert_ne!(
        day_part_key(NOW),
        day_part_key(NOW + 7 * 3600),
        "seven hours later is always a different day-part"
    );
    assert_ne!(day_part_key(NOW), day_part_key(NOW + 86_400 + 7 * 3600));
}

// ---------------------------------------------------------------------------
// Signal projection — subagent jobs
// ---------------------------------------------------------------------------

#[test]
fn failed_job_in_this_session_signals() {
    let jobs = vec![sub_job(
        "j1",
        JobStatus::Failed,
        Some("sess_1"),
        NOW - 100,
        None,
        Some(r#"{"status":"failed","summary":"disk full"}"#),
    )];
    let signals = signals_from_subagent_jobs(&jobs, "sess_1", NOW);
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].kind, SuggestionKind::JobFailed);
    assert_eq!(signals[0].dedupe_key, "job_failed:j1");
    assert!(signals[0].detail.contains("disk full"));
    assert!(signals[0].prompt.contains("j1"));
}

#[test]
fn job_from_another_session_does_not_signal_here() {
    let jobs = vec![sub_job(
        "j1",
        JobStatus::Failed,
        Some("sess_other"),
        NOW - 100,
        None,
        Some("dias"),
    )];
    assert!(signals_from_subagent_jobs(&jobs, "sess_1", NOW).is_empty());
    // A session-less job attaches to the asking conversation.
    let jobs = vec![sub_job("j2", JobStatus::Failed, None, NOW - 100, None, Some("x"))];
    assert_eq!(signals_from_subagent_jobs(&jobs, "sess_1", NOW).len(), 1);
}

#[test]
fn done_completed_is_quiet_partial_and_interrupted_signal() {
    let done = vec![sub_job(
        "j1",
        JobStatus::Done,
        Some("s"),
        NOW - 10,
        Some(r#"{"status":"completed","summary":"all good"}"#),
        None,
    )];
    assert!(signals_from_subagent_jobs(&done, "s", NOW).is_empty());

    let partial = vec![sub_job(
        "j2",
        JobStatus::Done,
        Some("s"),
        NOW - 10,
        Some(r#"{"status":"partial","summary":"half the files"}"#),
        None,
    )];
    let signals = signals_from_subagent_jobs(&partial, "s", NOW);
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].kind, SuggestionKind::JobPartial);
    assert!(signals[0].prompt.contains("PARTIALLY"));

    let interrupted = vec![sub_job("j3", JobStatus::Interrupted, Some("s"), NOW - 10, None, None)];
    let signals = signals_from_subagent_jobs(&interrupted, "s", NOW);
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].kind, SuggestionKind::JobInterrupted);
}

#[test]
fn running_and_stale_jobs_do_not_signal() {
    let running = vec![sub_job("j1", JobStatus::Running, Some("s"), NOW - 10, None, None)];
    assert!(signals_from_subagent_jobs(&running, "s", NOW).is_empty());
    let stale = vec![sub_job(
        "j2",
        JobStatus::Failed,
        Some("s"),
        NOW - SIGNAL_MAX_AGE_S - 1,
        None,
        Some("old"),
    )];
    assert!(signals_from_subagent_jobs(&stale, "s", NOW).is_empty());
}

// ---------------------------------------------------------------------------
// Signal projection — routines
// ---------------------------------------------------------------------------

#[test]
fn failing_routine_signals_only_in_the_canonical_dm() {
    let jobs = vec![cron_job(
        "r1",
        CronOutcomeStatus::Error,
        Some("provider 503"),
        NOW - 50,
        2,
        None,
    )];
    assert!(signals_from_cron_jobs(&jobs, "bot_a", "botchat_bot_a_x", NOW).is_empty());
    let signals = signals_from_cron_jobs(&jobs, "bot_a", "botmsg_bot_a", NOW);
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].kind, SuggestionKind::RoutineFailing);
    assert_eq!(
        signals[0].dedupe_key,
        format!("routine_failing:r1:{}", NOW - 50),
        "a NEW failure (new run time) is a new event"
    );
    assert!(signals[0].detail.contains("provider 503"));
    assert!(signals[0].detail.contains('2'));
}

#[test]
fn healthy_routine_is_quiet_and_auto_disabled_still_signals() {
    let ok = vec![cron_job("r1", CronOutcomeStatus::Ok, None, NOW - 50, 0, None)];
    assert!(signals_from_cron_jobs(&ok, "bot_a", "botmsg_bot_a", NOW).is_empty());
    let disabled = vec![cron_job(
        "r2",
        CronOutcomeStatus::Error,
        Some("nope"),
        NOW - 50,
        5,
        Some("auto-disabled after 5 consecutive failed runs"),
    )];
    let signals = signals_from_cron_jobs(&disabled, "bot_a", "botmsg_bot_a", NOW);
    assert_eq!(signals.len(), 1);
    assert!(signals[0].detail.contains("Auto-disabled"));
}

// Q6-B: an auth-class failure cards as a distinct RECONNECT
// signal — from the FIRST such run, not only at auto-disable —
// and never alongside the generic RoutineFailing card.

#[test]
fn auth_failure_routine_signals_reconnect_not_generic_failure() {
    let jobs = vec![cron_job(
        "r1",
        CronOutcomeStatus::Error,
        Some("Canva rejected the access token (401 Unauthorized) — reconnect the Canva connector"),
        NOW - 50,
        1,
        None,
    )];
    // Still the canonical DM only, like every bot-level signal.
    assert!(signals_from_cron_jobs(&jobs, "bot_a", "botchat_bot_a_x", NOW).is_empty());
    let signals = signals_from_cron_jobs(&jobs, "bot_a", "botmsg_bot_a", NOW);
    assert_eq!(signals.len(), 1, "one job yields exactly one signal");
    assert_eq!(signals[0].kind, SuggestionKind::RoutineReconnect);
    // The wire shape the desktop reads is the snake_case kind string.
    assert_eq!(
        serde_json::to_value(signals[0].kind).unwrap(),
        serde_json::json!("routine_reconnect")
    );
    assert_eq!(
        signals[0].dedupe_key,
        format!("routine_reconnect:r1:{}", NOW - 50)
    );
    assert!(signals[0].title.contains("reconnect"));
    assert!(signals[0].title.contains("Routine r1"));
    assert!(signals[0].detail.contains("Settings → Connectors"));
    assert!(signals[0].detail.contains("cannot succeed until you do"));
    assert!(signals[0].prompt.contains("reconnect"));
    assert!(signals[0].prompt.contains("Do not try to work around"));
}

#[test]
fn auth_failure_auto_disabled_reconnect_card_carries_the_reason() {
    let jobs = vec![cron_job(
        "r1",
        CronOutcomeStatus::Error,
        Some("google calendar token expired and no refresh token is stored — reconnect the connector"),
        NOW - 50,
        5,
        Some("auto-disabled after 5 consecutive failed runs (last error: token expired)"),
    )];
    let signals = signals_from_cron_jobs(&jobs, "bot_a", "botmsg_bot_a", NOW);
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].kind, SuggestionKind::RoutineReconnect);
    assert!(signals[0].detail.contains("Auto-disabled"));
    assert!(signals[0].prompt.contains("auto-disabled"));
}

#[test]
fn forbidden_failure_stays_a_generic_routine_failure() {
    let jobs = vec![cron_job(
        "r1",
        CronOutcomeStatus::Error,
        Some("HTTP 403 Forbidden: account disabled"),
        NOW - 50,
        3,
        None,
    )];
    let signals = signals_from_cron_jobs(&jobs, "bot_a", "botmsg_bot_a", NOW);
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].kind, SuggestionKind::RoutineFailing);
    assert_eq!(
        signals[0].dedupe_key,
        format!("routine_failing:r1:{}", NOW - 50)
    );
}

// ---------------------------------------------------------------------------
// Planner gates
// ---------------------------------------------------------------------------

#[test]
fn plan_creates_from_the_newest_signal_and_marks_the_day_part() {
    let data = InitiativeData::default();
    let signals = vec![signal("job_failed:old", NOW - 500), signal("job_failed:new", NOW - 5)];
    match plan(&data, "bot_a", "sess_1", &signals, NOW) {
        Plan::Create(suggestion, mark) => {
            assert_eq!(suggestion.dedupe_key, "job_failed:new");
            assert_eq!(suggestion.status, SuggestionStatus::Pending);
            assert_eq!(mark.day_part, day_part_key(NOW));
            assert_eq!(mark.bot_id, "bot_a");
        }
        _ => panic!("expected Create"),
    }
}

#[test]
fn plan_serves_the_pending_card_and_nothing_else() {
    let mut data = InitiativeData::default();
    let signals = vec![signal("job_failed:j1", NOW - 5)];
    let Plan::Create(suggestion, mark) = plan(&data, "bot_a", "sess_1", &signals, NOW) else {
        panic!("expected Create");
    };
    data.suggestions.push(suggestion.clone());
    data.surfaced.push(mark);
    // Even in a LATER day-part, the pending card is the one
    // suggestion until the owner decides it.
    let later = NOW + 86_400;
    match plan(&data, "bot_a", "sess_1", &signals, later) {
        Plan::Existing(existing) => assert_eq!(existing.id, suggestion.id),
        _ => panic!("expected Existing"),
    }
}

#[test]
fn plan_rate_limits_one_surfacing_per_day_part() {
    let mut data = InitiativeData::default();
    let signals = vec![signal("job_failed:j1", NOW - 5)];
    let Plan::Create(suggestion, mark) = plan(&data, "bot_a", "sess_1", &signals, NOW) else {
        panic!("expected Create");
    };
    data.suggestions.push(suggestion.clone());
    data.surfaced.push(mark);
    // Owner dismisses; a brand-new signal in the SAME day-part
    // must not surface — the slot is used.
    assert!(decide(&mut data, "bot_a", &suggestion.id, false, NOW + 10).is_some());
    let more = vec![signal("job_failed:j2", NOW - 1)];
    assert!(matches!(
        plan(&data, "bot_a", "sess_1", &more, NOW + 20),
        Plan::None
    ));
    // The next day-part may surface it.
    assert!(matches!(
        plan(&data, "bot_a", "sess_1", &more, NOW + 86_400),
        Plan::Create(..)
    ));
}

#[test]
fn dismissed_source_event_never_resurfaces() {
    let mut data = InitiativeData::default();
    let signals = vec![signal("job_failed:j1", NOW - 5)];
    let Plan::Create(suggestion, mark) = plan(&data, "bot_a", "sess_1", &signals, NOW) else {
        panic!("expected Create");
    };
    data.suggestions.push(suggestion.clone());
    data.surfaced.push(mark);
    assert!(decide(&mut data, "bot_a", &suggestion.id, false, NOW + 10).is_some());
    // Days later, same source event: still no card, ever.
    assert!(matches!(
        plan(&data, "bot_a", "sess_1", &signals, NOW + 3 * 86_400),
        Plan::None
    ));
}

#[test]
fn decide_is_scoped_and_terminal() {
    let mut data = InitiativeData::default();
    let signals = vec![signal("job_failed:j1", NOW - 5)];
    let Plan::Create(suggestion, mark) = plan(&data, "bot_a", "sess_1", &signals, NOW) else {
        panic!("expected Create");
    };
    data.suggestions.push(suggestion);
    data.surfaced.push(mark);
    let id = data.suggestions[0].id.clone();
    // Another bot cannot decide this card.
    assert!(decide(&mut data, "bot_b", &id, true, NOW).is_none());
    // Unknown id cannot be decided.
    assert!(decide(&mut data, "bot_a", "init_nope", true, NOW).is_none());
    // Accept records Accepted + decided_at…
    let decided = decide(&mut data, "bot_a", &id, true, NOW + 1).expect("decide");
    assert_eq!(decided.status, SuggestionStatus::Accepted);
    assert_eq!(decided.decided_at, Some(NOW + 1));
    // …and a decided card cannot be decided again.
    assert!(decide(&mut data, "bot_a", &id, false, NOW + 2).is_none());
}

// ---------------------------------------------------------------------------
// Store round-trip
// ---------------------------------------------------------------------------

#[test]
fn store_round_trips_through_disk() {
    let dir = tempfile::tempdir().unwrap();
    let mut data = InitiativeData::default();
    let signals = vec![signal("job_failed:j1", NOW - 5)];
    let Plan::Create(suggestion, mark) = plan(&data, "bot_a", "sess_1", &signals, NOW) else {
        panic!("expected Create");
    };
    data.suggestions.push(suggestion);
    data.surfaced.push(mark);
    save_data(dir.path(), &data).unwrap();
    let loaded = load_data(dir.path());
    assert_eq!(loaded, data);
    // Missing file = empty store.
    let empty_dir = tempfile::tempdir().unwrap();
    assert_eq!(load_data(empty_dir.path()), InitiativeData::default());
}

// ---------------------------------------------------------------------------
// P5: unfinished-work signals
// ---------------------------------------------------------------------------

fn session_plan(steps: &[(&str, &str)], updated_at: i64) -> crate::tools::plan::SessionPlan {
    crate::tools::plan::SessionPlan {
        steps: steps
            .iter()
            .map(|(text, status)| crate::tools::plan::PlanStep {
                text: text.to_string(),
                status: status.to_string(),
                error: None,
                turn_id: None,
            })
            .collect(),
        updated_at,
    }
}

#[test]
fn open_plan_signals_only_while_steps_are_open() {
    let now = 1_000_000;
    let plan = session_plan(&[("done step", "done"), ("open step", "pending")], now - 60);
    let signals = signals_from_open_plan(&plan, "sess_x", now);
    assert_eq!(signals.len(), 1);
    let s = &signals[0];
    assert_eq!(s.kind, SuggestionKind::PlanUnfinished);
    assert_eq!(
        s.dedupe_key,
        format!("plan_unfinished:sess_x:{}", now - 60),
        "the dedupe key pins the plan's own update time"
    );
    assert!(s.detail.contains("1/2 steps done"), "detail: {}", s.detail);
    assert!(s.prompt.contains("open step"));

    // All steps settled (done/blocked/failed): nothing is "left".
    let settled = session_plan(
        &[("a", "done"), ("b", "blocked"), ("c", "failed")],
        now - 60,
    );
    assert!(signals_from_open_plan(&settled, "sess_x", now).is_empty());
    // An empty plan never signals.
    let empty = session_plan(&[], now - 60);
    assert!(signals_from_open_plan(&empty, "sess_x", now).is_empty());
    // A long-abandoned plan (past the shared max age) stays quiet.
    let stale = session_plan(&[("x", "pending")], now - SIGNAL_MAX_AGE_S - 1);
    assert!(signals_from_open_plan(&stale, "sess_x", now).is_empty());
    // An in-progress step counts as open too.
    let live = session_plan(&[("x", "in_progress")], now - 60);
    assert_eq!(signals_from_open_plan(&live, "sess_x", now).len(), 1);
}

#[test]
fn runner_pause_signals_only_in_the_canonical_dm() {
    let now = 1_000_000;
    let facts = vec![
        (
            "bot_a".to_string(),
            RunnerPauseFact {
                reason: "payment".to_string(),
                since: now - 120,
                goal_title: "Buy the domain".to_string(),
            },
        ),
        (
            "bot_b".to_string(),
            RunnerPauseFact {
                reason: "budget".to_string(),
                since: now - 60,
                goal_title: "Other bot's goal".to_string(),
            },
        ),
    ];
    // In bot_a's canonical DM: bot_a's payment pause cards.
    let signals = signals_from_goal_runner_pauses(&facts, "bot_a", "botmsg_bot_a", now);
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].kind, SuggestionKind::GoalRunnerPaused);
    assert!(signals[0].title.contains("payment"), "title: {}", signals[0].title);
    assert_eq!(
        signals[0].dedupe_key,
        format!("goal_runner_paused:bot_a:payment:{}", now - 120)
    );
    // Any other conversation of the same bot: quiet (bot-level
    // signals live in the canonical DM only).
    assert!(signals_from_goal_runner_pauses(&facts, "bot_a", "sess_other", now).is_empty());
    // bot_b sees its own budget pause, with the budget wording.
    let signals = signals_from_goal_runner_pauses(&facts, "bot_b", "botmsg_bot_b", now);
    assert_eq!(signals.len(), 1);
    assert!(signals[0].title.contains("budget"), "title: {}", signals[0].title);
    // A stale episode (past the max age) stays quiet.
    let stale = vec![(
        "bot_a".to_string(),
        RunnerPauseFact {
            reason: "payment".to_string(),
            since: now - SIGNAL_MAX_AGE_S - 1,
            goal_title: "Old".to_string(),
        },
    )];
    assert!(signals_from_goal_runner_pauses(&stale, "bot_a", "botmsg_bot_a", now).is_empty());
}

#[test]
fn runner_challenge_pause_cards_with_challenge_wording() {
    let now = 1_000_000;
    let facts = vec![(
        "bot_a".to_string(),
        RunnerPauseFact {
            reason: "challenge".to_string(),
            since: now - 90,
            goal_title: "Research the market".to_string(),
        },
    )];
    let signals = signals_from_goal_runner_pauses(&facts, "bot_a", "botmsg_bot_a", now);
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].kind, SuggestionKind::GoalRunnerPaused);
    assert!(
        signals[0].title.contains("human check"),
        "title: {}",
        signals[0].title
    );
    assert!(
        signals[0].detail.contains("CAPTCHA"),
        "detail: {}",
        signals[0].detail
    );
    assert_eq!(
        signals[0].dedupe_key,
        format!("goal_runner_paused:bot_a:challenge:{}", now - 90)
    );
    // Not in any other conversation, not for any other bot.
    assert!(signals_from_goal_runner_pauses(&facts, "bot_a", "sess_other", now).is_empty());
    assert!(signals_from_goal_runner_pauses(&facts, "bot_b", "botmsg_bot_b", now).is_empty());
}

#[test]
fn long_run_challenge_block_cards_once_per_run() {
    let now = 1_000_000;
    let facts = vec![
        (
            "bot_a".to_string(),
            LongRunChallengeFact {
                run_id: "lrun_1".to_string(),
                task: "Reorganize the downloads folder".to_string(),
                ended_at: now - 300,
            },
        ),
        (
            "bot_b".to_string(),
            LongRunChallengeFact {
                run_id: "lrun_2".to_string(),
                task: "Other bot's task".to_string(),
                ended_at: now - 300,
            },
        ),
    ];
    let signals =
        signals_from_long_run_challenge_blocks(&facts, "bot_a", "botmsg_bot_a", now);
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].kind, SuggestionKind::RunBlockedOnChallenge);
    assert_eq!(
        signals[0].dedupe_key,
        "long_run_challenge_blocked:bot_a:lrun_1"
    );
    assert!(signals[0].detail.contains("unfinished"), "detail: {}", signals[0].detail);
    // Canonical DM only; the other bot's run never leaks in.
    assert!(signals_from_long_run_challenge_blocks(&facts, "bot_a", "sess_x", now).is_empty());
    // Past the recency window the block is history, not a card.
    let stale = vec![(
        "bot_a".to_string(),
        LongRunChallengeFact {
            run_id: "lrun_old".to_string(),
            task: "Ancient task".to_string(),
            ended_at: now - SIGNAL_MAX_AGE_S - 1,
        },
    )];
    assert!(
        signals_from_long_run_challenge_blocks(&stale, "bot_a", "botmsg_bot_a", now)
            .is_empty()
    );
}

// ---------------------------------------------------------------------------
// Signal projection — Primary Bot P3 (tier-A: DM done + repeat timeouts)
// ---------------------------------------------------------------------------

fn primary_dm(
    sender: &str,
    dm_id: &str,
    to_bot_id: &str,
    status: &str,
    created_at: i64,
) -> (String, PrimaryDmFact) {
    (
        sender.to_string(),
        PrimaryDmFact {
            dm_id: dm_id.to_string(),
            to_bot_id: to_bot_id.to_string(),
            to_bot_name: format!("Bot {to_bot_id}"),
            task: format!("task for {dm_id}"),
            status: status.to_string(),
            created_at,
        },
    )
}

#[test]
fn primary_dm_done_signals_for_terminal_dms_only() {
    let now = NOW;
    let facts = vec![
        primary_dm("bot_p", "dm_1", "bot_b", "replied", now - 100),
        primary_dm("bot_p", "dm_2", "bot_c", "timeout", now - 200),
        primary_dm("bot_p", "dm_3", "bot_d", "failed", now - 300),
        primary_dm("bot_p", "dm_4", "bot_e", "pending", now - 50),
        // Another bot's sent DM is not the primary's delegation.
        primary_dm("bot_x", "dm_5", "bot_b", "replied", now - 100),
    ];
    let signals = signals_from_primary_dm_done(&facts, "bot_p", "botmsg_bot_p", now);
    assert_eq!(signals.len(), 3, "terminal only, own sends only");
    let keys: Vec<&str> = signals.iter().map(|s| s.dedupe_key.as_str()).collect();
    assert!(keys.contains(&"primary_dm_done:dm_1"));
    assert!(keys.contains(&"primary_dm_done:dm_2"));
    assert!(keys.contains(&"primary_dm_done:dm_3"));
    assert!(signals
        .iter()
        .all(|s| s.kind == SuggestionKind::PrimaryDmDone));
    let replied = signals
        .iter()
        .find(|s| s.dedupe_key == "primary_dm_done:dm_1")
        .unwrap();
    assert!(replied.title.contains("Bot bot_b"), "title: {}", replied.title);
    assert!(replied.detail.contains("got a reply"), "detail: {}", replied.detail);
    assert!(replied.prompt.contains("Bot bot_b"), "prompt: {}", replied.prompt);
    let timed_out = signals
        .iter()
        .find(|s| s.dedupe_key == "primary_dm_done:dm_2")
        .unwrap();
    assert!(
        timed_out.detail.contains("timed out with no reply"),
        "detail: {}",
        timed_out.detail
    );
}

#[test]
fn primary_dm_done_is_canonical_only_and_recency_bounded() {
    let now = NOW;
    let facts = vec![primary_dm("bot_p", "dm_1", "bot_b", "replied", now - 100)];
    // Bot-level signal: any other conversation of the primary is quiet.
    assert!(signals_from_primary_dm_done(&facts, "bot_p", "sess_other", now).is_empty());
    assert!(
        signals_from_primary_dm_done(&facts, "bot_p", "botmsg_bot_p_extra", now).is_empty()
    );
    // The bot itself as another bot's session: quiet (facts are the
    // primary's sends; the evaluating bot is not the sender).
    assert!(signals_from_primary_dm_done(&facts, "bot_b", "botmsg_bot_b", now).is_empty());
    // Past the shared max age the finished DM is history, not a card.
    let stale = vec![primary_dm(
        "bot_p",
        "dm_old",
        "bot_b",
        "replied",
        now - SIGNAL_MAX_AGE_S - 1,
    )];
    assert!(signals_from_primary_dm_done(&stale, "bot_p", "botmsg_bot_p", now).is_empty());
    // A future-dated row (clock skew) never signals.
    let future = vec![primary_dm("bot_p", "dm_f", "bot_b", "replied", now + 60)];
    assert!(signals_from_primary_dm_done(&future, "bot_p", "botmsg_bot_p", now).is_empty());
}

#[test]
fn primary_dm_timeouts_need_two_strikes_on_one_teammate() {
    let now = NOW;
    // One strike: quiet.
    let one = vec![primary_dm("bot_p", "dm_1", "bot_b", "timeout", now - 100)];
    assert!(signals_from_primary_dm_timeouts(&one, "bot_p", "botmsg_bot_p", now).is_empty());
    // Two strikes split across two teammates: quiet.
    let split = vec![
        primary_dm("bot_p", "dm_1", "bot_b", "timeout", now - 100),
        primary_dm("bot_p", "dm_2", "bot_c", "timeout", now - 90),
    ];
    assert!(signals_from_primary_dm_timeouts(&split, "bot_p", "botmsg_bot_p", now).is_empty());
    // Replies and failures are not strikes.
    let mixed = vec![
        primary_dm("bot_p", "dm_1", "bot_b", "timeout", now - 100),
        primary_dm("bot_p", "dm_2", "bot_b", "replied", now - 90),
        primary_dm("bot_p", "dm_3", "bot_b", "failed", now - 80),
    ];
    assert!(signals_from_primary_dm_timeouts(&mixed, "bot_p", "botmsg_bot_p", now).is_empty());
    // Another sender's strikes never count toward the primary's map.
    let foreign = vec![
        primary_dm("bot_x", "dm_1", "bot_b", "timeout", now - 100),
        primary_dm("bot_x", "dm_2", "bot_b", "timeout", now - 90),
    ];
    assert!(
        signals_from_primary_dm_timeouts(&foreign, "bot_p", "botmsg_bot_p", now).is_empty()
    );
    // Two strikes on one teammate: exactly one signal, keyed by the
    // SECOND (newest) strike of the pair (design Q17).
    let two = vec![
        primary_dm("bot_p", "dm_1", "bot_b", "timeout", now - 500),
        primary_dm("bot_p", "dm_2", "bot_b", "timeout", now - 100),
    ];
    let signals = signals_from_primary_dm_timeouts(&two, "bot_p", "botmsg_bot_p", now);
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].kind, SuggestionKind::PrimaryDmTimeouts);
    assert_eq!(signals[0].dedupe_key, "primary_dm_timeouts:bot_b:dm_2");
    assert!(signals[0].title.contains("Bot bot_b"), "title: {}", signals[0].title);
    assert!(signals[0].detail.contains("2 times"), "detail: {}", signals[0].detail);
    assert_eq!(signals[0].at, now - 100);
    // Canonical DM only.
    assert!(signals_from_primary_dm_timeouts(&two, "bot_p", "sess_x", now).is_empty());
}

#[test]
fn primary_dm_timeouts_window_and_episode_progression() {
    let now = NOW;
    // Two strikes but the older fell out of the 7-day window: quiet.
    let spread = vec![
        primary_dm("bot_p", "dm_old", "bot_b", "timeout", now - SIGNAL_MAX_AGE_S - 1),
        primary_dm("bot_p", "dm_new", "bot_b", "timeout", now - 100),
    ];
    assert!(
        signals_from_primary_dm_timeouts(&spread, "bot_p", "botmsg_bot_p", now).is_empty()
    );
    // Episode progression: strikes 1+2 card keyed by dm_2; once that
    // card is decided, a THIRD strike re-keys the episode to dm_3 —
    // a new dedupe key, so the planner may card again (next
    // day-part / later evaluation), while strikes 1+2 alone keep
    // producing the OLD key and stay decided.
    let mut data = InitiativeData::default();
    let facts12 = vec![
        primary_dm("bot_p", "dm_1", "bot_b", "timeout", now - 500),
        primary_dm("bot_p", "dm_2", "bot_b", "timeout", now - 100),
    ];
    let signals = signals_from_primary_dm_timeouts(&facts12, "bot_p", "botmsg_bot_p", now);
    let created = match plan(&data, "bot_p", "botmsg_bot_p", &signals, now) {
        Plan::Create(s, mark) => {
            data.suggestions.push(s.clone());
            data.surfaced.push(mark);
            s
        }
        _ => panic!("the first timeout episode must materialize a card"),
    };
    assert_eq!(created.dedupe_key, "primary_dm_timeouts:bot_b:dm_2");
    decide(&mut data, "bot_p", &created.id, false, now + 10)
        .expect("the episode card must be decidable");
    // Same two strikes, later day: the old key is remembered forever.
    let later = now + 2 * 86_400;
    let signals = signals_from_primary_dm_timeouts(&facts12, "bot_p", "botmsg_bot_p", later);
    match plan(&data, "bot_p", "botmsg_bot_p", &signals, later) {
        Plan::None => {}
        _ => panic!("a decided timeout episode must never resurface"),
    }
    // A third strike (fresh, in-window at the later time) opens a
    // NEW episode keyed by dm_3.
    let facts123 = vec![
        primary_dm("bot_p", "dm_2", "bot_b", "timeout", now - 100),
        primary_dm("bot_p", "dm_3", "bot_b", "timeout", later - 60),
    ];
    let signals = signals_from_primary_dm_timeouts(&facts123, "bot_p", "botmsg_bot_p", later);
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].dedupe_key, "primary_dm_timeouts:bot_b:dm_3");
    match plan(&data, "bot_p", "botmsg_bot_p", &signals, later) {
        Plan::Create(s, _) => assert_eq!(s.dedupe_key, "primary_dm_timeouts:bot_b:dm_3"),
        _ => panic!("a new timeout episode must be able to card again"),
    }
}

#[test]
fn primary_dm_done_card_fires_at_most_once_per_dm() {
    // The §7-P3 acceptance shape: a DM-done card materializes once;
    // after ANY decision the same DM never produces a card again,
    // however often the signal is re-evaluated (dismiss memory is
    // the dedupe key, remembered forever).
    let now = NOW;
    let facts = vec![primary_dm("bot_p", "dm_1", "bot_b", "replied", now - 100)];
    let signals = signals_from_primary_dm_done(&facts, "bot_p", "botmsg_bot_p", now);
    let mut data = InitiativeData::default();
    let created = match plan(&data, "bot_p", "botmsg_bot_p", &signals, now) {
        Plan::Create(s, mark) => {
            data.suggestions.push(s.clone());
            data.surfaced.push(mark);
            s
        }
        _ => panic!("the DM-done signal must materialize a card"),
    };
    assert_eq!(created.kind, SuggestionKind::PrimaryDmDone);
    assert_eq!(created.dedupe_key, "primary_dm_done:dm_1");
    // While pending, the planner serves the SAME card, never a twin.
    match plan(&data, "bot_p", "botmsg_bot_p", &signals, now + 30) {
        Plan::Existing(s) => assert_eq!(s.id, created.id),
        _ => panic!("a pending DM-done card must be served as-is"),
    }
    decide(&mut data, "bot_p", &created.id, true, now + 60)
        .expect("the card must be decidable");
    // Accepted or dismissed alike: decided is forever (a later
    // day-part does not resurrect it).
    match plan(&data, "bot_p", "botmsg_bot_p", &signals, now + 86_400) {
        Plan::None => {}
        _ => panic!("a decided DM-done event must never resurface"),
    }
    // The kind serializes snake_case like the existing kinds.
    assert_eq!(created.view()["kind"], "primary_dm_done");
}

#[test]
fn new_kinds_ride_the_planner_and_stay_decided() {
    // Both new signals flow through the same planner discipline:
    // one card materializes, and once dismissed the same durable
    // event never resurfaces.
    let now = 1_000_000;
    let mut data = InitiativeData::default();
    let open_plan = session_plan(&[("open step", "pending")], now - 60);
    let signals = signals_from_open_plan(&open_plan, "sess_x", now);
    let created = match plan(&data, "bot_a", "sess_x", &signals, now) {
        Plan::Create(s, mark) => {
            data.suggestions.push(s.clone());
            data.surfaced.push(mark);
            s
        }
        _ => panic!("the open-plan signal must materialize a card"),
    };
    assert_eq!(created.kind, SuggestionKind::PlanUnfinished);
    let decided = decide(&mut data, "bot_a", &created.id, false, now + 10)
        .expect("the card must be decidable");
    assert_eq!(decided.status, SuggestionStatus::Dismissed);
    match plan(&data, "bot_a", "sess_x", &signals, now + 20) {
        Plan::None => {}
        _ => panic!("a dismissed plan event must never resurface"),
    }
    // The kind serializes snake_case like the existing kinds.
    let view = created.view();
    assert_eq!(view["kind"], "plan_unfinished");
}
