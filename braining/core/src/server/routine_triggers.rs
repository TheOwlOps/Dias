//! Event-triggered routines: the firing side of `CronTrigger` jobs
//! (see `crate::tools::cron` for the data model).
//!
//! Three trigger sources:
//!
//! * **Channel messages** — [`on_channel_message`] is called from the
//!   ONE channel ingress funnel (`channel_runner::handle_message`:
//!   every channel family — legacy pollers, the messenger / whatsapp
//!   / line / zalo / feishu webhook-receive routes, and the BBP
//!   bridges — converges there via `process_channel`). Matching jobs
//!   fire through the shared cron fire path
//!   ([`super::cron::fire_event`]).
//! * **Webhooks** — [`webhook_receive`] serves
//!   `POST /api/routines/webhook/{token}` (auth-exempt at the API
//!   token layer; the per-job secret is the credential).
//! * **Email** — [`poll_email_triggers`] runs on the cron
//!   scheduler's tick: it polls the owner's connected Gmail mailbox
//!   and fires jobs whose filters match NEW mail, behind a per-job
//!   watermark so each message fires at most once.
//! * **Web change** — [`poll_web_change_triggers`] runs on the
//!   same tick: for each `web_change` job whose check interval
//!   (the job's schedule) is due, it fetches the watched page,
//!   hashes the extracted content and compares against the
//!   persisted snapshot. The first check baselines silently; only
//!   a real content change fires, with a compact diff as payload.
//!   Fetch failures and bot walls are recorded as the watch's
//!   status and never fire.
//!
//! **Source-stuck guardrail (Q19)** — the web-change and email
//! sources also feed a stuck streak (consecutive failed checks /
//! polls, spanning at least an hour — see [`source_stuck_trips`]).
//! When it trips, the affected jobs are auto-PAUSED (never
//! disabled; the owner unpauses to resume) with a
//! `SourceStuck` record on the job, and the proactive projection
//! reports the pause to the owner exactly once, with the source,
//! the stuck-since time and the last error. Webhook routines have
//! no pollable source (silence from a sender is not evidence of a
//! stuck source) and timed routines have no source at all, so the
//! guardrail never applies to them; their run failures remain the
//! consecutive-failure auto-disable's business.
//! * **Location** — [`poll_location_triggers`] runs on the same
//!   tick (throttled to a 60 s cadence): for each `location` job
//!   it resolves the owner's current position and evaluates the
//!   job's geofence. The first fix after a process start baselines
//!   silently; only a confirmed inside/outside transition on the
//!   job's edge fires. Only the inside/outside state is persisted
//!   — never coordinates or a position history.
//!
//! All sources pass the per-job rate guard first: at most one fire
//! per [`TRIGGER_MIN_INTERVAL_SECS`] and at most
//! [`TRIGGER_MAX_PER_HOUR`] fires per rolling hour. Excess fires are
//! DROPPED (never queued) and logged. The guard's windows, the
//! email watermarks AND the web-watch snapshots persist in
//! `$DIAS_HOME/routine_trigger_state.json`
//! (see [`TriggerStateStore`]), so a server restart no longer resets
//! the burst counters or replays already-seen mail; loading the file
//! reconciles it (stale window entries pruned, state for deleted
//! jobs dropped).
//!
//! [`TRIGGER_MIN_INTERVAL_SECS`]: crate::tools::cron::TRIGGER_MIN_INTERVAL_SECS
//! [`TRIGGER_MAX_PER_HOUR`]: crate::tools::cron::TRIGGER_MAX_PER_HOUR

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::state::{dias_home_dir, now_epoch, AppState, InboundMessage};
use crate::connectors::gmail::{GmailConnector, RecentMail};
use crate::connectors::Connector as _;
use crate::tools::cron::{
    self as cron_tools, CronJob, CronTrigger, LocationEdge, TRIGGER_MAX_PER_HOUR,
    TRIGGER_MIN_INTERVAL_SECS,
};

/// Webhook request bodies are capped at 64 KiB; larger → 413.
pub const WEBHOOK_MAX_BODY_BYTES: usize = 64 * 1024;
const HOUR_SECS: i64 = 3600;

// ---------------------------------------------------------------------------
// Persisted trigger state (rate windows + email watermarks)
// ---------------------------------------------------------------------------

/// Per-job email watermark: the newest Gmail `internalDate` (epoch
/// ms) the job has EXAMINED, plus the ids of the examined messages
/// AT that exact millisecond (Gmail timestamps collide often enough
/// that the ms alone cannot dedupe). A message is fresh iff its ms
/// is newer, or equal with an unseen id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmailWatermark {
    pub last_internal_ms: i64,
    #[serde(default)]
    pub seen_ids: Vec<String>,
}

/// Per-job web-change watch state: the last snapshot extracted
/// from the watched page, when it was checked and how the check
/// ended. A watch with `content_hash: None` has not baselined yet
/// (no successful check so far).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebWatchState {
    /// sha256 hex of the FULL extracted text of the last
    /// successful check. Change detection compares hashes, so it
    /// is exact even when the stored snapshot text is capped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    /// The extracted text the hash was computed over, capped at
    /// [`WEB_SNAPSHOT_CAP_CHARS`] chars — the diff baseline for
    /// the next detected change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    /// The stored snapshot was cut at the cap (detection is still
    /// exact; only the diff is prefix-scoped, and the fire
    /// payload says so).
    #[serde(default)]
    pub snapshot_truncated: bool,
    /// Epoch seconds of the last completed check (any outcome).
    pub last_checked_at: i64,
    /// `"baseline"` | `"unchanged"` | `"changed"` | `"error"`.
    pub last_status: String,
    /// The fetch failure reason when `last_status` is `"error"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Epoch seconds of the last detected change, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_changed_at: Option<i64>,
    /// Consecutive failed checks (Q19 source-stuck streak):
    /// incremented by every failed check, reset by any successful
    /// fetch and by the guardrail itself when it pauses the job
    /// (so an owner unpause starts a genuinely fresh streak).
    #[serde(default)]
    pub consecutive_errors: u32,
    /// Epoch seconds of the first failed check of the current
    /// streak — the "stuck since" the guardrail reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_error_at: Option<i64>,
}

impl WebWatchState {
    fn fresh(now: i64) -> Self {
        Self {
            content_hash: None,
            snapshot: None,
            snapshot_truncated: false,
            last_checked_at: now,
            last_status: String::new(),
            last_error: None,
            last_changed_at: None,
            consecutive_errors: 0,
            first_error_at: None,
        }
    }
}

/// Per-job geofence state: ONLY which side of the fence the owner
/// was last confirmed on, plus the pending candidate that may flip
/// it. Privacy boundary: coordinates and position history are
/// never stored here — a fix is evaluated in memory and discarded,
/// and this record is all that survives it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocationState {
    /// Last confirmed side: `Some(true)` = inside, `Some(false)` =
    /// outside, `None` = not yet baselined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inside: Option<bool>,
    /// Epoch seconds of the last confirmed transition (or baseline).
    #[serde(default)]
    pub changed_at: i64,
    /// Candidate side awaiting confirmation, when a fix landed on
    /// the opposite side of `inside` but has not repeated yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_side: Option<bool>,
    /// Consecutive fixes seen on `pending_side`.
    #[serde(default)]
    pub pending_count: u32,
}

impl Default for LocationState {
    fn default() -> Self {
        Self {
            inside: None,
            changed_at: 0,
            pending_side: None,
            pending_count: 0,
        }
    }
}

/// Health of the ONE Gmail source behind every email trigger
/// (Q19): the mailbox is a single shared source, so its stuck
/// streak is tracked once, not per job. `first_error_at` is the
/// "stuck since" reported when the guardrail trips.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmailSourceHealth {
    /// Consecutive failed polls (account read or inbox list).
    #[serde(default)]
    pub consecutive_errors: u32,
    /// Epoch seconds of the first failed poll of the streak.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_error_at: Option<i64>,
    /// The most recent poll failure, verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// The on-disk shape of `routine_trigger_state.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct TriggerStateFile {
    /// job_id → fire timestamps (epoch seconds, oldest first) —
    /// the rate guard's rolling windows.
    #[serde(default)]
    rate_windows: HashMap<String, Vec<i64>>,
    /// job_id → email watermark.
    #[serde(default)]
    email_watermarks: HashMap<String, EmailWatermark>,
    /// job_id → web-change watch state.
    #[serde(default)]
    web_watches: HashMap<String, WebWatchState>,
    /// job_id → geofence state (inside/outside only — see
    /// [`LocationState`] for the privacy boundary).
    #[serde(default)]
    location_states: HashMap<String, LocationState>,
    /// The shared Gmail source's stuck streak (Q19).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    email_source: Option<EmailSourceHealth>,
}

/// Store for the trigger runtime state that must survive restarts:
/// the rate guard's burst windows, the email watermarks and the
/// web-watch snapshots. One
/// file, one lock, atomic saves (tmp + rename, the `crons.json`
/// discipline); a torn file is quarantined aside and state starts
/// empty rather than crashing the trigger paths.
pub struct TriggerStateStore {
    path: PathBuf,
    inner: Mutex<TriggerStateFile>,
}

impl TriggerStateStore {
    /// Load (or start empty) and reconcile by TIME: rate entries at
    /// or beyond the rolling hour are pruned, emptied windows drop.
    fn load(path: PathBuf, now: i64) -> Arc<Self> {
        let mut file = match std::fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<TriggerStateFile>(&raw) {
                Ok(f) => f,
                Err(_) => {
                    super::state::quarantine_corrupt_file(&path, "routine_trigger_state");
                    TriggerStateFile::default()
                }
            },
            Err(_) => TriggerStateFile::default(),
        };
        file.rate_windows.retain(|_, window| {
            window.retain(|&ts| now - ts < HOUR_SECS);
            !window.is_empty()
        });
        Arc::new(Self {
            path,
            inner: Mutex::new(file),
        })
    }

    /// Boot reconciliation against the live job set (the same
    /// pattern other job state uses at startup): state keyed by a
    /// job that no longer exists is dropped, so a job deleted while
    /// the server was down leaves nothing behind. Skipped when the
    /// job set reads empty — an unreadable `crons.json` must never
    /// wipe live state.
    fn reconcile_jobs(&self, job_ids: &HashSet<String>) {
        if job_ids.is_empty() {
            return;
        }
        let mut file = self.lock();
        let total = |f: &TriggerStateFile| {
            f.rate_windows.len()
                + f.email_watermarks.len()
                + f.web_watches.len()
                + f.location_states.len()
        };
        let before = total(&file);
        file.rate_windows.retain(|id, _| job_ids.contains(id));
        file.email_watermarks.retain(|id, _| job_ids.contains(id));
        file.web_watches.retain(|id, _| job_ids.contains(id));
        file.location_states.retain(|id, _| job_ids.contains(id));
        if total(&file) != before {
            let _ = self.save(&file);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TriggerStateFile> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn save(&self, file: &TriggerStateFile) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(file)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let file_name = self
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "routine_trigger_state.json".to_string());
        let tmp = self.path.with_file_name(format!("{file_name}.tmp"));
        std::fs::write(&tmp, body)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    /// Snapshot of the persisted windows in the guard's shape.
    fn rate_windows(&self) -> HashMap<String, VecDeque<i64>> {
        self.lock()
            .rate_windows
            .iter()
            .map(|(k, v)| (k.clone(), v.iter().copied().collect()))
            .collect()
    }

    /// Mirror the guard's windows into the store + file. Called on
    /// every guard mutation; a save failure is swallowed (the
    /// in-memory window still guards this process — persistence is
    /// the restart guarantee, not the fire decision).
    fn replace_rate_windows(&self, windows: &HashMap<String, VecDeque<i64>>) {
        let mut file = self.lock();
        file.rate_windows = windows
            .iter()
            .map(|(k, v)| (k.clone(), v.iter().copied().collect()))
            .collect();
        let _ = self.save(&file);
    }

    /// Drop ALL persisted state for one job (rate window, email
    /// watermark, web watch, geofence state) — the job was deleted,
    /// so nothing of it may linger in the file until the next boot
    /// reconcile.
    fn forget_job(&self, job_id: &str) {
        let mut file = self.lock();
        let had = file.rate_windows.remove(job_id).is_some()
            | file.email_watermarks.remove(job_id).is_some()
            | file.web_watches.remove(job_id).is_some()
            | file.location_states.remove(job_id).is_some();
        if had {
            let _ = self.save(&file);
        }
    }

    fn email_watermark(&self, job_id: &str) -> Option<EmailWatermark> {
        self.lock().email_watermarks.get(job_id).cloned()
    }

    fn set_email_watermark(&self, job_id: &str, watermark: EmailWatermark) {
        let mut file = self.lock();
        file.email_watermarks.insert(job_id.to_string(), watermark);
        let _ = self.save(&file);
    }

    fn web_watch(&self, job_id: &str) -> Option<WebWatchState> {
        self.lock().web_watches.get(job_id).cloned()
    }

    fn email_source_health(&self) -> Option<EmailSourceHealth> {
        self.lock().email_source.clone()
    }

    fn set_email_source_health(&self, health: Option<EmailSourceHealth>) {
        let mut file = self.lock();
        file.email_source = health;
        let _ = self.save(&file);
    }

    fn set_web_watch(&self, job_id: &str, watch: WebWatchState) {
        let mut file = self.lock();
        file.web_watches.insert(job_id.to_string(), watch);
        let _ = self.save(&file);
    }

    fn location_state(&self, job_id: &str) -> Option<LocationState> {
        self.lock().location_states.get(job_id).cloned()
    }

    fn set_location_state(&self, job_id: &str, state: LocationState) {
        let mut file = self.lock();
        file.location_states.insert(job_id.to_string(), state);
        let _ = self.save(&file);
    }
}

/// The process-wide store, loaded + reconciled on first use.
fn trigger_state_store() -> Arc<TriggerStateStore> {
    static STORE: OnceLock<Arc<TriggerStateStore>> = OnceLock::new();
    STORE
        .get_or_init(|| {
            let store = TriggerStateStore::load(
                dias_home_dir().join("routine_trigger_state.json"),
                now_epoch(),
            );
            let job_ids: HashSet<String> = cron_tools::list_jobs_at(&dias_home_dir(), None)
                .into_iter()
                .map(|j| j.id)
                .collect();
            store.reconcile_jobs(&job_ids);
            store
        })
        .clone()
}

// ---------------------------------------------------------------------------
// Rate guard
// ---------------------------------------------------------------------------

/// Per-job fire-window guard: min interval between fires AND a
/// rolling-hour cap. `try_record` returns false when the fire must
/// be dropped; a dropped fire is NOT recorded (it must not push the
/// window forward and starve later legitimate fires). The global
/// instance is backed by the [`TriggerStateStore`]: windows load
/// from disk at first use and every mutation is mirrored back, so
/// the burst counters survive a server restart.
#[derive(Default)]
pub struct RateGuard {
    windows: Mutex<HashMap<String, VecDeque<i64>>>,
    store: Option<Arc<TriggerStateStore>>,
}

impl RateGuard {
    pub fn new() -> Self {
        Self::default()
    }

    fn with_store(store: Arc<TriggerStateStore>) -> Self {
        let windows = store.rate_windows();
        Self {
            windows: Mutex::new(windows),
            store: Some(store),
        }
    }

    pub fn try_record(&self, job_id: &str, now: i64) -> bool {
        let mut map = self
            .windows
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let window = map.entry(job_id.to_string()).or_default();
        while let Some(&front) = window.front() {
            if now - front >= HOUR_SECS {
                window.pop_front();
            } else {
                break;
            }
        }
        if let Some(&last) = window.back() {
            if now - last < TRIGGER_MIN_INTERVAL_SECS {
                return false;
            }
        }
        if window.len() >= TRIGGER_MAX_PER_HOUR {
            return false;
        }
        window.push_back(now);
        if let Some(store) = &self.store {
            store.replace_rate_windows(&map);
        }
        true
    }

    /// Drop a job's window entirely (the job was deleted — its
    /// rate state must not linger or leak into a future job).
    pub fn forget(&self, job_id: &str) {
        let mut map = self
            .windows
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if map.remove(job_id).is_some() {
            if let Some(store) = &self.store {
                store.replace_rate_windows(&map);
            }
        }
    }
}

/// Forget ALL runtime state for a deleted job (called by the
/// DELETE cron route and the cron_remove tool): the rate guard's
/// window plus the persisted email watermark / web watch /
/// geofence state. A deleted location job also leaves the
/// in-process baselined set, so a re-created job re-baselines.
pub fn forget_job_state(job_id: &str) {
    global_guard().forget(job_id);
    trigger_state_store().forget_job(job_id);
    // Defined below with the location engine; the set is
    // process-wide, so a deleted job's baseline goes with it.
    location_baselined_set()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(job_id);
}

fn global_guard() -> &'static RateGuard {
    static GUARD: OnceLock<RateGuard> = OnceLock::new();
    GUARD.get_or_init(|| RateGuard::with_store(trigger_state_store()))
}

// ---------------------------------------------------------------------------
// Webhook credentials
// ---------------------------------------------------------------------------

/// sha256 hex of `data` — the stored form of a webhook secret.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(char::from_digit((b >> 4) as u32, 16).unwrap_or('0'));
        out.push(char::from_digit((b & 0xf) as u32, 16).unwrap_or('0'));
    }
    out
}

/// Generate `(secret_plaintext, secret_hash)` — a fresh webhook
/// secret on its own, for rotating an existing routine's secret
/// without touching its token. Same CSPRNG source as below.
pub fn generate_webhook_secret() -> Result<(String, String), String> {
    let secret = super::auth::generate_token()?;
    let hash = sha256_hex(secret.as_bytes());
    Ok((secret, hash))
}

/// Generate `(token, secret_plaintext, secret_hash)` for a new
/// webhook routine. Randomness comes from the same CSPRNG source as
/// the per-install API token (`auth::generate_token`, getrandom):
/// the token is 32 hex chars, the secret 64 hex chars.
pub fn generate_webhook_credentials() -> Result<(String, String, String), String> {
    let token_full = super::auth::generate_token()?;
    let token = token_full[..32].to_string();
    let (secret, hash) = generate_webhook_secret()?;
    Ok((token, secret, hash))
}

// ---------------------------------------------------------------------------
// Channel matcher
// ---------------------------------------------------------------------------

/// Pure match of one channel trigger against a normalized inbound
/// message. Every set filter must pass: channel exact, `chat_id`
/// exact when set, `sender` exact when set, `keyword` a
/// case-insensitive substring of the text when set. Bot-originated
/// messages are excluded unless the trigger opts in
/// (`allow_bot_messages`). Webhook triggers never match here.
pub fn trigger_matches(
    trigger: &CronTrigger,
    channel: &str,
    chat_id: &str,
    sender: Option<&str>,
    text: &str,
    bot_originated: bool,
) -> bool {
    let CronTrigger::ChannelMessage {
        channel: want_channel,
        chat_id: want_chat,
        sender: want_sender,
        keyword,
        allow_bot_messages,
    } = trigger
    else {
        return false;
    };
    if bot_originated && !allow_bot_messages {
        return false;
    }
    if want_channel != channel {
        return false;
    }
    if let Some(want) = want_chat {
        if want != chat_id {
            return false;
        }
    }
    if let Some(want) = want_sender {
        if sender != Some(want.as_str()) {
            return false;
        }
    }
    if let Some(kw) = keyword {
        if !text.to_lowercase().contains(&kw.to_lowercase()) {
            return false;
        }
    }
    true
}

/// Cut `text` to at most `max` chars (trigger context blocks).
fn truncate_chars(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

/// The channel ingress hook: called by `channel_runner::handle_message`
/// AFTER the existing own-post (self-echo) drop has been evaluated —
/// `bot_originated` carries that verdict (plus the bridge/Discord
/// pre-filters documented in the runner). Every enabled
/// channel-triggered job whose filters match fires, spawned so
/// ingress is never blocked. Jobs whose bot no longer exists are
/// skipped silently (there is nothing to fire and nothing to record
/// on that is worth spamming the log for on every message).
pub fn on_channel_message(
    state: &AppState,
    channel: &str,
    msg: &InboundMessage,
    bot_originated: bool,
) {
    let jobs = cron_tools::list_jobs_at(&dias_home_dir(), None);
    for job in jobs {
        // Wave 3: a paused routine is skipped here — BEFORE the
        // admission evaluator and BEFORE the rate guard — so a
        // paused routine creates no ticket and consumes no rate
        // budget (same ordering as disabled).
        if !job.enabled || job.paused {
            continue;
        }
        let Some(trigger) = &job.trigger else {
            continue;
        };
        // IDEA 2: the matcher runs with the bot-origin rule
        // NEUTRALIZED (bot_originated=false) — every other filter
        // (channel/chat/sender/keyword) applies exactly as before,
        // and the bot-origin decision itself is made by the ONE
        // admission evaluator below (bot + no opt-in → Ignore
        // `bot_sender`; bot + opt-in → the opt-in path). Outcomes
        // are identical to the old in-matcher exclusion; what
        // changes is that the exclusion is now audited like every
        // other admission decision. `trigger_matches` keeps its
        // bot rule for its other callers/tests.
        if !trigger_matches(
            trigger,
            channel,
            &msg.chat_id,
            msg.sender.as_deref(),
            &msg.text,
            false,
        ) {
            continue;
        }
        let Some(bot) = state.storage.get_bot(&job.bot_id) else {
            continue;
        };
        // IDEA 2 admission (DESIGN §5): matcher → admission →
        // rate guard → fire. Observed/ignored events never consume
        // rate budget; admitted fires keep the guard exactly.
        {
            use super::admission::{
                evaluate, make_record, record_decision, AdmissionInput, AdmissionSource,
                Decision, SenderKind,
            };
            let (exact_sender, allow_bot) = match trigger {
                CronTrigger::ChannelMessage {
                    sender,
                    allow_bot_messages,
                    ..
                } => (sender.as_deref(), *allow_bot_messages),
                CronTrigger::Webhook { .. }
                | CronTrigger::Email { .. }
                | CronTrigger::WebChange { .. }
                | CronTrigger::Location { .. } => {
                    unreachable!("matcher only matches channel")
                }
            };
            // The channel-binding list guards the binding's own bot
            // only (DESIGN §2).
            let binding = state.channels.binding(channel);
            let chan_list: &[super::admission::AllowedSender] =
                if binding.bot_id.as_deref() == Some(job.bot_id.as_str()) {
                    &binding.sender_allowlist
                } else {
                    &[]
                };
            // IDEA 2 review F3: `bot_originated` (self-echo) OR an
            // adapter-flagged bot author (Telegram `from.is_bot`,
            // Discord `author.bot` on the message) both classify as
            // Bot — the ceiling then applies to third-party bots
            // too, with the `allow_bot_messages` opt-in as the only
            // way through, exactly as for self-echo.
            let sender_kind = if bot_originated || msg.sender_is_bot {
                SenderKind::Bot
            } else if msg.sender.is_some() {
                SenderKind::Human
            } else {
                SenderKind::Unknown
            };
            let v = evaluate(&AdmissionInput {
                source: AdmissionSource::RoutineChannel,
                channel,
                sender: msg.sender.as_deref(),
                sender_kind,
                accept_mode: job.accept_mode,
                bot_allowlist: &bot.sender_allowlist,
                channel_allowlist: chan_list,
                exact_sender_filter: exact_sender,
                allow_bot_messages: allow_bot,
            });
            // Every verdict is audited, stamped with the
            // deterministic ticket id the fire would create (and,
            // when admitted, the id it DOES create below).
            record_decision(&make_record(
                AdmissionSource::RoutineChannel,
                &job.bot_id,
                channel,
                Some(&msg.chat_id),
                msg.sender.as_deref(),
                sender_kind,
                &v,
                Some(&job.id),
                super::tickets::routine_channel_ticket_id(&job.id, channel, &msg.id),
            ));
            if v.decision != Decision::Admit {
                state.api_log(format!(
                    "routine trigger: job {} {} by admission ({})",
                    job.id,
                    v.decision.as_str(),
                    v.reason
                ));
                continue;
            }
        }
        if !global_guard().try_record(&job.id, now_epoch()) {
            // Same sender classification the admission block above
            // computed (it is scoped to that block).
            let sender_kind = if bot_originated || msg.sender_is_bot {
                super::admission::SenderKind::Bot
            } else if msg.sender.is_some() {
                super::admission::SenderKind::Human
            } else {
                super::admission::SenderKind::Unknown
            };
            super::admission::record_rate_drop(
                super::admission::AdmissionSource::RoutineChannel,
                &job.bot_id,
                channel,
                Some(&msg.chat_id),
                msg.sender.as_deref(),
                sender_kind,
                Some(&job.id),
                super::tickets::routine_channel_ticket_id(&job.id, channel, &msg.id),
            );
            state.api_log(format!(
                "routine trigger: job {} dropped — rate limit \
                 (min {TRIGGER_MIN_INTERVAL_SECS}s between fires, \
                 max {TRIGGER_MAX_PER_HOUR}/hour)",
                job.id
            ));
            continue;
        }
        state.api_log(format!(
            "routine trigger: job {} fired by channel_message:{channel}",
            job.id
        ));
        let sender = msg.sender.as_deref().unwrap_or("unknown");
        let prompt = format!(
            "{}\n\n[Triggered by a {channel} message from {sender} in chat {}]\n{}",
            job.prompt,
            msg.chat_id,
            truncate_chars(&msg.text, 2000),
        );
        // Ticket keying (N2): this hook runs from
        // `handle_message` AFTER the channel gate (self-echo
        // branch with `bot_originated = true`, proceed path with
        // `false`). Nothing on this side dedupes by message id:
        // the matcher never consults `msg.id`, the gate's
        // seen-set claim is skipped for empty ids (F7a) while its
        // self-echo / pause checks stay unconditional, and the
        // RateGuard above is time-based — so an id-less trigger
        // reaches here once per arrival, and the ticket key was
        // the only place it could collapse. `NewTicket::
        // routine_channel` keys an empty id with a per-arrival
        // nonce, so two id-less triggers mint two tickets.
        let ticket = super::tickets::NewTicket::routine_channel(
            &job.bot_id,
            &job.id,
            channel,
            &msg.id,
            format!("channel_message:{channel}"),
            prompt.clone(),
        );
        let state = state.clone();
        let source = format!("channel_message:{channel}");
        tokio::spawn(async move {
            super::cron::fire_event(&state, &job, prompt, source, ticket).await;
        });
    }
}

// ---------------------------------------------------------------------------
// Webhook endpoint
// ---------------------------------------------------------------------------

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "not found" })),
    )
        .into_response()
}

/// `POST /api/routines/webhook/{token}` — fire one webhook-triggered
/// routine. The presented secret (`X-Dias-Webhook-Secret` header, or
/// `Authorization: Bearer <secret>`) is sha256-hashed and compared
/// in constant time against the stored hash. EVERY failure — unknown
/// token, disabled job, missing/wrong secret — answers the same 404
/// so the endpoint is no oracle for which tokens exist.
pub async fn webhook_receive(
    State(state): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
    req: Request<Body>,
) -> Response {
    let bytes = match axum::body::to_bytes(req.into_body(), WEBHOOK_MAX_BODY_BYTES + 1).await {
        Ok(b) if b.len() <= WEBHOOK_MAX_BODY_BYTES => b,
        Ok(_) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({ "error": "request body too large" })),
            )
                .into_response()
        }
        // to_bytes errors when the body exceeds the read limit.
        Err(_) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({ "error": "request body too large" })),
            )
                .into_response()
        }
    };
    let jobs = cron_tools::list_jobs_at(&dias_home_dir(), None);
    let job = jobs.into_iter().find(|j| {
        matches!(
            &j.trigger,
            Some(CronTrigger::Webhook { token: t, .. }) if t == &token
        )
    });
    // Wave 3: a PAUSED job answers the same uniform 404 as a
    // disabled/unknown one (no existence leak), but the drop is
    // logged so the owner can see why deliveries stopped. The paused
    // check itself sits after the secret comparison below, so a
    // caller who knows only the token (it travels in URLs) cannot
    // spam the owner's log. Disabled jobs keep the silent behavior.
    let Some(job) = job.filter(|j| j.enabled) else {
        return not_found();
    };
    let Some(CronTrigger::Webhook { secret_hash, .. }) = &job.trigger else {
        return not_found();
    };
    let presented = headers
        .get("x-dias-webhook-secret")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .or_else(|| {
            headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| {
                    let (scheme, rest) = v.split_once(char::is_whitespace)?;
                    if scheme.eq_ignore_ascii_case("bearer") {
                        Some(rest.trim().to_string())
                    } else {
                        None
                    }
                })
        });
    let Some(presented) = presented.filter(|s| !s.is_empty()) else {
        return not_found();
    };
    let presented_hash = sha256_hex(presented.as_bytes());
    if !super::auth::constant_time_eq(presented_hash.as_bytes(), secret_hash.as_bytes()) {
        return not_found();
    }
    // Paused drop (see the note at the enabled filter above): the
    // secret is proven, so logging this drop cannot be spammed by
    // token-only callers.
    if job.paused {
        state.api_log(format!(
            "routine trigger: job {} webhook dropped — routine is paused",
            job.id
        ));
        return not_found();
    }
    // Deterministic ticket key (IDEA 1): the caller's idempotency
    // header when present, else a hash of the raw body — a retried
    // delivery of the same webhook intakes the same ticket.
    // (Computed before admission: the audit record stamps it.)
    let header_pairs: Vec<(String, Option<String>)> = headers
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), v.to_str().ok().map(str::to_string)))
        .collect();
    let delivery_key = super::tickets::webhook_delivery_key(
        header_pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_deref())),
        &bytes,
    );
    // IDEA 2 admission (DESIGN §5): secret → admission → rate
    // guard → fire. Admission never replaces the secret check or
    // the guard; it sits before the guard only so observed/ignored
    // deliveries don't burn fire budget. Webhooks have no
    // extractable sender — the sender of record is the
    // authenticated delivery source (`webhook:<token>`, kind
    // `system`) and allowlists do not apply (DESIGN §3).
    {
        use super::admission::{
            evaluate, make_record, record_decision, AdmissionInput, AdmissionSource, Decision,
            SenderKind,
        };
        let sender_label = format!("webhook:{token}");
        let v = evaluate(&AdmissionInput {
            source: AdmissionSource::RoutineWebhook,
            channel: "webhook",
            sender: Some(&sender_label),
            sender_kind: SenderKind::System,
            accept_mode: job.accept_mode,
            bot_allowlist: &[],
            channel_allowlist: &[],
            exact_sender_filter: None,
            allow_bot_messages: false,
        });
        record_decision(&make_record(
            AdmissionSource::RoutineWebhook,
            &job.bot_id,
            "webhook",
            None,
            Some(&sender_label),
            SenderKind::System,
            &v,
            Some(&job.id),
            super::tickets::routine_webhook_ticket_id(&job.id, &delivery_key),
        ));
        if v.decision != Decision::Admit {
            state.api_log(format!(
                "routine trigger: job {} {} by admission ({})",
                job.id,
                v.decision.as_str(),
                v.reason
            ));
            // Ack: the delivery was authentic; observe/off is the
            // owner's choice, not an error — no retry storm, and
            // the same response shape as a fire.
            return (
                StatusCode::ACCEPTED,
                Json(json!({ "ok": true, "admission": v.decision.as_str() })),
            )
                .into_response();
        }
    }
    if !global_guard().try_record(&job.id, now_epoch()) {
        // The sender of record, same label the admission block used.
        let sender_label = format!("webhook:{token}");
        super::admission::record_rate_drop(
            super::admission::AdmissionSource::RoutineWebhook,
            &job.bot_id,
            "webhook",
            None,
            Some(&sender_label),
            super::admission::SenderKind::System,
            Some(&job.id),
            super::tickets::routine_webhook_ticket_id(&job.id, &delivery_key),
        );
        state.api_log(format!(
            "routine trigger: job {} webhook fire dropped — rate limit \
             (min {TRIGGER_MIN_INTERVAL_SECS}s between fires, \
             max {TRIGGER_MAX_PER_HOUR}/hour)",
            job.id
        ));
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "rate limit exceeded" })),
        )
            .into_response();
    }
    state.api_log(format!(
        "routine trigger: job {} fired by webhook",
        job.id
    ));
    let payload = match serde_json::from_slice::<Value>(&bytes) {
        Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".to_string()),
        Err(_) => String::from_utf8_lossy(&bytes).into_owned(),
    };
    let prompt = format!(
        "{}\n\n[Triggered by webhook]\n{}",
        job.prompt,
        truncate_chars(&payload, 4000),
    );
    let ticket = super::tickets::NewTicket::routine_webhook(
        &job.bot_id,
        &job.id,
        &delivery_key,
        prompt.clone(),
    );
    let state_clone = state.clone();
    tokio::spawn(async move {
        super::cron::fire_event(&state_clone, &job, prompt, "webhook".to_string(), ticket).await;
    });
    (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response()
}

// ---------------------------------------------------------------------------
// Email trigger
// ---------------------------------------------------------------------------

/// Messages fetched per poll. The scheduler ticks every 30 s, so a
/// batch of 50 covers any realistic arrival rate; a flood beyond
/// the batch in one interval is examined on the next ticks only if
/// it is still inside the fetched window — the watermark never
/// jumps past a message that was not fetched.
const EMAIL_POLL_BATCH: u32 = 50;

/// The bare address of a `From` header, lowercased: the part inside
/// `<…>` when present, else the first token. This is the identity
/// admission and the self-sent check compare against the mailbox
/// account address.
pub fn bare_address(from_header: &str) -> String {
    let h = from_header.trim();
    let inner = match (h.find('<'), h.rfind('>')) {
        (Some(a), Some(b)) if b > a => &h[a + 1..b],
        _ => h
            .split(|c: char| c.is_whitespace() || c == '(')
            .next()
            .unwrap_or(""),
    };
    inner.trim().trim_matches('"').to_ascii_lowercase()
}

/// Pure filter match of one email trigger against a message's
/// metadata: every set filter must pass (`from_contains` /
/// `subject_contains` are case-insensitive substrings). The
/// `account` filter is NOT checked here — it compares against the
/// connected mailbox, which the poll supplies separately. The
/// bot-origin rule is also not here: admission decides it, exactly
/// like channel triggers. Non-email triggers never match.
pub fn email_trigger_matches(trigger: &CronTrigger, mail: &RecentMail) -> bool {
    let CronTrigger::Email {
        from_contains,
        subject_contains,
        ..
    } = trigger
    else {
        return false;
    };
    if let Some(want) = from_contains {
        if !mail.from.to_lowercase().contains(&want.to_lowercase()) {
            return false;
        }
    }
    if let Some(want) = subject_contains {
        if !mail.subject.to_lowercase().contains(&want.to_lowercase()) {
            return false;
        }
    }
    true
}

/// Is `mail` fresh for a job with this watermark (not yet examined)?
pub fn email_message_is_fresh(watermark: &EmailWatermark, mail: &RecentMail) -> bool {
    mail.internal_ms > watermark.last_internal_ms
        || (mail.internal_ms == watermark.last_internal_ms
            && !watermark.seen_ids.iter().any(|id| id == &mail.id))
}

/// Advance a watermark past one examined message.
pub fn advance_email_watermark(watermark: &mut EmailWatermark, mail: &RecentMail) {
    if mail.internal_ms > watermark.last_internal_ms {
        watermark.last_internal_ms = mail.internal_ms;
        watermark.seen_ids.clear();
        watermark.seen_ids.push(mail.id.clone());
    } else if mail.internal_ms == watermark.last_internal_ms
        && !watermark.seen_ids.iter().any(|id| id == &mail.id)
    {
        watermark.seen_ids.push(mail.id.clone());
    }
}

/// The first-poll baseline: the watermark a job starts from, so
/// the inbox backlog present when the job first polls NEVER fires
/// (the email analogue of channel triggers only seeing live
/// messages). Anchored at the newest fetched message, or at `now`
/// when the mailbox page is empty.
pub fn baseline_email_watermark(msgs: &[RecentMail], now_ms: i64) -> EmailWatermark {
    let Some(newest) = msgs.iter().map(|m| m.internal_ms).max() else {
        return EmailWatermark {
            last_internal_ms: now_ms,
            seen_ids: Vec::new(),
        };
    };
    EmailWatermark {
        last_internal_ms: newest,
        seen_ids: msgs
            .iter()
            .filter(|m| m.internal_ms == newest)
            .map(|m| m.id.clone())
            .collect(),
    }
}

static EMAIL_POLL_RUNNING: AtomicBool = AtomicBool::new(false);
static EMAIL_WAITING_LOGGED: AtomicBool = AtomicBool::new(false);

/// One email-trigger poll, run on the cron scheduler's tick (see
/// `server::cron`). Fetches the recent inbox page ONCE and examines
/// it for every email-triggered job. Each matching message passes
/// the same admission → rate-guard → fire pipeline as channel
/// triggers; the per-job watermark advances past every examined
/// message and persists immediately, so a message fires at most
/// once even across restarts (and a crash mid-poll replays into the
/// deterministic ticket id, which dedupes the fire itself).
pub async fn poll_email_triggers(state: &AppState) {
    if EMAIL_POLL_RUNNING.swap(true, Ordering::SeqCst) {
        return; // a slow mailbox must not stack polls
    }
    poll_email_triggers_inner(state).await;
    EMAIL_POLL_RUNNING.store(false, Ordering::SeqCst);
}

async fn poll_email_triggers_inner(state: &AppState) {
    let jobs: Vec<CronJob> = cron_tools::list_jobs_at(&dias_home_dir(), None)
        .into_iter()
        .filter(|j| {
            j.enabled
                && !j.paused
                && matches!(j.trigger, Some(CronTrigger::Email { .. }))
        })
        .collect();
    if jobs.is_empty() {
        return;
    }
    let conn = GmailConnector::new();
    if !conn.is_connected() {
        // Transition-only log: a disconnected Gmail would otherwise
        // spam every 30 s tick for as long as an email routine
        // exists.
        if !EMAIL_WAITING_LOGGED.swap(true, Ordering::SeqCst) {
            state.api_log(
                "routine trigger: email routines are waiting — gmail is not connected"
                    .to_string(),
            );
        }
        return;
    }
    EMAIL_WAITING_LOGGED.store(false, Ordering::SeqCst);
    let account = match conn.account_email().await {
        Ok(a) => a,
        Err(e) => {
            state.api_log(format!("routine trigger: email poll failed: {e}"));
            note_email_poll_failure(state, &jobs, &e.to_string(), now_epoch());
            return;
        }
    };
    let mut msgs = match conn.list_recent_meta(EMAIL_POLL_BATCH).await {
        Ok(m) => m,
        Err(e) => {
            state.api_log(format!("routine trigger: email poll failed: {e}"));
            note_email_poll_failure(state, &jobs, &e.to_string(), now_epoch());
            return;
        }
    };
    // A poll that reached the inbox proves the source is alive:
    // any stuck streak ends here.
    trigger_state_store().set_email_source_health(None);
    msgs.sort_by(|a, b| (a.internal_ms, &a.id).cmp(&(b.internal_ms, &b.id)));
    let now_ms = now_epoch() * 1000;
    let store = trigger_state_store();
    for job in &jobs {
        let Some(trigger @ CronTrigger::Email { .. }) = &job.trigger else {
            continue;
        };
        // Account gate: the trigger names a mailbox; the connected
        // one is a different account → this job simply never fires
        // (and never baselines against the wrong inbox).
        if let CronTrigger::Email {
            account: Some(want),
            ..
        } = trigger
        {
            if !want.trim().eq_ignore_ascii_case(account.trim()) {
                continue;
            }
        }
        let Some(bot) = state.storage.get_bot(&job.bot_id) else {
            continue;
        };
        let Some(mut watermark) = store.email_watermark(&job.id) else {
            let baseline = baseline_email_watermark(&msgs, now_ms);
            store.set_email_watermark(&job.id, baseline);
            state.api_log(format!(
                "routine trigger: job {} email watermark baselined \
                 (pre-existing inbox does not fire)",
                job.id
            ));
            continue;
        };
        for mail in &msgs {
            if !email_message_is_fresh(&watermark, mail) {
                continue;
            }
            if email_trigger_matches(trigger, mail) {
                fire_email_match(state, &conn, job, trigger, &bot, &account, mail).await;
            }
            advance_email_watermark(&mut watermark, mail);
            store.set_email_watermark(&job.id, watermark.clone());
        }
    }
}

/// Q19: feed one failed email poll into the shared Gmail source
/// streak, and when the streak trips the stuck threshold, pause
/// every live email job (each pause is reported to its owner once
/// by the proactive projection off the job's stuck record). The
/// streak resets on the trip itself: if the owner unpauses into
/// a still-dead mailbox, a full new streak must accumulate before
/// it can pause again. A merely DISCONNECTED mailbox never lands
/// here — that state has its own waiting log and reconnect path;
/// only hard poll errors (revoked token, API failures) count.
fn note_email_poll_failure(state: &AppState, jobs: &[CronJob], error: &str, now: i64) {
    let store = trigger_state_store();
    let mut health = store.email_source_health().unwrap_or_default();
    health.consecutive_errors = health.consecutive_errors.saturating_add(1);
    if health.first_error_at.is_none() {
        health.first_error_at = Some(now);
    }
    health.last_error = Some(error.to_string());
    if !source_stuck_trips(health.consecutive_errors, health.first_error_at, now) {
        store.set_email_source_health(Some(health));
        return;
    }
    let since = health.first_error_at.unwrap_or(now);
    let checks = health.consecutive_errors;
    store.set_email_source_health(None);
    for job in jobs {
        let stuck = cron_tools::SourceStuck {
            source: "email".to_string(),
            label: "Gmail mailbox".to_string(),
            since,
            paused_at: now,
            checks,
            last_error: error.to_string(),
        };
        match cron_tools::pause_for_stuck_source_at(&dias_home_dir(), &job.id, stuck) {
            Ok(Some(_)) => {
                state.api_log(format!(
                    "routine trigger: job {} auto-paused — source stuck: Gmail mailbox \
                     unreadable for {checks} consecutive polls since {since}; \
                     last error: {error}",
                    job.id
                ));
            }
            Ok(None) => {}
            Err(e) => {
                state.api_log(format!(
                    "routine trigger: job {} source-stuck pause failed: {e}",
                    job.id
                ));
            }
        }
    }
}

/// Admission → rate guard → fire for ONE matching message. The
/// watermark advances past the message regardless of the outcome
/// here (observed / ignored / rate-dropped messages are consumed,
/// never queued — the channel sources' semantics).
#[allow(clippy::too_many_arguments)]
async fn fire_email_match(
    state: &AppState,
    conn: &GmailConnector,
    job: &CronJob,
    trigger: &CronTrigger,
    bot: &crate::server::state::Bot,
    account: &str,
    mail: &RecentMail,
) {
    let CronTrigger::Email {
        allow_bot_messages,
        ..
    } = trigger
    else {
        return;
    };
    let sender_addr = bare_address(&mail.from);
    // Self-sent mail — From the mailbox's own address, which is
    // what the bot's own `gmail_send` produces — is bot-originated,
    // exactly like a channel self-echo.
    let self_sent = !sender_addr.is_empty()
        && sender_addr == account.trim().to_ascii_lowercase();
    {
        use super::admission::{
            evaluate, make_record, record_decision, AdmissionInput, AdmissionSource, Decision,
            SenderKind,
        };
        let sender_kind = if self_sent {
            SenderKind::Bot
        } else if sender_addr.is_empty() {
            SenderKind::Unknown
        } else {
            SenderKind::Human
        };
        let v = evaluate(&AdmissionInput {
            source: AdmissionSource::RoutineEmail,
            channel: "email",
            sender: Some(sender_addr.as_str()),
            sender_kind,
            accept_mode: job.accept_mode,
            bot_allowlist: &bot.sender_allowlist,
            channel_allowlist: &[],
            // The trigger's filters are substring filters, already
            // applied by the matcher — admission's exact-sender
            // re-check does not apply to them.
            exact_sender_filter: None,
            allow_bot_messages: *allow_bot_messages,
        });
        record_decision(&make_record(
            AdmissionSource::RoutineEmail,
            &job.bot_id,
            "email",
            None,
            Some(sender_addr.as_str()),
            sender_kind,
            &v,
            Some(&job.id),
            super::tickets::routine_email_ticket_id(&job.id, &mail.id),
        ));
        if v.decision != Decision::Admit {
            state.api_log(format!(
                "routine trigger: job {} {} by admission ({})",
                job.id,
                v.decision.as_str(),
                v.reason
            ));
            return;
        }
    }
    if !global_guard().try_record(&job.id, now_epoch()) {
        // Same sender classification the admission block above
        // computed (it is scoped to that block).
        let sender_kind = if self_sent {
            super::admission::SenderKind::Bot
        } else if sender_addr.is_empty() {
            super::admission::SenderKind::Unknown
        } else {
            super::admission::SenderKind::Human
        };
        super::admission::record_rate_drop(
            super::admission::AdmissionSource::RoutineEmail,
            &job.bot_id,
            "email",
            None,
            Some(sender_addr.as_str()),
            sender_kind,
            Some(&job.id),
            super::tickets::routine_email_ticket_id(&job.id, &mail.id),
        );
        state.api_log(format!(
            "routine trigger: job {} email fire dropped — rate limit \
             (min {TRIGGER_MIN_INTERVAL_SECS}s between fires, \
             max {TRIGGER_MAX_PER_HOUR}/hour)",
            job.id
        ));
        return;
    }
    state.api_log(format!(
        "routine trigger: job {} fired by email from {}",
        job.id, mail.from
    ));
    // The fired prompt carries the full body when it can be read;
    // a body failure degrades to the snippet, never to a lost fire.
    let body = conn
        .read_message_text(&mail.id)
        .await
        .unwrap_or_else(|_| mail.snippet.clone());
    let prompt = format!(
        "{}\n\n[Triggered by an email from {} — subject: {}]\n{}",
        job.prompt,
        mail.from,
        mail.subject,
        truncate_chars(&body, 2000),
    );
    let ticket = super::tickets::NewTicket::routine_email(
        &job.bot_id,
        &job.id,
        &mail.id,
        Some(sender_addr),
        prompt.clone(),
    );
    let state = state.clone();
    let job = job.clone();
    tokio::spawn(async move {
        super::cron::fire_event(&state, &job, prompt, "email".to_string(), ticket).await;
    });
}

// ---------------------------------------------------------------------------
// Web-change trigger
// ---------------------------------------------------------------------------

/// Per-request timeout for one watch fetch (robots.txt + page).
const WEB_FETCH_TIMEOUT_SECS: u64 = 30;
/// Stored snapshot cap, in chars. Detection hashes the FULL
/// extracted text, so the cap only scopes the diff baseline.
pub const WEB_SNAPSHOT_CAP_CHARS: usize = 32_000;
/// Lines fed to the diff per side at most (the DP is quadratic in
/// line count; real page markdown is far below this).
const WEB_DIFF_MAX_LINES: usize = 1_500;
/// Diff excerpt lines shown per side in the fire payload.
const WEB_DIFF_EXCERPT_LINES: usize = 25;
/// Diff excerpt per-line char cap in the fire payload.
const WEB_DIFF_LINE_CHARS: usize = 200;

/// The host of a watch URL (no scheme, userinfo or port) — the
/// identity admission records for a detected change.
pub fn watch_url_host(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    if host.is_empty() {
        None
    } else {
        Some(host.to_lowercase())
    }
}

/// Cap an extracted text for snapshot storage; the bool reports
/// the cut. The content hash is always computed over the FULL
/// text (see [`evaluate_watch_check`]).
fn cap_snapshot(text: &str) -> (String, bool) {
    if text.chars().count() > WEB_SNAPSHOT_CAP_CHARS {
        (
            text.chars().take(WEB_SNAPSHOT_CAP_CHARS).collect(),
            true,
        )
    } else {
        (text.to_string(), false)
    }
}

/// A line-based diff between two snapshots, as counts plus capped
/// excerpts for the fire payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentDiff {
    pub removed_total: usize,
    pub added_total: usize,
    pub removed_excerpt: Vec<String>,
    pub added_excerpt: Vec<String>,
    /// One side had more lines than the diff input cap — the diff
    /// covers only the first [`WEB_DIFF_MAX_LINES`] lines per side.
    pub input_truncated: bool,
}

/// Line diff via LCS over the two texts' lines (each side capped
/// at [`WEB_DIFF_MAX_LINES`] lines first). Removed = lines only in
/// `old`, added = lines only in `new`, both in document order.
pub fn diff_snapshots(old: &str, new: &str) -> ContentDiff {
    let old_all: Vec<&str> = old.lines().collect();
    let new_all: Vec<&str> = new.lines().collect();
    let input_truncated =
        old_all.len() > WEB_DIFF_MAX_LINES || new_all.len() > WEB_DIFF_MAX_LINES;
    let old_lines = &old_all[..old_all.len().min(WEB_DIFF_MAX_LINES)];
    let new_lines = &new_all[..new_all.len().min(WEB_DIFF_MAX_LINES)];
    let (n, m) = (old_lines.len(), new_lines.len());
    // lengths[i][j] = LCS length of old_lines[i..] and new_lines[j..].
    let mut lengths = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lengths[i][j] = if old_lines[i] == new_lines[j] {
                lengths[i + 1][j + 1] + 1
            } else {
                lengths[i + 1][j].max(lengths[i][j + 1])
            };
        }
    }
    let mut removed: Vec<String> = Vec::new();
    let mut added: Vec<String> = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if old_lines[i] == new_lines[j] {
            i += 1;
            j += 1;
        } else if lengths[i + 1][j] >= lengths[i][j + 1] {
            removed.push(old_lines[i].to_string());
            i += 1;
        } else {
            added.push(new_lines[j].to_string());
            j += 1;
        }
    }
    removed.extend(old_lines[i..].iter().map(|s| s.to_string()));
    added.extend(new_lines[j..].iter().map(|s| s.to_string()));
    let excerpt = |lines: &[String]| -> Vec<String> {
        lines
            .iter()
            .take(WEB_DIFF_EXCERPT_LINES)
            .map(|l| truncate_chars(l, WEB_DIFF_LINE_CHARS))
            .collect()
    };
    ContentDiff {
        removed_total: removed.len(),
        added_total: added.len(),
        removed_excerpt: excerpt(&removed),
        added_excerpt: excerpt(&added),
        input_truncated,
    }
}

/// What one watch check decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchDecision {
    /// First successful check: snapshot stored, never fires.
    Baseline,
    /// Content hash unchanged: nothing to do.
    Unchanged,
    /// Content changed: fire with this payload fragment and the
    /// new content hash (the fire ticket keys on it).
    Changed { diff_payload: String, new_hash: String },
    /// The fetch failed: recorded as status, never fires.
    Failed(String),
}

// ---------------------------------------------------------------------------
// Source-stuck guardrail (Q19)
// ---------------------------------------------------------------------------

/// Failed source checks in a row before a source counts as stuck.
/// Mirrors the run-failure guardrail's threshold
/// (`MAX_CONSECUTIVE_FAILURES` in `tools::cron`): one mechanism,
/// one number for "this is not a blip any more".
pub const SOURCE_STUCK_MIN_ERRORS: u32 = crate::tools::cron::MAX_CONSECUTIVE_FAILURES;
/// …and the failures must also SPAN at least this long. A burst
/// of failures inside one bad hour (a site's deploy window, a
/// proxy hiccup) must not pause a routine whose checks run every
/// few minutes; an hour of continuous unreadability, confirmed by
/// [`SOURCE_STUCK_MIN_ERRORS`] separate checks, is a stuck
/// source. With hourly checks the count dominates instead —
/// either way both conditions must hold.
pub const SOURCE_STUCK_MIN_SPAN_SECS: i64 = 3600;

/// Pure trip test for the source-stuck guardrail, shared by the
/// web-change and email sources: enough consecutive failures,
/// spanning long enough, ending now.
pub fn source_stuck_trips(consecutive_errors: u32, first_error_at: Option<i64>, now: i64) -> bool {
    if consecutive_errors < SOURCE_STUCK_MIN_ERRORS {
        return false;
    }
    match first_error_at {
        Some(first) => now - first >= SOURCE_STUCK_MIN_SPAN_SECS,
        None => false,
    }
}

/// The pure watch step: given the persisted state and one fetch
/// outcome, decide what happens and compute the new state to
/// persist. The caller fires on `Changed` (after admission + the
/// rate guard); the state advances in EVERY case — an observed /
/// ignored / rate-dropped change is consumed, exactly like the
/// other trigger sources consume their events.
pub(crate) fn evaluate_watch_check(
    prev: Option<&WebWatchState>,
    fetched: &crate::tools::scrape::WatchFetch,
    url: &str,
    now: i64,
) -> (WatchDecision, WebWatchState) {
    use crate::tools::scrape::WatchFetch;
    let mut state = prev.cloned().unwrap_or_else(|| WebWatchState::fresh(now));
    state.last_checked_at = now;
    match fetched {
        WatchFetch::Failed(reason) => {
            state.last_status = "error".to_string();
            state.last_error = Some(reason.clone());
            // Q19: feed the source-stuck streak. The streak lives
            // here (not in the decision) so every caller of the
            // evaluator sees the same count.
            state.consecutive_errors = state.consecutive_errors.saturating_add(1);
            if state.first_error_at.is_none() {
                state.first_error_at = Some(now);
            }
            (WatchDecision::Failed(reason.clone()), state)
        }
        WatchFetch::Content { markdown, final_url } => {
            let new_hash = sha256_hex(markdown.as_bytes());
            let (snapshot, truncated) = cap_snapshot(markdown);
            state.last_error = None;
            // Any readable page — changed or not — proves the
            // source is alive again: the stuck streak ends.
            state.consecutive_errors = 0;
            state.first_error_at = None;
            match prev.and_then(|p| p.content_hash.as_deref()) {
                None => {
                    state.content_hash = Some(new_hash);
                    state.snapshot = Some(snapshot);
                    state.snapshot_truncated = truncated;
                    state.last_status = "baseline".to_string();
                    (WatchDecision::Baseline, state)
                }
                Some(old_hash) if old_hash == new_hash => {
                    state.last_status = "unchanged".to_string();
                    (WatchDecision::Unchanged, state)
                }
                Some(_) => {
                    let old_snapshot = prev
                        .and_then(|p| p.snapshot.clone())
                        .unwrap_or_default();
                    let diff = diff_snapshots(&old_snapshot, &snapshot);
                    let mut payload = format!(
                        "[The watched page changed: {url}]\n\
                         {added} line(s) added, {removed} line(s) removed \
                         since the last check.",
                        added = diff.added_total,
                        removed = diff.removed_total,
                    );
                    if state.snapshot_truncated
                        || prev.map(|p| p.snapshot_truncated).unwrap_or(false)
                        || diff.input_truncated
                    {
                        payload.push_str(
                            "\n(The comparison covers the stored snapshot's \
                             first part; the change itself was detected exactly.)",
                        );
                    }
                    if final_url != url {
                        payload.push_str(&format!("\n(Final URL after redirects: {final_url})"));
                    }
                    if !diff.removed_excerpt.is_empty() {
                        payload.push_str("\n--- removed ---");
                        for line in &diff.removed_excerpt {
                            payload.push_str(&format!("\n- {line}"));
                        }
                    }
                    if !diff.added_excerpt.is_empty() {
                        payload.push_str("\n--- added ---");
                        for line in &diff.added_excerpt {
                            payload.push_str(&format!("\n+ {line}"));
                        }
                    }
                    state.content_hash = Some(new_hash.clone());
                    state.snapshot = Some(snapshot);
                    state.snapshot_truncated = truncated;
                    state.last_status = "changed".to_string();
                    state.last_changed_at = Some(now);
                    (
                        WatchDecision::Changed {
                            diff_payload: payload,
                            new_hash,
                        },
                        state,
                    )
                }
            }
        }
    }
}

static WEB_POLL_RUNNING: AtomicBool = AtomicBool::new(false);

/// One web-change poll, run on the cron scheduler's tick (see
/// `server::cron`). Every due `web_change` job is checked once;
/// the poll refuses to overlap a still-running previous poll (a
/// slow site must not stack fetches).
pub async fn poll_web_change_triggers(state: &AppState) {
    if WEB_POLL_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    poll_web_change_triggers_inner(state).await;
    WEB_POLL_RUNNING.store(false, Ordering::SeqCst);
}

async fn poll_web_change_triggers_inner(state: &AppState) {
    let now = now_epoch();
    let jobs: Vec<CronJob> = cron_tools::list_jobs_at(&dias_home_dir(), None)
        .into_iter()
        .filter(|j| {
            j.enabled
                && !j.paused
                && matches!(j.trigger, Some(CronTrigger::WebChange { .. }))
                && j.schedule.is_some()
                && j.next_run_at <= now
        })
        .collect();
    if jobs.is_empty() {
        return;
    }
    let store = trigger_state_store();
    for job in &jobs {
        check_one_watch(state, &store, job, now).await;
    }
}

/// Run one due check: advance the check clock, fetch, decide,
/// persist, and fire on a real change. The clock advances FIRST —
/// whatever happens below, this slot is consumed, so a slow or
/// failing fetch can never re-enter on the next tick and missed
/// checks collapse like missed runs.
async fn check_one_watch(
    state: &AppState,
    store: &Arc<TriggerStateStore>,
    job: &CronJob,
    now: i64,
) {
    let Some(CronTrigger::WebChange {
        url,
        only_main_content,
    }) = &job.trigger
    else {
        return;
    };
    if let Err(e) = cron_tools::mark_web_checked_at(&dias_home_dir(), &job.id, now) {
        state.api_log(format!(
            "routine trigger: job {} web check clock advance failed: {e}",
            job.id
        ));
    }
    let Some(bot) = state.storage.get_bot(&job.bot_id) else {
        return;
    };
    let fetched =
        crate::tools::scrape::fetch_watch_content(url, *only_main_content, WEB_FETCH_TIMEOUT_SECS)
            .await;
    let prev = store.web_watch(&job.id);
    let (decision, new_state) = evaluate_watch_check(prev.as_ref(), &fetched, url, now);
    // Fetch failures log on TRANSITION only: a dead URL would
    // otherwise spam every check interval forever.
    let was_error = prev.as_ref().map(|p| p.last_status.as_str()) == Some("error");
    let streak_errors = new_state.consecutive_errors;
    let streak_first = new_state.first_error_at;
    let streak_error = new_state.last_error.clone();
    store.set_web_watch(&job.id, new_state);
    // Q19: a source that stays unreadable past the stuck
    // threshold pauses the job (owner-reversible) instead of
    // being polled forever; the pause is reported to the owner
    // once by the proactive projection off the job's stuck
    // record. The streak resets here so that if the owner
    // unpauses into a still-dead source, a FULL new streak must
    // accumulate before it can pause (and report) again.
    if matches!(decision, WatchDecision::Failed(_))
        && source_stuck_trips(streak_errors, streak_first, now)
    {
        let stuck = cron_tools::SourceStuck {
            source: "web_change".to_string(),
            label: url.to_string(),
            since: streak_first.unwrap_or(now),
            paused_at: now,
            checks: streak_errors,
            last_error: streak_error.clone().unwrap_or_default(),
        };
        match cron_tools::pause_for_stuck_source_at(&dias_home_dir(), &job.id, stuck) {
            Ok(Some(_)) => {
                let mut reset = store.web_watch(&job.id).unwrap_or_else(|| {
                    WebWatchState::fresh(now)
                });
                reset.consecutive_errors = 0;
                reset.first_error_at = None;
                store.set_web_watch(&job.id, reset);
                state.api_log(format!(
                    "routine trigger: job {} auto-paused — source stuck: {url} \
                     unreadable for {} consecutive checks since {}; last error: {}",
                    job.id,
                    streak_errors,
                    streak_first.unwrap_or(now),
                    streak_error.as_deref().unwrap_or("unknown error"),
                ));
            }
            Ok(None) => {}
            Err(e) => {
                state.api_log(format!(
                    "routine trigger: job {} source-stuck pause failed: {e}",
                    job.id
                ));
            }
        }
    }
    match decision {
        WatchDecision::Baseline => {
            state.api_log(format!(
                "routine trigger: job {} web watch baselined for {url} \
                 (the first check never fires)",
                job.id
            ));
        }
        WatchDecision::Unchanged => {}
        WatchDecision::Failed(reason) => {
            if !was_error {
                state.api_log(format!(
                    "routine trigger: job {} web check failed for {url}: {reason}",
                    job.id
                ));
            }
        }
        WatchDecision::Changed {
            diff_payload,
            new_hash,
        } => {
            fire_web_change(state, job, &bot, url, &new_hash, &diff_payload).await;
        }
    }
}

/// Admission → rate guard → fire for ONE detected change. The
/// watch state has already advanced past the change (consumed,
/// never queued — the other sources' semantics), so every exit
/// here is final for this change.
async fn fire_web_change(
    state: &AppState,
    job: &CronJob,
    bot: &crate::server::state::Bot,
    url: &str,
    new_hash: &str,
    diff_payload: &str,
) {
    let host = watch_url_host(url);
    {
        use super::admission::{
            evaluate, make_record, record_decision, AdmissionInput, AdmissionSource, Decision,
            SenderKind,
        };
        let v = evaluate(&AdmissionInput {
            source: AdmissionSource::RoutineWebChange,
            channel: "web_change",
            sender: host.as_deref(),
            // A web page is not a person and not a bot message:
            // no sender-kind rule applies; the accept mode and
            // any owner allowlist for the host decide.
            sender_kind: SenderKind::Unknown,
            accept_mode: job.accept_mode,
            bot_allowlist: &bot.sender_allowlist,
            channel_allowlist: &[],
            exact_sender_filter: None,
            allow_bot_messages: false,
        });
        record_decision(&make_record(
            AdmissionSource::RoutineWebChange,
            &job.bot_id,
            "web_change",
            None,
            host.as_deref(),
            SenderKind::Unknown,
            &v,
            Some(&job.id),
            super::tickets::routine_web_change_ticket_id(&job.id, new_hash),
        ));
        if v.decision != Decision::Admit {
            state.api_log(format!(
                "routine trigger: job {} {} by admission ({})",
                job.id,
                v.decision.as_str(),
                v.reason
            ));
            return;
        }
    }
    if !global_guard().try_record(&job.id, now_epoch()) {
        super::admission::record_rate_drop(
            super::admission::AdmissionSource::RoutineWebChange,
            &job.bot_id,
            "web_change",
            None,
            host.as_deref(),
            super::admission::SenderKind::Unknown,
            Some(&job.id),
            super::tickets::routine_web_change_ticket_id(&job.id, new_hash),
        );
        state.api_log(format!(
            "routine trigger: job {} web-change fire dropped — rate limit \
             (min {TRIGGER_MIN_INTERVAL_SECS}s between fires, \
             max {TRIGGER_MAX_PER_HOUR}/hour)",
            job.id
        ));
        return;
    }
    state.api_log(format!(
        "routine trigger: job {} fired by web change at {url}",
        job.id
    ));
    let prompt = format!("{}\n\n{}", job.prompt, diff_payload);
    let ticket = super::tickets::NewTicket::routine_web_change(
        &job.bot_id,
        &job.id,
        new_hash,
        host,
        prompt.clone(),
    );
    let state = state.clone();
    let job = job.clone();
    tokio::spawn(async move {
        super::cron::fire_event(&state, &job, prompt, "web_change".to_string(), ticket).await;
    });
}

// ---------------------------------------------------------------------------
// Location trigger
// ---------------------------------------------------------------------------

/// How long a stored auto-detected record counts as a usable
/// geofence fix, in seconds. Older than this the engine asks the
/// bot's browser for a fresh fix instead of fencing on stale
/// coordinates.
const LOCATION_FIX_MAX_AGE_SECS: i64 = 600;
/// Minimum seconds between two location polls (the scheduler tick
/// is 30 s, so every other tick is skipped).
const LOCATION_POLL_INTERVAL_SECS: i64 = 60;
/// Consecutive fixes on the new side required to confirm a
/// transition — one stray fix at a fence boundary must not fire.
const LOCATION_CONFIRM_FIXES: u32 = 2;

/// One position fix, resolved in memory and discarded after the
/// evaluation — fixes are never persisted (see [`LocationState`]).
#[derive(Debug, Clone, PartialEq)]
pub struct PositionFix {
    pub lat: f64,
    pub lon: f64,
    pub accuracy_m: Option<f64>,
    pub source: String,
    pub detected_at: i64,
}

/// The position seam for the location engine, abstracted so the
/// poll is unit-testable with scripted fixes — tests must never
/// touch the desktop shell or spawn the browser sidecar. Async
/// returns a boxed future so implementors need no attribute macro
/// (the `LocationSources` shape in `tools::memory`).
pub trait PositionSource: Send + Sync {
    fn current_fix(
        &self,
        bot_id: &str,
    ) -> Pin<Box<dyn Future<Output = Option<PositionFix>> + Send + '_>>;
}

/// Production position source:
///
/// 1. The stored auto-detected record, when it carries coordinates,
///    did NOT come from an IP lookup (an IP fix is city-level — far
///    too coarse to fence on, and Dias does not guess the owner's
///    position from their IP), and is at most
///    [`LOCATION_FIX_MAX_AGE_SECS`] old.
/// 2. Otherwise a live geolocation probe of the job bot's own
///    browser. The probe never hydrates a cold browser — no live
///    page means no fix, and the job simply waits for the next poll.
pub struct StoredPositionSource {
    state: AppState,
}

impl PositionSource for StoredPositionSource {
    fn current_fix(
        &self,
        bot_id: &str,
    ) -> Pin<Box<dyn Future<Output = Option<PositionFix>> + Send + '_>> {
        let state = self.state.clone();
        let bot_id = bot_id.to_string();
        Box::pin(async move {
            let now = now_epoch();
            if let Some(record) = state.storage.user_location_auto() {
                if let (Some(lat), Some(lon)) = (record.lat, record.lon) {
                    // An IP-derived fix is excluded on purpose:
                    // its accuracy is a city, not a fence.
                    if record.source != "auto-ip"
                        && now - record.detected_at <= LOCATION_FIX_MAX_AGE_SECS
                    {
                        return Some(PositionFix {
                            lat,
                            lon,
                            accuracy_m: record.accuracy_m,
                            source: record.source.clone(),
                            detected_at: record.detected_at,
                        });
                    }
                }
            }
            let probe = crate::tools::browser::probe_geolocation(&bot_id)
                .await
                .ok()?;
            if !probe.ok {
                return None;
            }
            Some(PositionFix {
                lat: probe.lat?,
                lon: probe.lon?,
                accuracy_m: probe.accuracy_m,
                source: "auto-browser".to_string(),
                detected_at: now_epoch(),
            })
        })
    }
}

/// Great-circle distance in metres between two WGS84 points.
pub fn haversine_m(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    const EARTH_RADIUS_M: f64 = 6_371_000.0;
    let d_lat = (lat2 - lat1).to_radians();
    let d_lon = (lon2 - lon1).to_radians();
    let a = (d_lat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (d_lon / 2.0).sin().powi(2);
    2.0 * EARTH_RADIUS_M * a.sqrt().asin()
}

/// A confirmed geofence transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocationTransition {
    pub direction: LocationEdge,
    pub at: i64,
}

/// The pure geofence step: given the persisted state and one fix,
/// decide the new state and whether a transition fires.
///
/// * Accuracy gate: a fix whose reported accuracy is worse than
///   the fence radius cannot honestly place the owner on either
///   side — it is not evaluated at all.
/// * Baseline (`baselined == false`, the first evaluation of this
///   job in this process): the current side is recorded and
///   NOTHING fires — the owner was already there before the watch
///   started, and a restart must not replay a crossing that
///   happened while Dias was down.
/// * Hysteresis: a candidate side must clear the fence by a band
///   (15% of the radius, clamped to 20–100 m) so GPS jitter at the
///   boundary does not flap the state, and the candidate must
///   repeat on [`LOCATION_CONFIRM_FIXES`] consecutive fixes before
///   the transition confirms. A fix inside the band, or back on
///   the confirmed side, clears the pending candidate.
/// * Only a confirmed transition ON the job's `edge` returns
///   `Some` — a confirmed transition the other way is recorded as
///   state and nothing more.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_location(
    state: &LocationState,
    lat0: f64,
    lon0: f64,
    radius_m: u32,
    edge: &LocationEdge,
    fix: &PositionFix,
    now: i64,
    baselined: bool,
) -> (LocationState, Option<LocationTransition>) {
    if let Some(accuracy) = fix.accuracy_m {
        if accuracy > f64::from(radius_m) {
            return (state.clone(), None);
        }
    }
    let dist = haversine_m(lat0, lon0, fix.lat, fix.lon);
    if !baselined || state.inside.is_none() {
        let mut next = state.clone();
        next.inside = Some(dist <= f64::from(radius_m));
        next.changed_at = now;
        next.pending_side = None;
        next.pending_count = 0;
        return (next, None);
    }
    let radius = f64::from(radius_m);
    // The band keeps boundary jitter from flapping the state: a
    // fix must be clearly inside or clearly outside to count.
    let band = (radius * 0.15).clamp(20.0, 100.0);
    let candidate = if dist <= radius - band {
        Some(true)
    } else if dist >= radius + band {
        Some(false)
    } else {
        None
    };
    let mut next = state.clone();
    let Some(candidate_inside) = candidate else {
        next.pending_side = None;
        next.pending_count = 0;
        return (next, None);
    };
    if state.inside == Some(candidate_inside) {
        next.pending_side = None;
        next.pending_count = 0;
        return (next, None);
    }
    if next.pending_side == Some(candidate_inside) {
        next.pending_count += 1;
    } else {
        next.pending_side = Some(candidate_inside);
        next.pending_count = 1;
    }
    if next.pending_count < LOCATION_CONFIRM_FIXES {
        return (next, None);
    }
    next.inside = Some(candidate_inside);
    next.changed_at = now;
    next.pending_side = None;
    next.pending_count = 0;
    let direction = if candidate_inside {
        LocationEdge::Arrive
    } else {
        LocationEdge::Leave
    };
    if &direction == edge {
        (
            next,
            Some(LocationTransition {
                direction,
                at: now,
            }),
        )
    } else {
        (next, None)
    }
}

/// Jobs whose first evaluation in THIS process has completed.
/// In-process on purpose: a restart re-baselines every job, so a
/// crossing that happened while Dias was down never fires.
fn location_baselined_set() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

static LOCATION_POLL_RUNNING: AtomicBool = AtomicBool::new(false);
static LOCATION_LAST_POLL: AtomicI64 = AtomicI64::new(0);

/// One location poll, run on the cron scheduler's tick (see
/// `server::cron`). Throttled to a 60 s cadence and refuses to
/// overlap a still-running previous poll.
pub async fn poll_location_triggers(state: &AppState) {
    if LOCATION_POLL_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let now = now_epoch();
    let last = LOCATION_LAST_POLL.load(Ordering::SeqCst);
    if last != 0 && now - last < LOCATION_POLL_INTERVAL_SECS {
        LOCATION_POLL_RUNNING.store(false, Ordering::SeqCst);
        return;
    }
    LOCATION_LAST_POLL.store(now, Ordering::SeqCst);
    let source = StoredPositionSource {
        state: state.clone(),
    };
    poll_location_triggers_inner(state, &source, now).await;
    LOCATION_POLL_RUNNING.store(false, Ordering::SeqCst);
}

/// The poll body, with the position source injected (tests drive
/// it with scripted fixes). Jobs are grouped by bot so each bot's
/// position is resolved at most once per poll, however many
/// fences that bot watches.
pub async fn poll_location_triggers_inner(
    state: &AppState,
    source: &dyn PositionSource,
    now: i64,
) {
    poll_location_triggers_inner_with(
        state,
        source,
        now,
        &trigger_state_store(),
        location_baselined_set(),
    )
    .await;
}

/// [`poll_location_triggers_inner`] with the state store and the
/// baselined set supplied — the test seam for hermetic polls.
async fn poll_location_triggers_inner_with(
    state: &AppState,
    source: &dyn PositionSource,
    now: i64,
    store: &Arc<TriggerStateStore>,
    baselined: &Mutex<HashSet<String>>,
) {
    let jobs: Vec<CronJob> = cron_tools::list_jobs_at(&dias_home_dir(), None)
        .into_iter()
        .filter(|j| {
            j.enabled
                && !j.paused
                && matches!(j.trigger, Some(CronTrigger::Location { .. }))
        })
        .collect();
    if jobs.is_empty() {
        // No location routine → the position sources are never
        // touched: Dias does not resolve the owner's position
        // unless a location routine is actually watching.
        return;
    }
    // Group by bot, preserving first-seen order.
    let mut order: Vec<String> = Vec::new();
    let mut by_bot: HashMap<String, Vec<CronJob>> = HashMap::new();
    for job in jobs {
        if !by_bot.contains_key(&job.bot_id) {
            order.push(job.bot_id.clone());
        }
        by_bot.entry(job.bot_id.clone()).or_default().push(job);
    }
    for bot_id in order {
        let bot_jobs = by_bot.remove(&bot_id).unwrap_or_default();
        let Some(fix) = source.current_fix(&bot_id).await else {
            // No honest fix for this bot right now: every fence of
            // the bot keeps its confirmed state untouched.
            continue;
        };
        for job in &bot_jobs {
            let Some(CronTrigger::Location {
                place_name,
                lat,
                lon,
                radius_m,
                on,
            }) = &job.trigger
            else {
                continue;
            };
            let stored = store.location_state(&job.id).unwrap_or_default();
            let is_baselined = baselined
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains(&job.id);
            let (new_state, transition) = evaluate_location(
                &stored, *lat, *lon, *radius_m, on, &fix, now, is_baselined,
            );
            store.set_location_state(&job.id, new_state);
            if !is_baselined {
                baselined
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(job.id.clone());
            }
            let Some(transition) = transition else {
                continue;
            };
            let Some(bot) = state.storage.get_bot(&job.bot_id) else {
                continue;
            };
            fire_location(state, job, &bot, place_name, *radius_m, &transition).await;
        }
    }
}

/// Admission → rate guard → fire for ONE confirmed transition. The
/// geofence state has already advanced past the transition
/// (consumed, never queued — the other sources' semantics), so
/// every exit here is final for this crossing.
async fn fire_location(
    state: &AppState,
    job: &CronJob,
    bot: &crate::server::state::Bot,
    place_name: &str,
    radius_m: u32,
    transition: &LocationTransition,
) {
    let transition_key = format!(
        "{}:{}",
        transition.direction.as_str(),
        transition.at
    );
    {
        use super::admission::{
            evaluate, make_record, record_decision, AdmissionInput, AdmissionSource, Decision,
            SenderKind,
        };
        let v = evaluate(&AdmissionInput {
            source: AdmissionSource::RoutineLocation,
            channel: "location",
            sender: Some(place_name),
            // A geofence crossing is not a person and not a bot
            // message: no sender-kind rule applies; the accept
            // mode and any owner allowlist for the place decide.
            sender_kind: SenderKind::Unknown,
            accept_mode: job.accept_mode,
            bot_allowlist: &bot.sender_allowlist,
            channel_allowlist: &[],
            exact_sender_filter: None,
            allow_bot_messages: false,
        });
        record_decision(&make_record(
            AdmissionSource::RoutineLocation,
            &job.bot_id,
            "location",
            None,
            Some(place_name),
            SenderKind::Unknown,
            &v,
            Some(&job.id),
            super::tickets::routine_location_ticket_id(&job.id, &transition_key),
        ));
        if v.decision != Decision::Admit {
            state.api_log(format!(
                "routine trigger: job {} {} by admission ({})",
                job.id,
                v.decision.as_str(),
                v.reason
            ));
            return;
        }
    }
    if !global_guard().try_record(&job.id, now_epoch()) {
        super::admission::record_rate_drop(
            super::admission::AdmissionSource::RoutineLocation,
            &job.bot_id,
            "location",
            None,
            Some(place_name),
            super::admission::SenderKind::Unknown,
            Some(&job.id),
            super::tickets::routine_location_ticket_id(&job.id, &transition_key),
        );
        state.api_log(format!(
            "routine trigger: job {} location fire dropped — rate limit \
             (min {TRIGGER_MIN_INTERVAL_SECS}s between fires, \
             max {TRIGGER_MAX_PER_HOUR}/hour)",
            job.id
        ));
        return;
    }
    state.api_log(format!(
        "routine trigger: job {} fired by location {} at \"{}\"",
        job.id,
        transition.direction.as_str(),
        place_name
    ));
    let payload = match transition.direction {
        LocationEdge::Arrive => format!(
            "[Location trigger] Arrived at \"{place_name}\" — inside the {radius_m} m geofence."
        ),
        LocationEdge::Leave => format!(
            "[Location trigger] Left \"{place_name}\" — outside the {radius_m} m geofence."
        ),
    };
    let prompt = format!("{}\n\n{}", job.prompt, payload);
    let ticket = super::tickets::NewTicket::routine_location(
        &job.bot_id,
        &job.id,
        &transition_key,
        prompt.clone(),
    );
    let state = state.clone();
    let job = job.clone();
    tokio::spawn(async move {
        super::cron::fire_event(&state, &job, prompt, "location".to_string(), ticket).await;
    });
}

#[cfg(test)]
#[path = "routine_triggers_tests.rs"]
mod routine_triggers_tests;
