//! Cron tools — scheduled jobs for bots.
//!
//! A cron job tells a bot to run a prompt on a schedule without a
//! human message triggering it: `cron_add` creates one, `cron_list`
//! shows them, `cron_remove` deletes one. Jobs persist at
//! `$BOOM_HOME/crons.json`:
//! `{ "jobs": [{id, bot_id, name?, prompt, schedule, enabled,
//! created_at, last_run_at, next_run_at, deliver_to?,
//! consecutive_failures, disabled_reason?, history}] }` (times are
//! epoch seconds).
//!
//! Exactly three schedule kinds in v1:
//! `{ "kind": "every_minutes", "minutes": N }`,
//! `{ "kind": "daily_at", "time": "HH:MM" }` and
//! `{ "kind": "weekly_at", "weekdays": [1..7], "time": "HH:MM" }`
//! (server-local wall time; weekdays are 1 = Monday … 7 = Sunday).
//! No cron-expression syntax, no per-job timezone.
//!
//! Guardrails (borrowed from the OpenBot study):
//! * intervals below [`MIN_INTERVAL_MINUTES`] are rejected at add
//!   time — a bot must not hammer its provider every minute;
//! * at most [`MAX_ACTIVE_JOBS_PER_BOT`] enabled jobs per bot;
//! * after [`MAX_CONSECUTIVE_FAILURES`] failed runs in a row a job
//!   auto-disables itself, with the reason recorded on the job.
//!
//! Every fired run records a [`CronOutcome`] (status, duration,
//! reply excerpt / error, delivery result) in the job's bounded
//! `history` (last [`MAX_OUTCOME_HISTORY`] runs), so `cron_list`
//! shows what a job has actually been doing — not just its schedule.
//!
//! A job may carry `deliver_to` (`"<channel>:<chat_id>"`, e.g.
//! `"telegram:12345"`): after a successful run the reply is also
//! sent to that channel chat through the channel runner's send
//! path. An unresolvable target is recorded in the outcome, never
//! treated as a crash.
//!
//! The firing loop itself lives in `crate::server::cron` (it needs the
//! server state to run bot turns). This module owns the data model,
//! the file format, and the pure next-run computation both sides use.
//! Missed runs collapse: the next run is always recomputed from
//! *now*, never caught up one-by-one.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{req_str, Tool, ToolError};
use crate::server::state::{boom_home_dir, now_epoch};
use crate::storage::Storage;

/// Serializes read-modify-write cycles on `crons.json` inside this
/// process (tool calls vs. the scheduler's mark-fired step). The file
/// itself stays the cross-restart source of truth.
static FILE_LOCK: Mutex<()> = Mutex::new(());

/// Minimum `every_minutes` interval accepted at add time.
pub const MIN_INTERVAL_MINUTES: u32 = 5;
/// Maximum enabled jobs for one bot; adds beyond this are rejected.
pub const MAX_ACTIVE_JOBS_PER_BOT: usize = 10;
/// Failed runs in a row after which a job auto-disables itself.
pub const MAX_CONSECUTIVE_FAILURES: u32 = 5;
/// Outcomes kept per job (newest last); older ones drop off.
pub const MAX_OUTCOME_HISTORY: usize = 20;
/// Reply excerpts stored in an outcome are cut to this many chars.
pub const REPLY_EXCERPT_CHARS: usize = 200;

/// Channels a `deliver_to` target may name — exactly the set the
/// channel runner's send path can deliver through.
pub const DELIVERABLE_CHANNELS: &[&str] = &[
    "telegram",
    "discord",
    "messenger",
    "slack",
    "whatsapp",
    "line",
    "zalo",
];

/// How one fired run ended.
///
/// `Busy` (the bot was mid-turn) and `Skipped` (no provider
/// configured) are *neutral* for the consecutive-failure counter:
/// they neither increment it (the job itself did nothing wrong)
/// nor reset it (nothing succeeded). A run whose bot was deleted
/// is recorded as `Error` instead, so orphan jobs count toward
/// auto-disable and clean themselves up.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CronOutcomeStatus {
    Ok,
    Error,
    Busy,
    Skipped,
}

/// One recorded run of a job, persisted in the job's `history`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CronOutcome {
    /// Epoch seconds when the run finished.
    pub at: i64,
    pub status: CronOutcomeStatus,
    /// Wall-clock duration of the bot turn, in milliseconds.
    pub duration_ms: u64,
    /// Start of the bot's reply (Ok runs only), cut to
    /// [`REPLY_EXCERPT_CHARS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_excerpt: Option<String>,
    /// Failure / skip detail (Error, Busy, Skipped runs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Delivery result when the job has `deliver_to`: `"sent"`,
    /// `"failed: …"` or `"skipped: …"`. Absent when the job has no
    /// target or the turn produced no reply to deliver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CronSchedule {
    EveryMinutes { minutes: u32 },
    DailyAt { time: String },
    /// Fire at `time` on each listed weekday (1 = Monday … 7 = Sunday).
    WeeklyAt { weekdays: Vec<u8>, time: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CronJob {
    pub id: String,
    pub bot_id: String,
    /// Human-given routine name (desktop Routines panel). Bots creating
    /// jobs through the cron tools leave it unset; listings fall back
    /// to the prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub prompt: String,
    pub schedule: CronSchedule,
    pub enabled: bool,
    /// Epoch seconds.
    pub created_at: i64,
    /// Epoch seconds of the last fired run, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<i64>,
    /// Epoch seconds of the next scheduled fire.
    pub next_run_at: i64,
    /// Optional delivery target `"<channel>:<chat_id>"`: after a
    /// successful run the reply is also sent to that channel chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver_to: Option<String>,
    /// Failed runs in a row (reset by a success; Busy/Skipped runs
    /// are neutral). Reaching [`MAX_CONSECUTIVE_FAILURES`]
    /// auto-disables the job.
    #[serde(default)]
    pub consecutive_failures: u32,
    /// Why the job was auto-disabled, when it was. Cleared never —
    /// the job stays disabled until a human removes/re-adds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
    /// Bounded run history, oldest first, capped at
    /// [`MAX_OUTCOME_HISTORY`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<CronOutcome>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct CronFile {
    #[serde(default)]
    jobs: Vec<CronJob>,
}

pub fn crons_path() -> PathBuf {
    boom_home_dir().join("crons.json")
}

fn load_jobs_at(path: &Path) -> Vec<CronJob> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<CronFile>(&s).ok())
        .map(|f| f.jobs)
        .unwrap_or_default()
}

/// Atomic save: write a sibling temp file, then rename over the
/// target, so a crash mid-write never leaves a torn `crons.json`.
fn save_jobs_at(path: &Path, jobs: &[CronJob]) -> Result<(), ToolError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_string_pretty(&CronFile { jobs: jobs.to_vec() })
        .map_err(|e| ToolError::Other(format!("cron encode: {e}")))?;
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "crons.json".to_string());
    let tmp = path.with_file_name(format!("{file_name}.tmp"));
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Parse a strict `HH:MM` wall-clock time (hour 0–23, minute 0–59;
/// the hour may be one or two digits, the minute must be two).
pub fn parse_hhmm(s: &str) -> Option<(u32, u32)> {
    let (h, m) = s.trim().split_once(':')?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 {
        return None;
    }
    let hh: u32 = h.parse().ok()?;
    let mm: u32 = m.parse().ok()?;
    if hh > 23 || mm > 59 {
        return None;
    }
    Some((hh, mm))
}

/// The next fire time strictly after `base` (epoch seconds). Pure:
/// the same inputs always give the same answer.
///
/// * interval — `base + minutes` (the caller passes the last run, the
///   creation time, or *now* when collapsing missed runs);
/// * daily — the next local occurrence of `HH:MM` after `base`
///   (today if still ahead, otherwise tomorrow).
pub fn next_run_after(schedule: &CronSchedule, base: i64) -> i64 {
    match schedule {
        CronSchedule::EveryMinutes { minutes } => base + i64::from(*minutes) * 60,
        CronSchedule::DailyAt { time } => {
            let (hh, mm) = parse_hhmm(time).unwrap_or((0, 0));
            next_daily_after(base, hh, mm)
        }
        CronSchedule::WeeklyAt { weekdays, time } => {
            let (hh, mm) = parse_hhmm(time).unwrap_or((0, 0));
            next_weekly_after(base, weekdays, hh, mm)
        }
    }
}

/// The next local `HH:MM` strictly after `base` whose weekday
/// (1 = Monday … 7 = Sunday) is in `weekdays`. An empty weekday set
/// never matches inside the 8-day scan window and falls back to
/// +7 days so a malformed job still fires roughly weekly instead of
/// spinning.
fn next_weekly_after(base: i64, weekdays: &[u8], hh: u32, mm: u32) -> i64 {
    use chrono::{Datelike, Local, TimeZone};
    let base_local = match Local.timestamp_opt(base, 0) {
        chrono::LocalResult::Single(dt) => dt,
        _ => return base + 7 * 86_400,
    };
    let today = base_local.date_naive();
    for add in 0..=7 {
        let date = today + chrono::Days::new(add);
        let weekday = (date.weekday().num_days_from_monday() + 1) as u8;
        if !weekdays.contains(&weekday) {
            continue;
        }
        if let Some(naive) = date.and_hms_opt(hh, mm, 0) {
            if let chrono::LocalResult::Single(ts) = Local.from_local_datetime(&naive) {
                let epoch = ts.timestamp();
                if epoch > base {
                    return epoch;
                }
            }
        }
    }
    base + 7 * 86_400
}

fn next_daily_after(base: i64, hh: u32, mm: u32) -> i64 {
    use chrono::{Local, TimeZone};
    let base_local = match Local.timestamp_opt(base, 0) {
        chrono::LocalResult::Single(dt) => dt,
        _ => return base + 86_400,
    };
    let today = base_local.date_naive();
    for add in 0..=1 {
        let date = today + chrono::Days::new(add);
        if let Some(naive) = date.and_hms_opt(hh, mm, 0) {
            if let chrono::LocalResult::Single(ts) = Local.from_local_datetime(&naive) {
                let epoch = ts.timestamp();
                if epoch > base {
                    return epoch;
                }
            }
        }
    }
    // Wall time fell into a DST gap on both candidate days — fall
    // back to a plain +24h so the job still fires roughly on time.
    base + 86_400
}

/// Validate a schedule object from tool args and normalize it
/// (times are stored zero-padded; weekly weekday lists are stored
/// sorted and deduplicated). Public so the HTTP routes validate
/// schedules exactly the way the cron tools do.
pub fn parse_schedule(v: &Value) -> Result<CronSchedule, ToolError> {
    let obj = v
        .as_object()
        .ok_or_else(|| ToolError::InvalidArgs("schedule must be an object".into()))?;
    match obj.get("kind").and_then(Value::as_str) {
        Some("every_minutes") => {
            let minutes = obj
                .get("minutes")
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    ToolError::InvalidArgs("schedule.minutes is required".into())
                })?;
            if minutes < u64::from(MIN_INTERVAL_MINUTES) {
                return Err(ToolError::InvalidArgs(format!(
                    "schedule.minutes must be at least {MIN_INTERVAL_MINUTES} \
                     (minimum cron interval)"
                )));
            }
            let minutes = u32::try_from(minutes).map_err(|_| {
                ToolError::InvalidArgs("schedule.minutes is too large".into())
            })?;
            Ok(CronSchedule::EveryMinutes { minutes })
        }
        Some("daily_at") => {
            let time = obj
                .get("time")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs("schedule.time is required".into()))?;
            let (hh, mm) = parse_hhmm(time).ok_or_else(|| {
                ToolError::InvalidArgs(format!(
                    "schedule.time must be HH:MM (00:00–23:59), got '{time}'"
                ))
            })?;
            Ok(CronSchedule::DailyAt {
                time: format!("{hh:02}:{mm:02}"),
            })
        }
        Some("weekly_at") => {
            let raw_days = obj
                .get("weekdays")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    ToolError::InvalidArgs("schedule.weekdays is required".into())
                })?;
            let mut weekdays: Vec<u8> = Vec::new();
            for d in raw_days {
                let n = d.as_u64().ok_or_else(|| {
                    ToolError::InvalidArgs(
                        "schedule.weekdays must be numbers 1 (Mon) – 7 (Sun)".into(),
                    )
                })?;
                if !(1..=7).contains(&n) {
                    return Err(ToolError::InvalidArgs(format!(
                        "schedule.weekdays entries must be 1 (Mon) – 7 (Sun), got {n}"
                    )));
                }
                let n = n as u8;
                if !weekdays.contains(&n) {
                    weekdays.push(n);
                }
            }
            if weekdays.is_empty() {
                return Err(ToolError::InvalidArgs(
                    "schedule.weekdays must list at least one day".into(),
                ));
            }
            weekdays.sort_unstable();
            let time = obj
                .get("time")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs("schedule.time is required".into()))?;
            let (hh, mm) = parse_hhmm(time).ok_or_else(|| {
                ToolError::InvalidArgs(format!(
                    "schedule.time must be HH:MM (00:00–23:59), got '{time}'"
                ))
            })?;
            Ok(CronSchedule::WeeklyAt {
                weekdays,
                time: format!("{hh:02}:{mm:02}"),
            })
        }
        _ => Err(ToolError::InvalidArgs(
            "schedule.kind must be 'every_minutes', 'daily_at' or 'weekly_at'".into(),
        )),
    }
}

/// Split a `deliver_to` target into `(channel, chat_id)`. Pure
/// shape check only — whether the channel is actually configured
/// is decided at delivery time (and recorded in the outcome).
pub fn parse_deliver_target(target: &str) -> Option<(&str, &str)> {
    let (channel, chat_id) = target.trim().split_once(':')?;
    if channel.is_empty() || chat_id.trim().is_empty() {
        return None;
    }
    Some((channel, chat_id))
}

/// Validate a `deliver_to` argument for storage: must be
/// `"<channel>:<chat_id>"` with a channel the send path supports.
/// Returns the trimmed target to persist.
fn validate_deliver_to(raw: &str) -> Result<String, ToolError> {
    let target = raw.trim();
    let (channel, _) = parse_deliver_target(target).ok_or_else(|| {
        ToolError::InvalidArgs(format!(
            "deliver_to must look like '<channel>:<chat_id>' (e.g. 'telegram:12345'), \
             got '{raw}'"
        ))
    })?;
    if !DELIVERABLE_CHANNELS.contains(&channel) {
        return Err(ToolError::InvalidArgs(format!(
            "deliver_to channel '{channel}' is not supported (one of: {})",
            DELIVERABLE_CHANNELS.join(", ")
        )));
    }
    Ok(target.to_string())
}

/// Does this bot exist in the store the routes use? Reads the same
/// SQLite database (`$BOOM_HOME/boom.db`) via [`Storage`], exactly
/// like `session_search`. A missing database means no bots exist.
fn bot_exists(home: &Path, bot_id: &str) -> Result<bool, ToolError> {
    let db_path = home.join("boom.db");
    if !db_path.exists() {
        return Ok(false);
    }
    let storage = Storage::open(&db_path)
        .map_err(|e| ToolError::Other(format!("bot store open failed: {e}")))?;
    storage
        .bots()
        .get(bot_id)
        .map(|b| b.is_some())
        .map_err(|e| ToolError::Other(format!("bot lookup failed: {e}")))
}

fn new_job_id() -> String {
    let uuid = uuid::Uuid::new_v4().simple().to_string();
    format!("cron_{}", &uuid[..12])
}

/// Create + persist a job for an existing bot. `now` is injected so
/// tests (and the scheduler) control the clock.
///
/// Enforces the guardrails for every caller (not just the tool):
/// the interval floor, the per-bot active-job cap, and a
/// well-formed `deliver_to` when one is given.
pub fn add_job_at(
    home: &Path,
    bot_id: &str,
    prompt: &str,
    schedule: CronSchedule,
    deliver_to: Option<&str>,
    now: i64,
) -> Result<CronJob, ToolError> {
    add_job_named_at(home, bot_id, None, prompt, schedule, deliver_to, now)
}

/// [`add_job_at`] with an optional human-given routine name (the
/// desktop Routines panel collects one; the cron tools do not).
#[allow(clippy::too_many_arguments)]
pub fn add_job_named_at(
    home: &Path,
    bot_id: &str,
    name: Option<&str>,
    prompt: &str,
    schedule: CronSchedule,
    deliver_to: Option<&str>,
    now: i64,
) -> Result<CronJob, ToolError> {
    if let CronSchedule::EveryMinutes { minutes } = &schedule {
        if *minutes < MIN_INTERVAL_MINUTES {
            return Err(ToolError::InvalidArgs(format!(
                "schedule.minutes must be at least {MIN_INTERVAL_MINUTES} \
                 (minimum cron interval)"
            )));
        }
    }
    let deliver_to = match deliver_to {
        Some(raw) if !raw.trim().is_empty() => Some(validate_deliver_to(raw)?),
        _ => None,
    };
    if !bot_exists(home, bot_id)? {
        return Err(ToolError::NotFound(format!("unknown bot_id: '{bot_id}'")));
    }
    let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = home.join("crons.json");
    let mut jobs = load_jobs_at(&path);
    let active = jobs
        .iter()
        .filter(|j| j.bot_id == bot_id && j.enabled)
        .count();
    if active >= MAX_ACTIVE_JOBS_PER_BOT {
        return Err(ToolError::InvalidArgs(format!(
            "bot '{bot_id}' already has {active} active cron jobs \
             (max {MAX_ACTIVE_JOBS_PER_BOT} per bot) — remove one first"
        )));
    }
    let name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let job = CronJob {
        id: new_job_id(),
        bot_id: bot_id.to_string(),
        name,
        prompt: prompt.to_string(),
        next_run_at: next_run_after(&schedule, now),
        schedule,
        enabled: true,
        created_at: now,
        last_run_at: None,
        deliver_to,
        consecutive_failures: 0,
        disabled_reason: None,
        history: Vec::new(),
    };
    jobs.push(job.clone());
    save_jobs_at(&path, &jobs)?;
    Ok(job)
}

/// All stored jobs, optionally filtered to one bot.
pub fn list_jobs_at(home: &Path, bot_id: Option<&str>) -> Vec<CronJob> {
    let jobs = load_jobs_at(&home.join("crons.json"));
    match bot_id {
        Some(id) => jobs.into_iter().filter(|j| j.bot_id == id).collect(),
        None => jobs,
    }
}

/// Delete a job by id. `Ok(false)` when no such job exists.
pub fn remove_job_at(home: &Path, job_id: &str) -> Result<bool, ToolError> {
    let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = home.join("crons.json");
    let mut jobs = load_jobs_at(&path);
    let before = jobs.len();
    jobs.retain(|j| j.id != job_id);
    if jobs.len() == before {
        return Ok(false);
    }
    save_jobs_at(&path, &jobs)?;
    Ok(true)
}

/// Scheduler step: claim every enabled job due at `now`. Claimed jobs
/// are marked fired (`last_run_at = now`) and rescheduled from *now*
/// — so if the server was down across several periods, the job runs
/// ONCE, not once per missed period — and the file is persisted
/// before this returns. The caller then fires the returned jobs.
pub fn take_due_jobs_at(path: &Path, now: i64) -> Result<Vec<CronJob>, ToolError> {
    let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut jobs = load_jobs_at(path);
    let mut due = Vec::new();
    for job in &mut jobs {
        if job.enabled && job.next_run_at <= now {
            job.last_run_at = Some(now);
            job.next_run_at = next_run_after(&job.schedule, now);
            due.push(job.clone());
        }
    }
    if !due.is_empty() {
        save_jobs_at(path, &jobs)?;
    }
    Ok(due)
}

/// Record the outcome of one fired run on its job: append to the
/// bounded history, update the consecutive-failure counter, and
/// auto-disable the job when the counter reaches
/// [`MAX_CONSECUTIVE_FAILURES`]. Returns the updated job, or `None`
/// when the job no longer exists (removed mid-run — the outcome is
/// dropped, which is fine: there is nothing left to report on).
pub fn record_outcome_at(
    path: &Path,
    job_id: &str,
    outcome: CronOutcome,
) -> Result<Option<CronJob>, ToolError> {
    let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut jobs = load_jobs_at(path);
    let Some(job) = jobs.iter_mut().find(|j| j.id == job_id) else {
        return Ok(None);
    };
    match outcome.status {
        CronOutcomeStatus::Ok => job.consecutive_failures = 0,
        CronOutcomeStatus::Error => {
            job.consecutive_failures = job.consecutive_failures.saturating_add(1);
            if job.enabled && job.consecutive_failures >= MAX_CONSECUTIVE_FAILURES {
                job.enabled = false;
                job.disabled_reason = Some(format!(
                    "auto-disabled after {} consecutive failed runs (last error: {})",
                    job.consecutive_failures,
                    outcome.error.as_deref().unwrap_or("unknown error"),
                ));
            }
        }
        // Neutral outcomes: the job did nothing wrong and nothing
        // succeeded — the streak stands as it was.
        CronOutcomeStatus::Busy | CronOutcomeStatus::Skipped => {}
    }
    job.history.push(outcome);
    if job.history.len() > MAX_OUTCOME_HISTORY {
        let excess = job.history.len() - MAX_OUTCOME_HISTORY;
        job.history.drain(..excess);
    }
    let updated = job.clone();
    save_jobs_at(path, &jobs)?;
    Ok(Some(updated))
}

/// Cut a reply down to its stored excerpt form.
pub fn reply_excerpt(reply: &str) -> String {
    let mut excerpt: String = reply.chars().take(REPLY_EXCERPT_CHARS).collect();
    if reply.chars().count() > REPLY_EXCERPT_CHARS {
        excerpt.push('…');
    }
    excerpt
}

fn job_json(job: &CronJob) -> Value {
    serde_json::to_value(job).unwrap_or(Value::Null)
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

pub struct CronAdd;

#[async_trait]
impl Tool for CronAdd {
    fn name(&self) -> &str {
        "cron_add"
    }
    fn description(&self) -> &str {
        "Schedule a recurring job for a bot: at each scheduled time the bot runs the given \
         prompt as a turn in its own `cron_<job_id>` session, with no human message needed. \
         Three schedule kinds: {\"kind\":\"every_minutes\",\"minutes\":N} (N >= 5 — shorter \
         intervals are rejected), {\"kind\":\"daily_at\",\"time\":\"HH:MM\"} (server-local \
         time), and {\"kind\":\"weekly_at\",\"weekdays\":[1..7],\"time\":\"HH:MM\"} \
         (weekdays are 1 = Monday … 7 = Sunday). When a job should run only on specific \
         weekdays, use weekly_at with those weekdays — do NOT use daily_at and encode \
         the weekday restriction in the prompt text. A bot may have at most 10 active jobs. Optional `deliver_to` \
         (\"<channel>:<chat_id>\", e.g. \"telegram:12345\") also sends each run's reply to \
         that channel chat. Use for reminders, periodic checks and digests a bot should do \
         on its own. The bot must already exist. Missed runs collapse: if the server was \
         off, the job fires once, not once per miss. A job that fails 5 runs in a row \
         disables itself (see cron_list for the recorded reason and run history)."
    }
    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "bot_id": {
                    "type": "string",
                    "description": "Id of the bot that will run the job"
                },
                "prompt": {
                    "type": "string",
                    "description": "The instruction the bot receives at each scheduled run"
                },
                "schedule": {
                    "type": "object",
                    "description": "When the job fires",
                    "properties": {
                        "kind": {
                            "type": "string",
                            "enum": ["every_minutes", "daily_at", "weekly_at"],
                            "description": "every_minutes | daily_at | weekly_at"
                        },
                        "minutes": {
                            "type": "integer",
                            "description": "Interval in minutes (>= 5), for kind=every_minutes"
                        },
                        "weekdays": {
                            "type": "array",
                            "items": { "type": "integer", "minimum": 1, "maximum": 7 },
                            "description": "Weekdays to fire on, 1 = Monday … 7 = Sunday, for kind=weekly_at"
                        },
                        "time": {
                            "type": "string",
                            "description": "Local wall-clock time HH:MM, for kind=daily_at and kind=weekly_at"
                        }
                    },
                    "required": ["kind"]
                },
                "deliver_to": {
                    "type": "string",
                    "description": "Optional delivery target '<channel>:<chat_id>' (e.g. \
                        'telegram:12345'): each run's reply is also sent to that channel chat"
                }
            },
            "required": ["bot_id", "prompt", "schedule"]
        })
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = req_str(&args, "bot_id")?;
        let prompt = req_str(&args, "prompt")?;
        if prompt.trim().is_empty() {
            return Err(ToolError::InvalidArgs("prompt must not be empty".into()));
        }
        let schedule_raw = args
            .get("schedule")
            .ok_or_else(|| ToolError::InvalidArgs("missing required argument 'schedule'".into()))?;
        let schedule = parse_schedule(schedule_raw)?;
        let deliver_to = args.get("deliver_to").and_then(Value::as_str);
        let job = add_job_at(
            &boom_home_dir(),
            &bot_id,
            prompt.trim(),
            schedule,
            deliver_to,
            now_epoch(),
        )?;
        Ok(serde_json::json!({ "ok": true, "job": job_json(&job) }))
    }
}

pub struct CronList;

#[async_trait]
impl Tool for CronList {
    fn name(&self) -> &str {
        "cron_list"
    }
    fn description(&self) -> &str {
        "List scheduled bot jobs (cron jobs), optionally filtered to one bot. \
         Shows each job's id, bot, prompt, schedule, enabled flag and next run time \
         (epoch seconds), plus its recent run history (last 20 outcomes with status, \
         duration, reply excerpt or error, and delivery result), its consecutive-failure \
         count, and — for auto-disabled jobs — the recorded disabled_reason."
    }
    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "bot_id": {
                    "type": "string",
                    "description": "Only list jobs for this bot (optional)"
                }
            },
            "required": []
        })
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = args.get("bot_id").and_then(Value::as_str);
        let jobs = list_jobs_at(&boom_home_dir(), bot_id);
        Ok(serde_json::json!({
            "ok": true,
            "count": jobs.len(),
            "jobs": jobs.iter().map(job_json).collect::<Vec<_>>(),
        }))
    }
}

pub struct CronRemove;

#[async_trait]
impl Tool for CronRemove {
    fn name(&self) -> &str {
        "cron_remove"
    }
    fn description(&self) -> &str {
        "Remove a scheduled bot job (cron job) by its id, as returned by cron_list. \
         The job will never fire again."
    }
    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "job_id": {
                    "type": "string",
                    "description": "Id of the job to remove"
                }
            },
            "required": ["job_id"]
        })
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let job_id = req_str(&args, "job_id")?;
        if remove_job_at(&boom_home_dir(), &job_id)? {
            Ok(serde_json::json!({ "ok": true, "removed": job_id }))
        } else {
            Err(ToolError::NotFound(format!("unknown cron job: '{job_id}'")))
        }
    }
}

#[cfg(test)]
#[path = "cron_tests.rs"]
mod cron_tests;
