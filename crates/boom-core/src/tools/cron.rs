//! Cron tools — scheduled jobs for bots.
//!
//! A cron job tells a bot to run a prompt on a schedule without a
//! human message triggering it: `cron_add` creates one, `cron_list`
//! shows them, `cron_remove` deletes one. Jobs persist at
//! `$BOOM_HOME/crons.json`:
//! `{ "jobs": [{id, bot_id, prompt, schedule, enabled, created_at,
//! last_run_at, next_run_at}] }` (times are epoch seconds).
//!
//! Exactly two schedule kinds in v1:
//! `{ "kind": "every_minutes", "minutes": N }` and
//! `{ "kind": "daily_at", "time": "HH:MM" }` (server-local wall time).
//! No cron-expression syntax, no per-job timezone.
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CronSchedule {
    EveryMinutes { minutes: u32 },
    DailyAt { time: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CronJob {
    pub id: String,
    pub bot_id: String,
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
    }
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
/// (`daily_at` times are stored zero-padded).
fn parse_schedule(v: &Value) -> Result<CronSchedule, ToolError> {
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
            if minutes < 1 {
                return Err(ToolError::InvalidArgs(
                    "schedule.minutes must be at least 1".into(),
                ));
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
        _ => Err(ToolError::InvalidArgs(
            "schedule.kind must be 'every_minutes' or 'daily_at'".into(),
        )),
    }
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
pub fn add_job_at(
    home: &Path,
    bot_id: &str,
    prompt: &str,
    schedule: CronSchedule,
    now: i64,
) -> Result<CronJob, ToolError> {
    if !bot_exists(home, bot_id)? {
        return Err(ToolError::NotFound(format!("unknown bot_id: '{bot_id}'")));
    }
    let job = CronJob {
        id: new_job_id(),
        bot_id: bot_id.to_string(),
        prompt: prompt.to_string(),
        next_run_at: next_run_after(&schedule, now),
        schedule,
        enabled: true,
        created_at: now,
        last_run_at: None,
    };
    let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = home.join("crons.json");
    let mut jobs = load_jobs_at(&path);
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
         Two schedule kinds: {\"kind\":\"every_minutes\",\"minutes\":N} (N >= 1) and \
         {\"kind\":\"daily_at\",\"time\":\"HH:MM\"} (server-local time). Use for reminders, \
         periodic checks and digests a bot should do on its own. The bot must already exist. \
         Missed runs collapse: if the server was off, the job fires once, not once per miss."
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
                            "enum": ["every_minutes", "daily_at"],
                            "description": "every_minutes | daily_at"
                        },
                        "minutes": {
                            "type": "integer",
                            "description": "Interval in minutes (>= 1), for kind=every_minutes"
                        },
                        "time": {
                            "type": "string",
                            "description": "Local wall-clock time HH:MM, for kind=daily_at"
                        }
                    },
                    "required": ["kind"]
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
        let job = add_job_at(&boom_home_dir(), &bot_id, prompt.trim(), schedule, now_epoch())?;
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
         (epoch seconds)."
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
