//! Cron tools — scheduled jobs for bots.
//!
//! A cron job tells a bot to run a prompt on a schedule without a
//! human message triggering it: `cron_add` creates one, `cron_list`
//! shows them, `cron_remove` deletes one. Jobs persist at
//! `$BOOM_HOME/crons.json`:
//! `{ "jobs": [{id, bot_id, name?, prompt, schedule, enabled,
//! created_at, last_run_at, next_run_at, deliver_to?,
//! consecutive_failures, disabled_reason?, history}] }` (times are
//! epoch seconds). A job may instead carry a `trigger`
//! ([`CronTrigger`]) and NO schedule (`next_run_at` 0): it fires on
//! channel messages / webhook calls / new matching mail /
//! geofence transitions, handled in
//! `crate::server::routine_triggers`. The ONE exception is the
//! `web_change` trigger, which carries BOTH a trigger and a
//! schedule — the schedule is its page-check interval, and the
//! scheduler still never claims the job as a timed prompt fire.
//! A `location` trigger, like the other event triggers, carries
//! NO schedule: its engine polls the owner's position itself.
//! API/tool surfaces must render
//! jobs through [`job_view`] so a webhook trigger's stored
//! `secret_hash` never leaves the file.
//!
//! Exactly three schedule kinds in v1:
//! `{ "kind": "every_minutes", "minutes": N }`,
//! `{ "kind": "daily_at", "time": "HH:MM" }` and
//! `{ "kind": "weekly_at", "weekdays": [1..7], "time": "HH:MM" }`
//! (server-local wall time; weekdays are 1 = Monday … 7 = Sunday).
//! No cron-expression syntax, no per-job timezone.
//!
//! Guardrails:
//! * inside a bot turn, the cron tools are scoped to the turn's own
//!   bot (identity from the turn context, never the `bot_id`
//!   argument): a bot can only add, list, draft and remove its own
//!   jobs — see [`enforce_own_bot_id`];
//! * intervals below [`MIN_INTERVAL_MINUTES`] are rejected at add
//!   time — a bot must not hammer its provider every minute;
//! * at most [`MAX_ACTIVE_JOBS_PER_BOT`] enabled jobs per bot;
//! * after [`MAX_CONSECUTIVE_FAILURES`] failed runs in a row a job
//!   auto-disables itself, with the reason recorded on the job.
//!   Owner test-runs do not count as runs for this guardrail:
//!   their outcomes land in `history` (marked
//!   `trigger_source = "test"`) but never move the failure
//!   counter in either direction.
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
/// Maximum `every_minutes` interval accepted at add time: one
/// year. A longer interval is indistinguishable from "never" and
/// would only squat on one of the bot's active-job slots.
pub const MAX_INTERVAL_MINUTES: u32 = 525_600;
/// Maximum enabled jobs for one bot; adds beyond this are rejected.
pub const MAX_ACTIVE_JOBS_PER_BOT: usize = 10;
/// Failed runs in a row after which a job auto-disables itself.
pub const MAX_CONSECUTIVE_FAILURES: u32 = 5;
/// Outcomes kept per job (newest last); older ones drop off.
pub const MAX_OUTCOME_HISTORY: usize = 20;

/// Whether a recorded run error means the connector lost its
/// sign-in (Q6-B): the routine cannot succeed again until the
/// owner reconnects it, so the failure is auth-class, not a
/// generic error.
///
/// Classification runs over the recorded error text only — the
/// cron layer has no HTTP status of its own. Two shapes match:
/// the connectors' own reconnect wording ("reconnect the
/// connector", "token expired", …) and HTTP 401 markers. A bare
/// `401` must be a standalone token, not a substring — an error
/// mentioning e.g. `1401ms` or id `4010` is not a 401. Connectors
/// that surface a 401 already retried once after a token refresh
/// (see `connectors::canva` / `gcalendar`), so a surfaced 401 is
/// a real sign-in loss, not a transient.
///
/// Deliberately NOT matched: 403 (forbidden / provider ToS —
/// reconnecting would not help) and delivery failures.
pub fn is_auth_failure(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    // HTTP 401 as a standalone token.
    if lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok == "401")
    {
        return true;
    }
    const PHRASES: &[&str] = &[
        "unauthorized",
        "unauthenticated",
        "invalid_token",
        "invalid_grant",
        "token expired",
        "token has expired",
        "token revoked",
        "refresh token",
        "reconnect the connector",
        "re-authorize",
        "reauthorize",
        "re-authenticate",
        "reauthenticate",
        "sign-in expired",
        "signed out",
        "session expired",
        "authentication failed",
        "authentication expired",
        "not authenticated",
        "login expired",
        "please sign in",
        "please log in",
    ];
    PHRASES.iter().any(|p| lower.contains(p))
}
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
    /// What fired this run: `"schedule"`, `"channel_message:<channel>"`,
    /// `"webhook"`, `"email"`, `"web_change"` or `"location"`
    /// (event-triggered routines). Absent on outcomes recorded
    /// before triggers existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_source: Option<String>,
    /// The durable ticket that drove this run (IDEA 1,
    /// `server::tickets`). Absent on outcomes recorded before
    /// tickets existed. Recorded ONCE per fire, at terminal
    /// resolution — intermediate retry attempts live on the ticket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CronSchedule {
    EveryMinutes { minutes: u32 },
    DailyAt { time: String },
    /// Fire at `time` on each listed weekday (1 = Monday … 7 = Sunday).
    WeeklyAt { weekdays: Vec<u8>, time: String },
}

/// Rate limit for event-triggered jobs (v1 constants, surfaced in
/// API views as `rate_limit`): at most one fire per
/// [`TRIGGER_MIN_INTERVAL_SECS`] and at most [`TRIGGER_MAX_PER_HOUR`]
/// fires in any rolling hour, per job. Enforced in-memory by
/// `crate::server::routine_triggers`.
pub const TRIGGER_MIN_INTERVAL_SECS: i64 = 60;
/// See [`TRIGGER_MIN_INTERVAL_SECS`].
pub const TRIGGER_MAX_PER_HOUR: usize = 20;

/// Which side of a geofence a location routine fires on.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LocationEdge {
    Arrive,
    Leave,
}

impl LocationEdge {
    pub fn as_str(&self) -> &'static str {
        match self {
            LocationEdge::Arrive => "arrive",
            LocationEdge::Leave => "leave",
        }
    }
}

/// Smallest geofence radius a location routine may use, in metres.
/// Below this a consumer GPS fix is rarely accurate enough to tell
/// inside from outside honestly.
pub const LOCATION_MIN_RADIUS_M: u32 = 50;
/// Largest geofence radius a location routine may use, in metres.
pub const LOCATION_MAX_RADIUS_M: u32 = 50_000;
/// Longest place name a location routine may carry, in chars.
pub const LOCATION_MAX_PLACE_NAME_CHARS: usize = 120;

/// What fires an event-triggered job instead of a schedule. A job
/// carries EITHER a `schedule` OR a `trigger`, never both — except
/// [`CronTrigger::WebChange`], whose job carries a schedule AS WELL:
/// the schedule is the check interval, not a prompt-fire clock.
/// A [`CronTrigger::Location`] job carries NO schedule: the
/// location engine polls on its own cadence, like email.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CronTrigger {
    /// Fire when an inbound channel message matches every set
    /// filter (channel always; chat / sender / keyword when set).
    ChannelMessage {
        channel: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chat_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        keyword: Option<String>,
        /// Bot-originated messages are excluded unless this is true
        /// (self-trigger guard).
        #[serde(default)]
        allow_bot_messages: bool,
    },
    /// Fire on `POST /api/routines/webhook/{token}` with the secret.
    /// The FILE stores the token plus the sha256 hex of the secret;
    /// the plaintext secret is returned exactly once at creation and
    /// `secret_hash` must never appear in an API/tool view (see
    /// [`job_view`]).
    Webhook {
        token: String,
        #[serde(default)]
        secret_hash: String,
    },
    /// Fire when NEW mail matching every set filter arrives in the
    /// owner's connected Gmail mailbox. The scheduler polls the
    /// mailbox on its tick (`server::routine_triggers::
    /// poll_email_triggers`) behind a per-job watermark, so each
    /// message fires at most once and the backlog present when the
    /// job first polls never fires. All filters are optional; an
    /// unset filter accepts everything.
    Email {
        /// Only fire when the connected mailbox IS this account
        /// (the Gmail address, compared case-insensitively).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
        /// Case-insensitive substring of the `From` header (matches
        /// a bare address, a domain, or a display name).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_contains: Option<String>,
        /// Case-insensitive substring of the `Subject` header.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subject_contains: Option<String>,
        /// Mail sent FROM the mailbox's own address (e.g. by the
        /// bot itself via `gmail_send`) is excluded unless this is
        /// true (self-trigger guard, same rule as channel triggers).
        #[serde(default)]
        allow_bot_messages: bool,
    },
    /// Fire when the content of a watched web page CHANGES. The
    /// scheduler tick polls the page on the job's `schedule` (the
    /// check interval — see the enum doc for the either/or
    /// exception), extracts the page's main content the way
    /// `web_scrape` does, and compares a hash against the persisted
    /// snapshot (`server::routine_triggers::poll_web_change_triggers`).
    /// The first successful check baselines silently; a later check
    /// whose content differs fires ONE run whose prompt carries a
    /// compact diff of what changed. Fetch failures and bot walls
    /// never fire — they are recorded as the watch's status instead.
    WebChange {
        /// The page to watch (http/https URL).
        url: String,
        /// Compare only the page's main content region (the
        /// `web_scrape` `only_main_content` scope) instead of the
        /// whole converted page. Default true: navigation, ads and
        /// footer churn should not read as "the page changed".
        #[serde(default = "default_true")]
        only_main_content: bool,
    },
    /// Fire when the owner arrives at or leaves a place. The job
    /// carries NO schedule: the location engine polls the owner's
    /// position on its own cadence (`server::routine_triggers::
    /// poll_location_triggers`), the same shape as email. Created
    /// ONLY from the desktop Routines panel — the places are the
    /// owner's, set by the owner — so `parse_trigger` refuses this
    /// kind and [`parse_location_trigger`] is the only parser.
    Location {
        /// Human name of the place, as the owner labelled it.
        place_name: String,
        /// WGS84 latitude of the geofence centre.
        lat: f64,
        /// WGS84 longitude of the geofence centre.
        lon: f64,
        /// Geofence radius in metres
        /// ([`LOCATION_MIN_RADIUS_M`]..=[`LOCATION_MAX_RADIUS_M`]).
        radius_m: u32,
        /// Which transition fires: entering or leaving the fence.
        on: LocationEdge,
    },
}

fn default_true() -> bool {
    true
}

/// Accept mode for event-triggered routines (IDEA 2, admission at
/// intake): how a matching channel-message / webhook event is
/// admitted. `Auto` = fire as today; `Observe` = record a
/// would-accept admission decision, never fire; `Off` = drop +
/// audit. Serde default is `Auto`, so every pre-existing job file
/// loads with today's behavior. Schedule jobs ignore the mode
/// (owner-created, no external sender). Settable ONLY through the
/// owner-facing desktop API — the cron tools never read it from
/// tool args (see `parse_trigger` / `CronAdd`).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AcceptMode {
    #[default]
    Auto,
    Observe,
    Off,
}

impl AcceptMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            AcceptMode::Auto => "auto",
            AcceptMode::Observe => "observe",
            AcceptMode::Off => "off",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(AcceptMode::Auto),
            "observe" => Some(AcceptMode::Observe),
            "off" => Some(AcceptMode::Off),
            _ => None,
        }
    }
}

/// The durable record of a source-stuck auto-pause (Q19): the
/// trigger's external source stayed unreadable past the stuck
/// threshold, so the guardrail paused the job instead of letting
/// it poll a dead source forever. Kept on the job itself so the
/// pause, its reason and its report all travel together; the
/// proactive projection turns it into exactly one owner message
/// per pause (dedupe key = job id + `paused_at`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SourceStuck {
    /// Which source kind went stuck: `"web_change"` | `"email"`.
    pub source: String,
    /// Human-facing label of the concrete source (the watched
    /// URL, or the mailbox account) for the owner's report.
    pub label: String,
    /// Epoch seconds of the FIRST failed check of the streak that
    /// tripped the guardrail — "stuck since".
    pub since: i64,
    /// Epoch seconds when the guardrail paused the job.
    pub paused_at: i64,
    /// Consecutive failed checks in the tripping streak.
    pub checks: u32,
    /// The last check's failure reason, verbatim.
    pub last_error: String,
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
    /// Absent for event-triggered jobs (they carry `trigger`
    /// instead) — EXCEPT `web_change` jobs, where the schedule is
    /// the page-check interval (the job is still never claimed as
    /// a timed prompt fire; see [`take_due_jobs_at`]). A
    /// `location` job is event-triggered with no schedule: the
    /// location engine polls the owner's position itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<CronSchedule>,
    /// Event trigger; absent for plain scheduled jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<CronTrigger>,
    /// Admission accept mode for triggered jobs (IDEA 2). Default
    /// `auto` = pre-admission behavior; omitted on write while auto
    /// so legacy files round-trip in shape.
    #[serde(default, skip_serializing_if = "is_auto_mode")]
    pub accept_mode: AcceptMode,
    pub enabled: bool,
    /// Owner pause (Wave 3): a paused job stays fully configured
    /// (schedule / trigger / enabled untouched) but no automatic
    /// path fires it — the scheduler does not claim it, the channel
    /// matcher skips it before admission, and webhooks answer the
    /// uniform 404. Serde default + skip-when-false keep existing
    /// `crons.json` files and unpaused jobs byte-identical.
    #[serde(default, skip_serializing_if = "is_false")]
    pub paused: bool,
    /// Epoch seconds.
    pub created_at: i64,
    /// Epoch seconds of the last fired run, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<i64>,
    /// Epoch seconds of the next scheduled fire. `0` for
    /// event-triggered jobs (they have no schedule).
    #[serde(default)]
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
    /// Set when the source-stuck guardrail (Q19) auto-paused this
    /// job because the external source its trigger reads (a watched
    /// page, the Gmail mailbox) stayed unreadable past the stuck
    /// threshold. The record is the durable audit of the pause —
    /// which source, stuck since when, the last error — and the
    /// proactive projection reads it to tell the owner exactly
    /// once per pause. Cleared when the owner unpauses the job (a
    /// later stuck episode starts a fresh record and may report
    /// again). Only source-bearing triggers (`web_change`,
    /// `email`) can ever carry it; see
    /// [`pause_for_stuck_source_at`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_stuck: Option<SourceStuck>,
    /// Bounded run history, oldest first, capped at
    /// [`MAX_OUTCOME_HISTORY`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<CronOutcome>,
}

fn is_auto_mode(mode: &AcceptMode) -> bool {
    *mode == AcceptMode::Auto
}

fn is_false(b: &bool) -> bool {
    !*b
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
    // If the file on disk is torn/corrupt, load_jobs_at silently
    // degraded to empty — quarantine the corrupt original BEFORE
    // overwriting it (tickets.json F6 pattern), so a crash-torn
    // crons.json is never silently destroyed by the next save.
    if let Ok(existing) = std::fs::read_to_string(path) {
        if serde_json::from_str::<CronFile>(&existing).is_err() {
            crate::server::state::quarantine_corrupt_file(path, "crons");
        }
    }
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
            if minutes > u64::from(MAX_INTERVAL_MINUTES) {
                return Err(ToolError::InvalidArgs(format!(
                    "schedule.minutes must be at most {MAX_INTERVAL_MINUTES} \
                     (one year — a longer interval never fires in practice)"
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

/// Validate the URL of a `web_change` trigger: it must be an
/// http/https URL with a non-empty host. Syntactic only — the
/// SSRF guard runs again on every actual fetch (the shared
/// `tools::http` fetcher), so a URL that passes here can still be
/// refused at check time (private address, redirect to one, …),
/// which the watcher records as a failed check, never a fire.
/// Returns the trimmed URL to persist.
pub fn validate_watch_url(raw: &str) -> Result<String, ToolError> {
    let url = raw.trim();
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .ok_or_else(|| {
            ToolError::InvalidArgs(format!(
                "trigger.url must be an http:// or https:// URL, got '{raw}'"
            ))
        })?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    if host.is_empty() {
        return Err(ToolError::InvalidArgs(format!(
            "trigger.url must name a host, got '{raw}'"
        )));
    }
    Ok(url.to_string())
}

/// Validate a `location` trigger object (desktop REST body only).
/// Every field is checked against the geofence bounds: the place
/// name must be non-empty after trim and at most
/// [`LOCATION_MAX_PLACE_NAME_CHARS`] chars, coordinates must be
/// finite and in range, and the radius must sit inside
/// [`LOCATION_MIN_RADIUS_M`]..=[`LOCATION_MAX_RADIUS_M`]. The
/// shared [`parse_trigger`] refuses this kind on purpose — see
/// there — so this parser is the ONLY way a location trigger is
/// built, and only the owner route calls it.
pub fn parse_location_trigger(v: &Value) -> Result<CronTrigger, ToolError> {
    let obj = v
        .as_object()
        .ok_or_else(|| ToolError::InvalidArgs("trigger must be an object".into()))?;
    match obj.get("kind").and_then(Value::as_str) {
        Some("location") => {}
        _ => {
            return Err(ToolError::InvalidArgs(
                "trigger.kind must be 'location'".into(),
            ))
        }
    }
    let place_name = obj
        .get("place_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ToolError::InvalidArgs("trigger.place_name is required".into())
        })?;
    if place_name.chars().count() > LOCATION_MAX_PLACE_NAME_CHARS {
        return Err(ToolError::InvalidArgs(format!(
            "trigger.place_name must be at most {LOCATION_MAX_PLACE_NAME_CHARS} characters"
        )));
    }
    let lat = obj
        .get("lat")
        .and_then(Value::as_f64)
        .ok_or_else(|| ToolError::InvalidArgs("trigger.lat is required".into()))?;
    if !lat.is_finite() || !(-90.0..=90.0).contains(&lat) {
        return Err(ToolError::InvalidArgs(format!(
            "trigger.lat must be a finite number in [-90, 90], got {lat}"
        )));
    }
    let lon = obj
        .get("lon")
        .and_then(Value::as_f64)
        .ok_or_else(|| ToolError::InvalidArgs("trigger.lon is required".into()))?;
    if !lon.is_finite() || !(-180.0..=180.0).contains(&lon) {
        return Err(ToolError::InvalidArgs(format!(
            "trigger.lon must be a finite number in [-180, 180], got {lon}"
        )));
    }
    let radius_m = obj
        .get("radius_m")
        .and_then(Value::as_u64)
        .ok_or_else(|| ToolError::InvalidArgs("trigger.radius_m is required".into()))?;
    if radius_m < u64::from(LOCATION_MIN_RADIUS_M)
        || radius_m > u64::from(LOCATION_MAX_RADIUS_M)
    {
        return Err(ToolError::InvalidArgs(format!(
            "trigger.radius_m must be between {LOCATION_MIN_RADIUS_M} and {LOCATION_MAX_RADIUS_M} metres, got {radius_m}"
        )));
    }
    let radius_m = u32::try_from(radius_m).map_err(|_| {
        ToolError::InvalidArgs("trigger.radius_m is too large".into())
    })?;
    let on = match obj.get("on").and_then(Value::as_str) {
        Some("arrive") => LocationEdge::Arrive,
        Some("leave") => LocationEdge::Leave,
        _ => {
            return Err(ToolError::InvalidArgs(
                "trigger.on must be 'arrive' or 'leave'".into(),
            ))
        }
    };
    Ok(CronTrigger::Location {
        place_name: place_name.to_string(),
        lat,
        lon,
        radius_m,
        on,
    })
}

/// Validate a `trigger` object (REST body / tool args) for the
/// `channel_message`, `email` and `web_change` kinds. The `webhook` kind is
/// rejected here on purpose: webhook routines are created only
/// through the desktop REST route, which generates the token +
/// secret server-side — the secret must never travel through a
/// tool call / model context. The `location` kind is rejected
/// here for the same shape of reason: the places are the owner's,
/// set by the owner in the desktop panel — see
/// [`parse_location_trigger`], the owner-route-only parser.
///
/// IDEA 2 invariant H: an `accept_mode` key in this object is
/// deliberately NOT read — admission modes are owner-set through
/// the desktop API only, never through a tool/model-shaped payload.
pub fn parse_trigger(v: &Value) -> Result<CronTrigger, ToolError> {
    let obj = v
        .as_object()
        .ok_or_else(|| ToolError::InvalidArgs("trigger must be an object".into()))?;
    match obj.get("kind").and_then(Value::as_str) {
        Some("channel_message") => {
            let channel = obj
                .get("channel")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ToolError::InvalidArgs("trigger.channel is required".into())
                })?;
            let opt = |key: &str| {
                obj.get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            };
            Ok(CronTrigger::ChannelMessage {
                channel: channel.to_string(),
                chat_id: opt("chat_id"),
                sender: opt("sender"),
                keyword: opt("keyword"),
                allow_bot_messages: obj
                    .get("allow_bot_messages")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            })
        }
        Some("email") => {
            let opt = |key: &str| {
                obj.get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            };
            Ok(CronTrigger::Email {
                account: opt("account"),
                from_contains: opt("from_contains"),
                subject_contains: opt("subject_contains"),
                allow_bot_messages: obj
                    .get("allow_bot_messages")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            })
        }
        Some("web_change") => {
            let url = obj
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ToolError::InvalidArgs("trigger.url is required".into())
                })?;
            Ok(CronTrigger::WebChange {
                url: validate_watch_url(url)?,
                only_main_content: obj
                    .get("only_main_content")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
            })
        }
        Some("webhook") => Err(ToolError::InvalidArgs(
            "webhook triggers are created from the desktop Routines panel only              (the server generates the webhook secret there, so it never passes              through a tool call)"
                .into(),
        )),
        Some("location") => Err(ToolError::InvalidArgs(
            "location triggers are created from the desktop Routines panel only \
             (the places are the owner's, set by the owner)"
                .into(),
        )),
        _ => Err(ToolError::InvalidArgs(
            "trigger.kind must be 'channel_message', 'email', 'webhook', 'web_change' or 'location'".into(),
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
/// Returns the trimmed target to persist. Public so routine
/// drafts validate `deliver_to` exactly like job creation.
pub fn validate_deliver_to(raw: &str) -> Result<String, ToolError> {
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
pub fn add_job_named_at(
    home: &Path,
    bot_id: &str,
    name: Option<&str>,
    prompt: &str,
    schedule: CronSchedule,
    deliver_to: Option<&str>,
    now: i64,
) -> Result<CronJob, ToolError> {
    add_job_inner(
        home,
        bot_id,
        name,
        prompt,
        Some(schedule),
        None,
        deliver_to,
        now,
        true,
    )
}

/// Create + persist an event-triggered job (no schedule,
/// `next_run_at = 0`). Same guardrails as scheduled jobs — the
/// per-bot active-job cap counts triggered jobs too.
#[allow(clippy::too_many_arguments)]
pub fn add_triggered_job_at(
    home: &Path,
    bot_id: &str,
    name: Option<&str>,
    prompt: &str,
    trigger: CronTrigger,
    deliver_to: Option<&str>,
    now: i64,
) -> Result<CronJob, ToolError> {
    add_job_inner(
        home,
        bot_id,
        name,
        prompt,
        None,
        Some(trigger),
        deliver_to,
        now,
        true,
    )
}

/// Create a `web_change` job: the ONLY job shape carrying both a
/// trigger and a schedule (the schedule is the page-check
/// interval). The first check is due immediately (`next_run_at`
/// rewound to `now`) so the baseline snapshot lands on the next
/// scheduler tick instead of a full interval later; subsequent
/// checks are advanced by the watcher itself
/// ([`mark_web_checked_at`]).
pub fn add_web_change_job_at(
    home: &Path,
    bot_id: &str,
    name: Option<&str>,
    prompt: &str,
    schedule: CronSchedule,
    trigger: CronTrigger,
    deliver_to: Option<&str>,
    now: i64,
) -> Result<CronJob, ToolError> {
    if !matches!(trigger, CronTrigger::WebChange { .. }) {
        return Err(ToolError::InvalidArgs(
            "add_web_change_job_at requires a web_change trigger".into(),
        ));
    }
    let job = add_job_inner(
        home,
        bot_id,
        name,
        prompt,
        Some(schedule),
        Some(trigger),
        deliver_to,
        now,
        true,
    )?;
    set_next_run_at(home, &job.id, now).map(|updated| updated.unwrap_or(job))
}

/// Set one job's `next_run_at` in place (the web-change check
/// clock), under the usual file-lock discipline. Returns the
/// updated job, or `None` when no such job exists.
fn set_next_run_at(
    home: &Path,
    job_id: &str,
    next_run_at: i64,
) -> Result<Option<CronJob>, ToolError> {
    let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = home.join("crons.json");
    let mut jobs = load_jobs_at(&path);
    let Some(job) = jobs.iter_mut().find(|j| j.id == job_id) else {
        return Ok(None);
    };
    job.next_run_at = next_run_at;
    let updated = job.clone();
    save_jobs_at(&path, &jobs)?;
    Ok(Some(updated))
}

/// Advance a web-change job's check clock after the watcher ran a
/// check at `now`: `next_run_at` becomes the next slot of the job's
/// schedule after `now` (missed checks collapse, like missed
/// runs). `last_run_at` is deliberately untouched — a check is not
/// a run; only a fired change records an outcome. Returns the
/// updated job, or `None` when the job vanished (deleted between
/// the poll's read and this write — the check is simply dropped).
pub fn mark_web_checked_at(
    home: &Path,
    job_id: &str,
    now: i64,
) -> Result<Option<CronJob>, ToolError> {
    let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = home.join("crons.json");
    let mut jobs = load_jobs_at(&path);
    let Some(job) = jobs.iter_mut().find(|j| j.id == job_id) else {
        return Ok(None);
    };
    let Some(schedule) = job.schedule.clone() else {
        return Ok(Some(job.clone()));
    };
    job.next_run_at = next_run_after(&schedule, now);
    let updated = job.clone();
    save_jobs_at(&path, &jobs)?;
    Ok(Some(updated))
}

/// Create a job that lands PAUSED — the Marketplace install path
/// (DESIGN §8.3/§5.6: package routines arrive switched off; the
/// owner switches them on from the Routines panel). The panel's
/// switch is `paused` — a job created with `enabled: false` would
/// show as auto-disabled with no way back from the UI — so
/// "arrives off" here means enabled + paused: the scheduler never
/// fires a paused job, and the owner's existing toggle is the
/// switch. Same guardrails as every other creation path
/// (interval floor, bot must exist).
#[allow(clippy::too_many_arguments)]
pub fn add_job_paused_at(
    home: &Path,
    bot_id: &str,
    name: Option<&str>,
    prompt: &str,
    schedule: Option<CronSchedule>,
    trigger: Option<CronTrigger>,
    now: i64,
) -> Result<CronJob, ToolError> {
    let job = add_job_inner(home, bot_id, name, prompt, schedule, trigger, None, now, true)?;
    let updated = update_job_at(
        home,
        &job.id,
        &CronJobPatch {
            paused: Some(true),
            ..Default::default()
        },
    )?;
    Ok(updated.unwrap_or(job))
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_arguments)]
fn add_job_inner(
    home: &Path,
    bot_id: &str,
    name: Option<&str>,
    prompt: &str,
    schedule: Option<CronSchedule>,
    trigger: Option<CronTrigger>,
    deliver_to: Option<&str>,
    now: i64,
    enabled: bool,
) -> Result<CronJob, ToolError> {
    if let Some(CronSchedule::EveryMinutes { minutes }) = &schedule {
        if *minutes < MIN_INTERVAL_MINUTES {
            return Err(ToolError::InvalidArgs(format!(
                "schedule.minutes must be at least {MIN_INTERVAL_MINUTES} \
                 (minimum cron interval)"
            )));
        }
        if *minutes > MAX_INTERVAL_MINUTES {
            return Err(ToolError::InvalidArgs(format!(
                "schedule.minutes must be at most {MAX_INTERVAL_MINUTES} \
                 (one year — a longer interval never fires in practice)"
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
    let next_run_at = match &schedule {
        Some(schedule) => next_run_after(schedule, now),
        None => 0,
    };
    let job = CronJob {
        id: new_job_id(),
        bot_id: bot_id.to_string(),
        name,
        prompt: prompt.to_string(),
        next_run_at,
        schedule,
        trigger,
        // IDEA 2 invariant H: EVERY creation path (tool or REST)
        // lands on the default; the owner route may change the mode
        // afterwards via `set_accept_mode_at`. Tool args can never
        // carry a mode in.
        accept_mode: AcceptMode::Auto,
        enabled,
        paused: false,
        created_at: now,
        last_run_at: None,
        deliver_to,
        consecutive_failures: 0,
        disabled_reason: None,
        source_stuck: None,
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

/// Delete every job belonging to one bot (the bot itself is being
/// deleted — its jobs must not keep firing into a missing bot or
/// linger in the file). Returns the removed job ids so the caller
/// can drop each job's trigger state too.
pub fn remove_jobs_for_bot_at(
    home: &Path,
    bot_id: &str,
) -> Result<Vec<String>, ToolError> {
    let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = home.join("crons.json");
    let mut jobs = load_jobs_at(&path);
    let removed: Vec<String> = jobs
        .iter()
        .filter(|j| j.bot_id == bot_id)
        .map(|j| j.id.clone())
        .collect();
    if removed.is_empty() {
        return Ok(removed);
    }
    jobs.retain(|j| j.bot_id != bot_id);
    save_jobs_at(&path, &jobs)?;
    Ok(removed)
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

/// Owner edits to a job (Wave 3 `PATCH /api/bots/{id}/crons/{job_id}`).
/// Each field is `None` when the request did not mention it; the
/// nested `Option` for `name` / `deliver_to` distinguishes "clear
/// it" (`Some(None)`) from "leave it" (`None`). Schedule, trigger
/// and accept mode are deliberately NOT patchable here — schedule /
/// trigger changes mean delete + recreate, and accept mode keeps
/// its dedicated route.
///
/// `enabled` IS patchable: it is the owner's way back for an
/// auto-disabled job. Setting it `true` on a disabled job clears
/// `disabled_reason` and resets the failure streak (the job starts
/// with a clean health ledger), while history and any webhook
/// credentials stay exactly as they were. No bot tool can build
/// this patch — re-enabling is owner-only, like every other field
/// here.
#[derive(Debug, Default, Clone)]
pub struct CronJobPatch {
    pub paused: Option<bool>,
    pub name: Option<Option<String>>,
    pub prompt: Option<String>,
    pub deliver_to: Option<Option<String>>,
    pub enabled: Option<bool>,
}

/// Apply a [`CronJobPatch`] under the same file-lock discipline as
/// every other job mutation, and persist. Returns the updated job,
/// or `None` when no such job exists. Validation mirrors creation:
/// a patched prompt must be non-empty and a patched `deliver_to`
/// must be a well-formed supported target.
pub fn update_job_at(
    home: &Path,
    job_id: &str,
    patch: &CronJobPatch,
) -> Result<Option<CronJob>, ToolError> {
    if let Some(prompt) = &patch.prompt {
        if prompt.trim().is_empty() {
            return Err(ToolError::InvalidArgs("prompt must not be empty".into()));
        }
    }
    let deliver_to = match &patch.deliver_to {
        Some(Some(raw)) => Some(Some(validate_deliver_to(raw)?)),
        other => other.clone(),
    };
    let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = home.join("crons.json");
    let mut jobs = load_jobs_at(&path);
    let Some(idx) = jobs.iter().position(|j| j.id == job_id) else {
        return Ok(None);
    };
    if patch.enabled == Some(true) && !jobs[idx].enabled {
        // Re-enable: the bot's active-job cap applies exactly as
        // at creation — a disabled job held no slot, so switching
        // it back on must not push the bot past the cap other
        // jobs were created under. (Checked before the mutable
        // borrow below; nothing is written when this refuses.)
        let bot_id = jobs[idx].bot_id.clone();
        let active = jobs
            .iter()
            .filter(|j| j.bot_id == bot_id && j.enabled)
            .count();
        if active >= MAX_ACTIVE_JOBS_PER_BOT {
            return Err(ToolError::InvalidArgs(format!(
                "bot '{bot_id}' already has {active} active cron jobs \
                 (max {MAX_ACTIVE_JOBS_PER_BOT} per bot) — disable or remove one first"
            )));
        }
    }
    let job = &mut jobs[idx];
    if let Some(enabled) = patch.enabled {
        if enabled && !job.enabled {
            // A re-enabled job starts with a clean health ledger:
            // the recorded disable reason is spent and the failure
            // streak that tripped it must not re-disable the job
            // on its next single failure. History is NOT touched —
            // it is the record of what actually ran.
            job.disabled_reason = None;
            job.consecutive_failures = 0;
        }
        job.enabled = enabled;
    }
    if let Some(paused) = patch.paused {
        job.paused = paused;
        if !paused {
            // An owner unpause also settles a source-stuck
            // auto-pause (Q19): the stuck record is spent — the
            // owner has seen the report and chosen to run the
            // routine again — so a future stuck episode starts a
            // fresh record (and may report again) instead of
            // staying muted by this one.
            job.source_stuck = None;
        }
    }
    if let Some(name) = &patch.name {
        job.name = name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    if let Some(prompt) = &patch.prompt {
        job.prompt = prompt.trim().to_string();
    }
    if let Some(target) = &deliver_to {
        job.deliver_to = target.clone();
    }
    let updated = job.clone();
    save_jobs_at(&path, &jobs)?;
    Ok(Some(updated))
}

/// Replace a webhook job's stored `secret_hash` with a new one,
/// keeping the token (and therefore the webhook URL) unchanged —
/// the store half of secret rotation. Owner-facing REST only, like
/// [`set_accept_mode_at`]. Returns the updated job, or `None` when
/// no such job exists; a job without a webhook trigger is an
/// error, not a silent no-op.
pub fn rotate_webhook_secret_at(
    home: &Path,
    job_id: &str,
    new_secret_hash: &str,
) -> Result<Option<CronJob>, ToolError> {
    let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = home.join("crons.json");
    let mut jobs = load_jobs_at(&path);
    let Some(job) = jobs.iter_mut().find(|j| j.id == job_id) else {
        return Ok(None);
    };
    match &mut job.trigger {
        Some(CronTrigger::Webhook { secret_hash, .. }) => {
            *secret_hash = new_secret_hash.to_string();
        }
        _ => {
            return Err(ToolError::InvalidArgs(
                "job has no webhook trigger — there is no secret to rotate".into(),
            ));
        }
    }
    let updated = job.clone();
    save_jobs_at(&path, &jobs)?;
    Ok(Some(updated))
}

/// Set a job's admission accept mode (IDEA 2). Owner-facing REST
/// only — no tool path calls this. Returns the updated job, or
/// `None` when no such job exists. Refuses schedule jobs (the mode
/// is meaningless without an external sender).
pub fn set_accept_mode_at(
    home: &Path,
    job_id: &str,
    mode: AcceptMode,
) -> Result<Option<CronJob>, ToolError> {
    let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = home.join("crons.json");
    let mut jobs = load_jobs_at(&path);
    let Some(job) = jobs.iter_mut().find(|j| j.id == job_id) else {
        return Ok(None);
    };
    if job.trigger.is_none() {
        return Err(ToolError::InvalidArgs(
            "accept_mode applies to event-triggered routines only".into(),
        ));
    }
    job.accept_mode = mode;
    let updated = job.clone();
    save_jobs_at(&path, &jobs)?;
    Ok(Some(updated))
}

/// Is a schedule loaded from disk inside the shapes the add path
/// accepts? Jobs are deserialized from `crons.json` without going
/// through [`parse_schedule`], so a hand-edited or corrupt file
/// could carry shapes creation rejects — a zero-minute interval
/// would re-fire on every scheduler tick, a broken `HH:MM` would
/// silently fire at 00:00 (the `next_run_after` fallback), an empty
/// weekday list would fire at the wrong wall time. The claim path
/// re-validates and simply never claims an invalid schedule; the
/// job stays in the file for the owner to fix or remove.
fn schedule_is_valid(schedule: &CronSchedule) -> bool {
    match schedule {
        CronSchedule::EveryMinutes { minutes } => {
            (MIN_INTERVAL_MINUTES..=MAX_INTERVAL_MINUTES).contains(minutes)
        }
        CronSchedule::DailyAt { time } => parse_hhmm(time).is_some(),
        CronSchedule::WeeklyAt { weekdays, time } => {
            !weekdays.is_empty()
                && weekdays.iter().all(|d| (1..=7).contains(d))
                && parse_hhmm(time).is_some()
        }
    }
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
        // Event-triggered jobs have no schedule and must NEVER be
        // claimed by the scheduler — they fire from
        // `server::routine_triggers` only.
        let Some(schedule) = job.schedule.clone() else {
            continue;
        };
        // Web-change jobs DO carry a schedule (their check
        // interval) and a live `next_run_at`, but a due slot means
        // "check the page", never "fire the prompt": the checks —
        // and any fire — run from `server::routine_triggers`.
        if matches!(job.trigger, Some(CronTrigger::WebChange { .. })) {
            continue;
        }
        // A schedule that could never have passed creation
        // validation (only reachable via a hand-edited file) is
        // never claimed — see `schedule_is_valid`.
        if !schedule_is_valid(&schedule) {
            continue;
        }
        // Paused jobs are NOT claimed and their `next_run_at` is
        // left untouched: on resume the missed-run collapse in
        // `next_run_after` (recomputed from *now* at claim time)
        // yields at most one catch-up fire, never one per miss.
        if job.enabled && !job.paused && job.next_run_at <= now {
            job.last_run_at = Some(now);
            job.next_run_at = next_run_after(&schedule, now);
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
/// [`MAX_CONSECUTIVE_FAILURES`]. Outcomes of owner test-runs
/// (`trigger_source = "test"`) are appended to history but skip
/// the counter entirely — see the note in `record_outcome_inner`.
/// Returns the updated job, or `None`
/// when the job no longer exists (removed mid-run — the outcome is
/// dropped, which is fine: there is nothing left to report on).
pub fn record_outcome_at(
    path: &Path,
    job_id: &str,
    outcome: CronOutcome,
) -> Result<Option<CronJob>, ToolError> {
    record_outcome_inner(path, job_id, outcome, false).map(|opt| opt.map(|(job, _)| job))
}

/// Record an outcome ONCE per ticket (IDEA 1 F1): when the outcome
/// carries a `ticket_id` and the job's history already holds an
/// outcome for that ticket, the append (and the consecutive-failure
/// bookkeeping) is skipped — the first recording stands. The check
/// runs under the same file lock as the append, so concurrent
/// first-fire / recovery-path recordings cannot both land. Returns
/// the updated job plus whether this call actually recorded.
pub fn record_outcome_once_at(
    path: &Path,
    job_id: &str,
    outcome: CronOutcome,
) -> Result<Option<(CronJob, bool)>, ToolError> {
    record_outcome_inner(path, job_id, outcome, true)
}

/// The source-stuck guardrail (Q19): pause `job_id` and stamp its
/// [`SourceStuck`] record, under the same file-lock discipline as
/// every other job mutation. Returns the updated job ONLY when
/// this call actually paused it — a job that is gone, disabled,
/// already paused, already carrying a stuck record, or whose
/// trigger reads no external source (timed, channel, webhook,
/// location jobs) is left untouched and yields `None`, so callers
/// can log/report exactly once per pause. The job stays `enabled`
/// and fully configured: the owner reverses the pause with the
/// ordinary unpause, which also clears the record
/// (see [`update_job_at`]).
pub fn pause_for_stuck_source_at(
    home: &Path,
    job_id: &str,
    stuck: SourceStuck,
) -> Result<Option<CronJob>, ToolError> {
    let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = home.join("crons.json");
    let mut jobs = load_jobs_at(&path);
    let Some(job) = jobs.iter_mut().find(|j| j.id == job_id) else {
        return Ok(None);
    };
    let source_bearing = matches!(
        job.trigger,
        Some(CronTrigger::WebChange { .. }) | Some(CronTrigger::Email { .. })
    );
    if !source_bearing || !job.enabled || job.paused || job.source_stuck.is_some() {
        return Ok(None);
    }
    job.paused = true;
    job.source_stuck = Some(stuck);
    let updated = job.clone();
    save_jobs_at(&path, &jobs)?;
    Ok(Some(updated))
}

fn record_outcome_inner(
    path: &Path,
    job_id: &str,
    outcome: CronOutcome,
    dedupe_by_ticket: bool,
) -> Result<Option<(CronJob, bool)>, ToolError> {
    let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut jobs = load_jobs_at(path);
    let Some(job) = jobs.iter_mut().find(|j| j.id == job_id) else {
        return Ok(None);
    };
    if dedupe_by_ticket {
        if let Some(tid) = outcome.ticket_id.as_deref() {
            if job
                .history
                .iter()
                .any(|o| o.ticket_id.as_deref() == Some(tid))
            {
                return Ok(Some((job.clone(), false)));
            }
        }
    }
    // Owner test-runs (`trigger_source = "test"`) are the owner
    // poking the routine by hand: the outcome lands in history
    // below so the test stays visible, but it is NOT a production
    // run — it must neither feed the failure streak (five failed
    // test clicks would auto-disable a healthy routine) nor reset
    // it (one passing test would launder a genuinely failing
    // routine back to health). The streak tracks real fires only.
    let is_test_run = outcome.trigger_source.as_deref() == Some("test");
    if !is_test_run {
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
    }
    job.history.push(outcome);
    if job.history.len() > MAX_OUTCOME_HISTORY {
        let excess = job.history.len() - MAX_OUTCOME_HISTORY;
        job.history.drain(..excess);
    }
    let updated = job.clone();
    save_jobs_at(path, &jobs)?;
    Ok(Some((updated, true)))
}

/// Cut a reply down to its stored excerpt form.
pub fn reply_excerpt(reply: &str) -> String {
    let mut excerpt: String = reply.chars().take(REPLY_EXCERPT_CHARS).collect();
    if reply.chars().count() > REPLY_EXCERPT_CHARS {
        excerpt.push('…');
    }
    excerpt
}

/// The API/tool view of a job: the stored shape MINUS the webhook
/// `secret_hash` (a stored credential verifier — it must never
/// leave the file), PLUS the `rate_limit` block on triggered jobs.
/// Every surface that serializes a job for a reader (REST listings,
/// creation responses, the cron tools) goes through here; only the
/// on-disk file uses the raw struct serialization.
pub fn job_view(job: &CronJob) -> Value {
    let mut v = serde_json::to_value(job).unwrap_or(Value::Null);
    if let Some(obj) = v.as_object_mut() {
        if let Some(trigger) = obj.get_mut("trigger").and_then(Value::as_object_mut) {
            trigger.remove("secret_hash");
        }
        if job.trigger.is_some() {
            // Always visible on triggered jobs (the stored field is
            // omitted while `auto`); the desktop segmented control
            // reads exactly this key.
            obj.insert(
                "accept_mode".to_string(),
                serde_json::json!(job.accept_mode.as_str()),
            );
            obj.insert(
                "rate_limit".to_string(),
                serde_json::json!({
                    "min_interval_secs": TRIGGER_MIN_INTERVAL_SECS,
                    "max_per_hour": TRIGGER_MAX_PER_HOUR,
                }),
            );
        }
    }
    v
}

fn job_json(job: &CronJob) -> Value {
    job_view(job)
}

/// The bot this turn belongs to, when a cron tool runs inside a
/// bot turn. Identity comes ONLY from the turn context (the same
/// source `session_search` and `my_usage` read), never from a tool
/// argument, so a model cannot widen it. `None` outside a bot turn
/// — the owner's bot-less main chat and direct API tool dispatch,
/// where no bot boundary is crossed and the argument-driven
/// behaviour stands.
fn turn_bot_id() -> Option<String> {
    crate::tools::session_scope::context_bot_id()
}

/// Gate for the cron tools that take a `bot_id` argument
/// (`cron_add`, `routine_draft`): inside a bot turn the argument
/// must name the turn's own bot — a bot manages only its own jobs.
/// Mirrors the browser tools' `bot_id mismatch` rule.
fn enforce_own_bot_id(arg_bot_id: &str) -> Result<(), ToolError> {
    if let Some(turn_bot) = turn_bot_id() {
        if turn_bot != arg_bot_id {
            return Err(ToolError::InvalidArgs(format!(
                "bot_id mismatch: this turn belongs to bot '{turn_bot}', but the call \
                 named bot '{arg_bot_id}' — a bot can only manage its own cron jobs. \
                 Retry with bot_id '{turn_bot}', or ask the owner to set the job up \
                 for the other bot."
            )));
        }
    }
    Ok(())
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
         that channel chat. Alternatively pass `trigger` ({\"kind\":\"channel_message\",\
         \"channel\":\"telegram\",\"chat_id\":?,\"sender\":?,\"keyword\":?,\"allow_bot_messages\":false}) \
         INSTEAD of `schedule` to create an event-triggered \
         job that fires when a matching channel message arrives (rate-limited: min 60 s \
         between fires, max 20/hour). Or pass {\"kind\":\"email\",\"account\":?,\"from_contains\":?,\
         \"subject_contains\":?,\"allow_bot_messages\":false} to fire when NEW mail matching \
         the filters arrives in the owner's connected Gmail mailbox (same rate limits; \
         mail from the mailbox's own address is excluded unless allow_bot_messages). \
         Or pass {\"kind\":\"web_change\",\"url\":\"https://...\",\"only_main_content\":true} \
         TOGETHER with a `schedule`: the page is then checked on that schedule and the \
         job fires only when its content actually changes — the first check silently \
         records the baseline, and each later fire's prompt carries a diff of what \
         changed (same rate limits). \
         Webhook triggers cannot be created here — desktop only. \
         Use for reminders, periodic checks and digests a bot should do \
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
                },
                "trigger": {
                    "type": "object",
                    "description": "Event trigger INSTEAD of schedule (channel_message or email kind; webhook triggers are desktop-only). A web_change trigger is the exception: pass it TOGETHER with a schedule, which becomes its page-check interval",
                    "properties": {
                        "kind": { "type": "string", "enum": ["channel_message", "email", "webhook", "web_change"] },
                        "channel": { "type": "string", "description": "Channel id, e.g. 'telegram' (required for channel_message)" },
                        "chat_id": { "type": "string", "description": "Only fire for this chat (optional)" },
                        "sender": { "type": "string", "description": "Only fire for this sender (optional)" },
                        "keyword": { "type": "string", "description": "Only fire when the message text contains this (case-insensitive, optional)" },
                        "account": { "type": "string", "description": "Email kind: only fire when the connected Gmail mailbox is this account (optional)" },
                        "from_contains": { "type": "string", "description": "Email kind: only fire when the From header contains this (case-insensitive, optional)" },
                        "subject_contains": { "type": "string", "description": "Email kind: only fire when the Subject contains this (case-insensitive, optional)" },
                        "allow_bot_messages": { "type": "boolean", "description": "Also fire on bot-originated messages / self-sent mail (default false)" },
                        "url": { "type": "string", "description": "Web_change kind: the http(s) page URL to watch for content changes (required for web_change)" },
                        "only_main_content": { "type": "boolean", "description": "Web_change kind: compare only the page's main content region (default true)" }
                    },
                    "required": ["kind"]
                }
            },
            "required": ["bot_id", "prompt"]
        })
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = req_str(&args, "bot_id")?;
        enforce_own_bot_id(&bot_id)?;
        let prompt = req_str(&args, "prompt")?;
        if prompt.trim().is_empty() {
            return Err(ToolError::InvalidArgs("prompt must not be empty".into()));
        }
        let deliver_to = args.get("deliver_to").and_then(Value::as_str);
        let trigger_raw = args.get("trigger").filter(|v| !v.is_null());
        let schedule_raw = args.get("schedule").filter(|v| !v.is_null());
        let job = match (trigger_raw, schedule_raw) {
            (Some(trigger_v), None) => {
                let trigger = parse_trigger(trigger_v)?;
                if matches!(trigger, CronTrigger::WebChange { .. }) {
                    return Err(ToolError::InvalidArgs(
                        "a web_change trigger also needs a 'schedule' — it sets \
                         how often the page is checked for changes"
                            .into(),
                    ));
                }
                add_triggered_job_at(
                    &boom_home_dir(),
                    &bot_id,
                    None,
                    prompt.trim(),
                    trigger,
                    deliver_to,
                    now_epoch(),
                )?
            }
            (Some(trigger_v), Some(schedule_v)) => {
                // The one both-fields shape: a web_change trigger,
                // whose schedule is the page-check interval.
                let trigger = parse_trigger(trigger_v)?;
                if !matches!(trigger, CronTrigger::WebChange { .. }) {
                    return Err(ToolError::InvalidArgs(
                        "pass either 'schedule' or 'trigger', not both (the only \
                         exception is a web_change trigger, which takes a \
                         schedule as its check interval)"
                            .into(),
                    ));
                }
                let schedule = parse_schedule(schedule_v)?;
                add_web_change_job_at(
                    &boom_home_dir(),
                    &bot_id,
                    None,
                    prompt.trim(),
                    schedule,
                    trigger,
                    deliver_to,
                    now_epoch(),
                )?
            }
            (None, Some(schedule_v)) => {
                let schedule = parse_schedule(schedule_v)?;
                add_job_at(
                    &boom_home_dir(),
                    &bot_id,
                    prompt.trim(),
                    schedule,
                    deliver_to,
                    now_epoch(),
                )?
            }
            (None, None) => {
                return Err(ToolError::InvalidArgs(
                    "missing required argument 'schedule' (or pass a 'trigger' instead)"
                        .into(),
                ));
            }
        };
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
         Shows each job's id, bot, prompt, schedule (or event `trigger` for \
         event-triggered jobs, with their rate limits), enabled flag and next run time \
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
        let arg_bot_id = args.get("bot_id").and_then(Value::as_str);
        // Inside a bot turn the listing is clamped to the turn's
        // own bot, whatever the argument says: another bot's jobs
        // (prompts, run history) are that bot's private state.
        let bot_filter: Option<String> = match turn_bot_id() {
            Some(turn_bot) => {
                if let Some(arg) = arg_bot_id {
                    if arg != turn_bot {
                        return Err(ToolError::InvalidArgs(format!(
                            "bot_id mismatch: this turn belongs to bot '{turn_bot}', \
                             but the call asked for bot '{arg}' — a bot can only list \
                             its own cron jobs. Retry with bot_id '{turn_bot}' (or no \
                             bot_id) to see your own jobs."
                        )));
                    }
                }
                Some(turn_bot)
            }
            None => arg_bot_id.map(str::to_string),
        };
        let jobs = list_jobs_at(&boom_home_dir(), bot_filter.as_deref());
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
        // Inside a bot turn only the turn bot's own jobs can be
        // removed. A job owned by another bot answers exactly like
        // an unknown id — no existence oracle across the boundary.
        if let Some(turn_bot) = turn_bot_id() {
            let owner = list_jobs_at(&boom_home_dir(), None)
                .into_iter()
                .find(|j| j.id == job_id)
                .map(|j| j.bot_id);
            if owner.as_deref() != Some(turn_bot.as_str()) {
                return Err(ToolError::NotFound(format!(
                    "unknown cron job: '{job_id}'"
                )));
            }
        }
        if remove_job_at(&boom_home_dir(), &job_id)? {
            // Same cleanup as the DELETE owner route: the job's
            // trigger state (rate window, email watermark, web
            // watch) dies with the job.
            crate::server::routine_triggers::forget_job_state(&job_id);
            Ok(serde_json::json!({ "ok": true, "removed": job_id }))
        } else {
            Err(ToolError::NotFound(format!("unknown cron job: '{job_id}'")))
        }
    }
}

pub struct RoutineDraftTool;

#[async_trait]
impl Tool for RoutineDraftTool {
    fn name(&self) -> &str {
        "routine_draft"
    }
    fn description(&self) -> &str {
        "Stage a routine draft for the owner to review in the Routines editor; \
         nothing is scheduled until the owner saves it. Prefer this when the \
         owner asks in chat to set up a routine — draft it here instead of \
         creating a live job with cron_add. Arguments mirror cron_add: a \
         `prompt` plus either a `schedule` ({\"kind\":\"every_minutes\"|\"daily_at\"|\
         \"weekly_at\", …}, same rules — minimum 5-minute interval) or a \
         `trigger` of kind `channel_message` or `email`. A `web_change` trigger \
         ({\"kind\":\"web_change\",\"url\":\"https://...\"}) is drafted TOGETHER with a \
         schedule — the schedule is the page-check interval. Webhook triggers cannot be \
         drafted: their secret is generated when the owner saves the routine. \
         Optional `name` and `deliver_to` (\"<channel>:<chat_id>\") carry over \
         to the saved routine. At most 10 drafts per bot; drafts never expire."
    }
    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "bot_id": {
                    "type": "string",
                    "description": "Id of the bot the routine will belong to"
                },
                "name": {
                    "type": "string",
                    "description": "Optional human-given routine name shown in the Routines editor"
                },
                "prompt": {
                    "type": "string",
                    "description": "The instruction the bot receives at each run"
                },
                "schedule": {
                    "type": "object",
                    "description": "When the routine fires (same shapes as cron_add)",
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
                    "description": "Optional delivery target '<channel>:<chat_id>' (e.g. 'telegram:12345')"
                },
                "trigger": {
                    "type": "object",
                    "description": "Event trigger INSTEAD of schedule (channel_message or email kind; webhook triggers are generated when the owner saves). A web_change trigger is drafted TOGETHER with a schedule (its check interval)",
                    "properties": {
                        "kind": { "type": "string", "enum": ["channel_message", "email", "web_change"] },
                        "channel": { "type": "string", "description": "Channel id, e.g. 'telegram' (required for channel_message)" },
                        "chat_id": { "type": "string", "description": "Only fire for this chat (optional)" },
                        "sender": { "type": "string", "description": "Only fire for this sender (optional)" },
                        "keyword": { "type": "string", "description": "Only fire when the message text contains this (case-insensitive, optional)" },
                        "account": { "type": "string", "description": "Email kind: only fire when the connected Gmail mailbox is this account (optional)" },
                        "from_contains": { "type": "string", "description": "Email kind: only fire when the From header contains this (case-insensitive, optional)" },
                        "subject_contains": { "type": "string", "description": "Email kind: only fire when the Subject contains this (case-insensitive, optional)" },
                        "allow_bot_messages": { "type": "boolean", "description": "Also fire on bot-originated messages / self-sent mail (default false)" },
                        "url": { "type": "string", "description": "Web_change kind: the http(s) page URL to watch (required for web_change)" },
                        "only_main_content": { "type": "boolean", "description": "Web_change kind: compare only the page's main content region (default true)" }
                    },
                    "required": ["kind"]
                }
            },
            "required": ["bot_id", "prompt"]
        })
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = req_str(&args, "bot_id")?;
        enforce_own_bot_id(&bot_id)?;
        let prompt = req_str(&args, "prompt")?;
        if prompt.trim().is_empty() {
            return Err(ToolError::InvalidArgs("prompt must not be empty".into()));
        }
        let name = args.get("name").and_then(Value::as_str);
        // Validation is EXACTLY cron_add's: same schedule parser,
        // same trigger parser (which already rejects webhook
        // triggers — a draft has no secret; it is generated when
        // the owner saves), same deliver_to validation, and the
        // bot must exist.
        let deliver_to = match args.get("deliver_to").and_then(Value::as_str) {
            Some(raw) if !raw.trim().is_empty() => Some(validate_deliver_to(raw)?),
            _ => None,
        };
        let home = boom_home_dir();
        if !bot_exists(&home, &bot_id)? {
            return Err(ToolError::NotFound(format!("unknown bot_id: '{bot_id}'")));
        }
        let trigger_raw = args.get("trigger").filter(|v| !v.is_null());
        let schedule_raw = args.get("schedule").filter(|v| !v.is_null());
        let (schedule, trigger) = match (trigger_raw, schedule_raw) {
            (Some(trigger_v), None) => {
                let trigger = parse_trigger(trigger_v)?;
                if matches!(trigger, CronTrigger::WebChange { .. }) {
                    return Err(ToolError::InvalidArgs(
                        "a web_change trigger also needs a 'schedule' — it sets \
                         how often the page is checked for changes"
                            .into(),
                    ));
                }
                (None, Some(trigger))
            }
            (Some(trigger_v), Some(schedule_v)) => {
                let trigger = parse_trigger(trigger_v)?;
                if !matches!(trigger, CronTrigger::WebChange { .. }) {
                    return Err(ToolError::InvalidArgs(
                        "pass either 'schedule' or 'trigger', not both (the only \
                         exception is a web_change trigger, which takes a \
                         schedule as its check interval)"
                            .into(),
                    ));
                }
                (Some(parse_schedule(schedule_v)?), Some(trigger))
            }
            (None, Some(schedule_v)) => (Some(parse_schedule(schedule_v)?), None),
            (None, None) => {
                return Err(ToolError::InvalidArgs(
                    "missing required argument 'schedule' (or pass a 'trigger' instead)"
                        .into(),
                ));
            }
        };
        let draft = crate::server::routine_drafts::add_draft_at(
            &home,
            &bot_id,
            name,
            prompt.trim(),
            schedule,
            trigger,
            deliver_to,
            now_epoch(),
        )?;
        Ok(serde_json::json!({ "draft_id": draft.id, "status": "staged" }))
    }
}

#[cfg(test)]
#[path = "cron_tests.rs"]
mod cron_tests;
