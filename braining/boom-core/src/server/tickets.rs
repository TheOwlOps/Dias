//! Unified durable ticket store + effect queue.
//!
//! One persisted work item for every unit of accepted work that
//! arrives from a channel or a routine: created (intaked) BEFORE
//! dispatch, so a crash mid-turn no longer loses the work — the
//! hole the old seen-set-first gate had (it prevented double
//! replies by sacrificing the work itself).
//!
//! Persistence follows crons.json / council: a Mutex-guarded
//! read-modify-write per operation, pretty JSON at
//! `$BOOM_HOME/tickets.json`, atomic tmp+rename writes.
//!
//! The store API here is the stable surface the follow-up
//! trace/API workstream builds on: [`TicketStore::intake`],
//! [`TicketStore::get`], [`TicketStore::list`],
//! [`TicketStore::by_session`], [`TicketStore::transition`],
//! [`TicketStore::claim_due`], [`TicketStore::recover_on_boot`],
//! [`TicketStore::requeue`], [`TicketStore::discard`].

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock, RwLock},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::state::{now_epoch, InboundMessage};

/// Total turn attempts per ticket (1 initial + 3 retries).
pub const MAX_ATTEMPTS: u32 = 4;
/// Send attempts for one persisted reply before delivery is
/// declared `unknown` and the ticket needs a human.
pub const MAX_SEND_ATTEMPTS: u32 = 3;
/// Stored reply text cap (chars).
pub const REPLY_TEXT_CAP: usize = 8_000;
/// Attempt-history entries kept per ticket (newest last).
pub const HISTORY_CAP: usize = 16;
/// Terminal (`done`) tickets older than this are pruned on boot.
/// `needs_human` tickets are never auto-pruned.
pub const DONE_RETENTION_SECS: i64 = 14 * 86_400;

/// Zombie staleness bound (F4): one of the three guards a
/// `claimed`/`running` ticket must pass before the pump may
/// recover it in-process — no live broker park for its session,
/// NO live in-process execution registered for it (N1, see
/// [`register_live_execution`]), and a last update older than
/// this bound. The bound must exceed every legitimate in-turn
/// wait that is NOT covered by a registration or a park: the
/// channel turn timeout (180 s) plus the broker park timeout
/// (900 s) is 1 080 s; 1 800 s (30 min) adds a generous margin on
/// top. Staleness ALONE never proves a turn dead — routine turns
/// have no timeout and can legitimately run past the bound
/// unparked — which is why the execution registry, not the
/// clock, is the liveness proof for a registered ticket.
pub const ZOMBIE_STALE_SECS: i64 = 1_800;

/// Turn-retry backoff after the n-th failed attempt (1-based):
/// 15 s, 45 s, 135 s — ×3, capped at 300 s.
pub fn turn_backoff_secs(failed_attempts: u32) -> i64 {
    match failed_attempts {
        0 | 1 => 15,
        2 => 45,
        3 => 135,
        _ => 300,
    }
}

/// Send-retry backoff after the n-th failed send (1-based):
/// 5 s, 10 s, 20 s — ×2, capped at 60 s.
pub fn send_backoff_secs(failed_sends: u32) -> i64 {
    match failed_sends {
        0 | 1 => 5,
        2 => 10,
        3 => 20,
        _ => 60,
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(char::from_digit((b >> 4) as u32, 16).unwrap_or('0'));
        out.push(char::from_digit((b & 0xf) as u32, 16).unwrap_or('0'));
    }
    out
}

fn ticket_id(preimage: &str) -> String {
    format!("tkt_{}", &sha256_hex(preimage.as_bytes())[..16])
}

/// Deterministic id for a channel-message ticket (same key space
/// the seen-set uses today: channel + platform message id).
pub fn channel_ticket_id(channel: &str, msg_id: &str) -> String {
    ticket_id(&format!("chan|{channel}|{msg_id}"))
}

/// The recovery note prepended to a RE-DRIVEN turn (F8): a
/// re-drive is at-least-once for the turn — the request was
/// already recorded (and may already appear in the session
/// history) and tool side effects of the interrupted attempt may
/// already have happened. The model is told to check before
/// repeating external actions. Live (first) turns never see it.
pub const RECOVERY_NOTE: &str = "[Re-drive note: an earlier attempt at this work was interrupted (crash/restart) after the request was recorded. The request may already appear in the history, and external actions from that attempt may already have happened — check before repeating them.]";

/// Whether this ticket's execution is a re-drive of an earlier
/// attempt (a second-or-later claim, or a boot/zombie recovery in
/// its history) rather than the first attempt.
pub fn is_redrive(ticket: &Ticket) -> bool {
    ticket.attempts >= 2
        || ticket
            .history
            .iter()
            .any(|h| h.note.contains("zombie_recovered") || h.note.contains("host restarted"))
}

/// Deterministic id for a scheduled routine fire: one ticket per
/// (job, claimed slot).
pub fn schedule_ticket_id(job_id: &str, slot_unix: i64) -> String {
    ticket_id(&format!("sched|{job_id}|{slot_unix}"))
}

/// Deterministic id for a channel-triggered routine fire.
/// (Only for a non-empty trigger id — `NewTicket::routine_channel`
/// keys an empty one with a per-arrival nonce instead, N2.)
pub fn routine_channel_ticket_id(job_id: &str, channel: &str, trigger_msg_id: &str) -> String {
    ticket_id(&format!("rchan|{job_id}|{channel}|{trigger_msg_id}"))
}

/// The webhook delivery key: first present of the well-known
/// idempotency headers, else the sha256 hex of the raw body.
pub fn webhook_delivery_key<'a>(
    headers: impl Iterator<Item = (&'a str, Option<&'a str>)>,
    raw_body: &[u8],
) -> String {
    const KEYS: [&str; 4] = [
        "x-github-delivery",
        "x-idempotency-key",
        "svix-id",
        "x-request-id",
    ];
    let mut found: Vec<(&str, &str)> = Vec::new();
    for (name, value) in headers {
        if let Some(v) = value {
            if !v.trim().is_empty() {
                found.push((name, v.trim()));
            }
        }
    }
    for key in KEYS {
        if let Some((_, v)) = found.iter().find(|(n, _)| n.eq_ignore_ascii_case(key)) {
            return v.to_string();
        }
    }
    sha256_hex(raw_body)
}

/// Deterministic id for a webhook-triggered routine fire.
pub fn routine_webhook_ticket_id(job_id: &str, delivery_key: &str) -> String {
    ticket_id(&format!("rhook|{job_id}|{delivery_key}"))
}

/// Deterministic id for an email-triggered routine fire: one
/// ticket per (job, Gmail message id) — a re-polled message (e.g.
/// after a crash before the watermark persisted) intakes the same
/// ticket and never double-fires.
pub fn routine_email_ticket_id(job_id: &str, message_id: &str) -> String {
    ticket_id(&format!("remail|{job_id}|{message_id}"))
}

/// Deterministic id for a web-change-triggered routine fire: one
/// ticket per (job, detected content hash) — if the same change
/// is re-detected (e.g. the watch state persisted but the fire's
/// intake was lost in a crash) it intakes the same ticket and
/// never double-fires.
pub fn routine_web_change_ticket_id(job_id: &str, content_hash: &str) -> String {
    ticket_id(&format!("rweb|{job_id}|{content_hash}"))
}

/// Deterministic id for a location-triggered routine fire: one
/// ticket per (job, transition) — the transition key carries the
/// direction and the transition instant, so re-delivering the
/// same geofence crossing intakes the same ticket and never
/// double-fires.
pub fn routine_location_ticket_id(job_id: &str, transition_key: &str) -> String {
    ticket_id(&format!("rloc|{job_id}|{transition_key}"))
}

/// Id for an owner test-run fire (Wave 3). The `unique_key` is
/// random per click, so a test-run ticket NEVER dedupes against a
/// real fire (or another test-run).
pub fn routine_test_ticket_id(job_id: &str, unique_key: &str) -> String {
    ticket_id(&format!("rtest|{job_id}|{unique_key}"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketKind {
    ChannelMessage,
    RoutineSchedule,
    RoutineChannel,
    RoutineWebhook,
    RoutineEmail,
    RoutineWebChange,
    RoutineLocation,
    /// Owner-initiated test-run of a routine (Wave 3): same fire
    /// path and outcome recording as a real fire, keyed by a
    /// per-click unique key so it never dedupes.
    RoutineTest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketState {
    Pending,
    Claimed,
    Running,
    Blocked,
    Done,
    Failed,
    NeedsHuman,
}

impl TicketState {
    /// States in which another dispatch of the same event is a
    /// duplicate (intake of an existing ticket in one of these —
    /// or in `Done` — never starts new work).
    pub fn is_active(self) -> bool {
        matches!(
            self,
            TicketState::Claimed
                | TicketState::Running
                | TicketState::Blocked
                | TicketState::Failed
                | TicketState::NeedsHuman
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    #[default]
    None,
    Pending,
    Attempted,
    Confirmed,
    Unknown,
}

/// The delivery effect of one ticket: the reply is persisted here
/// BEFORE any send, so the send (not the turn) is what retries.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Delivery {
    pub status: DeliveryStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_text: Option<String>,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// One bounded attempt-history record.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AttemptRecord {
    pub at: i64,
    pub note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One durable work item. See DESIGN.md §2 for the field contract.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ticket {
    pub id: String,
    pub kind: TicketKind,
    pub state: TicketState,
    pub bot_id: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_source: Option<String>,
    /// Full inbound payload for channel kinds (everything needed
    /// to re-drive: text, sender, ts, language, images).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg: Option<InboundMessage>,
    /// Final composed prompt for routine kinds (what `fire_with`
    /// received — re-driven verbatim by the pump).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default)]
    pub delivery: Delivery,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_attempt_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// How a `done` ticket ended (`dropped_self_echo`,
    /// `dropped_paused`, `dropped_empty`, `discarded_by_human`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_note: Option<String>,
    /// Why a ticket is `blocked` / `needs_human`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    /// Routine tickets only: the fire's `CronOutcome` has been
    /// recorded on the job (F1). Set by the recording path itself;
    /// the pump sweep uses it to find terminal routine tickets a
    /// crash left unrecorded. The authoritative dedupe is the
    /// job-history check in `record_outcome_once_at` — this flag
    /// is the durable "already handled" marker.
    #[serde(default)]
    pub outcome_recorded: bool,
    /// Attention-economy evidence for the ticket's delivery
    /// (IDEA 3, DESIGN §3.3): the gate's decision on the latest
    /// gated send — effective ceiling, original/sent char counts,
    /// whether truncation happened. Additive + serde-default, so
    /// old `tickets.json` files load unchanged. `None` until the
    /// delivery seam first gates a send for this ticket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<super::attention::AttentionStamp>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub history: Vec<AttemptRecord>,
}

impl Ticket {
    fn note(&mut self, at: i64, note: &str, error: Option<String>) {
        self.updated_at = at;
        self.history.push(AttemptRecord {
            at,
            note: note.to_string(),
            error,
        });
        if self.history.len() > HISTORY_CAP {
            let excess = self.history.len() - HISTORY_CAP;
            self.history.drain(..excess);
        }
    }

    fn is_terminal_done(&self) -> bool {
        self.state == TicketState::Done
    }
}

/// What a caller wants intaked. Built via the `channel` /
/// `routine` constructors so ids are always derived the pinned way.
#[derive(Clone, Debug)]
pub struct NewTicket {
    pub id: String,
    pub kind: TicketKind,
    pub bot_id: String,
    pub session_id: String,
    pub channel: Option<String>,
    pub chat_id: Option<String>,
    pub sender: Option<String>,
    pub job_id: Option<String>,
    pub trigger_source: Option<String>,
    pub msg: Option<InboundMessage>,
    pub prompt: Option<String>,
}

impl NewTicket {
    pub fn channel(bot_id: &str, channel: &str, msg: &InboundMessage) -> Self {
        Self {
            // F7: an EMPTY platform message id cannot be deduped
            // honestly — keying on it would collapse every id-less
            // message on the channel into ONE ticket (real work
            // loss). Id-less arrivals get a unique per-arrival key
            // instead: no cross-message dedupe for them, ever.
            id: if msg.id.trim().is_empty() {
                ticket_id(&format!(
                    "chan|{channel}|noid:{}",
                    uuid::Uuid::new_v4().simple()
                ))
            } else {
                channel_ticket_id(channel, &msg.id)
            },
            kind: TicketKind::ChannelMessage,
            bot_id: bot_id.to_string(),
            // Tentative until claim resolves the real session
            // (legacy vs BBP routing string); updated at claim.
            session_id: format!("chan_{channel}_{}", msg.chat_id),
            channel: Some(channel.to_string()),
            chat_id: Some(msg.chat_id.clone()),
            sender: msg.sender.clone(),
            job_id: None,
            trigger_source: None,
            msg: Some(msg.clone()),
            prompt: None,
        }
    }

    pub fn routine_schedule(bot_id: &str, job_id: &str, slot_unix: i64, prompt: String) -> Self {
        Self {
            id: schedule_ticket_id(job_id, slot_unix),
            kind: TicketKind::RoutineSchedule,
            bot_id: bot_id.to_string(),
            session_id: format!("cron_{job_id}"),
            channel: None,
            chat_id: None,
            sender: None,
            job_id: Some(job_id.to_string()),
            trigger_source: Some("schedule".to_string()),
            msg: None,
            prompt: Some(prompt),
        }
    }

    pub fn routine_channel(
        bot_id: &str,
        job_id: &str,
        channel: &str,
        trigger_msg_id: &str,
        trigger_source: String,
        prompt: String,
    ) -> Self {
        Self {
            // N2: the F7a treatment, one hop over — an EMPTY
            // trigger message id cannot be deduped honestly:
            // keying on it would collapse every id-less trigger
            // for this (job, channel) into ONE ticket and suppress
            // later fires as duplicates until prune. Id-less
            // triggers get a unique per-arrival key instead.
            id: if trigger_msg_id.trim().is_empty() {
                ticket_id(&format!(
                    "rchan|{job_id}|{channel}|noid:{}",
                    uuid::Uuid::new_v4().simple()
                ))
            } else {
                routine_channel_ticket_id(job_id, channel, trigger_msg_id)
            },
            kind: TicketKind::RoutineChannel,
            bot_id: bot_id.to_string(),
            session_id: format!("cron_{job_id}"),
            channel: Some(channel.to_string()),
            chat_id: None,
            sender: None,
            job_id: Some(job_id.to_string()),
            trigger_source: Some(trigger_source),
            msg: None,
            prompt: Some(prompt),
        }
    }

    pub fn routine_webhook(
        bot_id: &str,
        job_id: &str,
        delivery_key: &str,
        prompt: String,
    ) -> Self {
        Self {
            id: routine_webhook_ticket_id(job_id, delivery_key),
            kind: TicketKind::RoutineWebhook,
            bot_id: bot_id.to_string(),
            session_id: format!("cron_{job_id}"),
            channel: None,
            chat_id: None,
            sender: None,
            job_id: Some(job_id.to_string()),
            trigger_source: Some("webhook".to_string()),
            msg: None,
            prompt: Some(prompt),
        }
    }

    pub fn routine_email(
        bot_id: &str,
        job_id: &str,
        message_id: &str,
        sender: Option<String>,
        prompt: String,
    ) -> Self {
        Self {
            id: routine_email_ticket_id(job_id, message_id),
            kind: TicketKind::RoutineEmail,
            bot_id: bot_id.to_string(),
            session_id: format!("cron_{job_id}"),
            channel: Some("email".to_string()),
            chat_id: None,
            sender,
            job_id: Some(job_id.to_string()),
            trigger_source: Some("email".to_string()),
            msg: None,
            prompt: Some(prompt),
        }
    }

    /// Web-change fire: the watcher detected a new content hash
    /// for the job's page. `sender` carries the page's host (the
    /// admission record's identity for the change). The ticket id
    /// keys on the content hash, so re-detecting the same change
    /// dedupes instead of double-firing.
    pub fn routine_web_change(
        bot_id: &str,
        job_id: &str,
        content_hash: &str,
        host: Option<String>,
        prompt: String,
    ) -> Self {
        Self {
            id: routine_web_change_ticket_id(job_id, content_hash),
            kind: TicketKind::RoutineWebChange,
            bot_id: bot_id.to_string(),
            session_id: format!("cron_{job_id}"),
            channel: Some("web_change".to_string()),
            chat_id: None,
            sender: host,
            job_id: Some(job_id.to_string()),
            trigger_source: Some("web_change".to_string()),
            msg: None,
            prompt: Some(prompt),
        }
    }

    /// Location fire: the geofence engine confirmed a transition
    /// for the job's place. The ticket id keys on the transition
    /// key (direction + instant), so the same crossing dedupes
    /// instead of double-firing.
    pub fn routine_location(
        bot_id: &str,
        job_id: &str,
        transition_key: &str,
        prompt: String,
    ) -> Self {
        Self {
            id: routine_location_ticket_id(job_id, transition_key),
            kind: TicketKind::RoutineLocation,
            bot_id: bot_id.to_string(),
            session_id: format!("cron_{job_id}"),
            channel: Some("location".to_string()),
            chat_id: None,
            sender: None,
            job_id: Some(job_id.to_string()),
            trigger_source: Some("location".to_string()),
            msg: None,
            prompt: Some(prompt),
        }
    }

    /// Owner test-run (Wave 3): `unique_key` is random per click
    /// (`{now_epoch}-{random}`), so every test-run is its own
    /// ticket. The fire runs through the shared routine segment
    /// exactly like a real fire — same session, same outcome
    /// recording with `trigger_source = "test"` — but it claims no
    /// schedule slot: the job's `last_run_at` / `next_run_at` are
    /// never touched by a test-run.
    pub fn routine_test(bot_id: &str, job_id: &str, prompt: String, unique_key: &str) -> Self {
        Self {
            id: routine_test_ticket_id(job_id, unique_key),
            kind: TicketKind::RoutineTest,
            bot_id: bot_id.to_string(),
            session_id: format!("cron_{job_id}"),
            channel: None,
            chat_id: None,
            sender: None,
            job_id: Some(job_id.to_string()),
            trigger_source: Some("test".to_string()),
            msg: None,
            prompt: Some(prompt),
        }
    }
}

/// Result of an atomic create-if-absent intake.
#[derive(Clone, Debug)]
pub struct Intake {
    pub ticket: Ticket,
    /// True when this call created the ticket; false when an
    /// identical event was already intaked (accept-once).
    pub created: bool,
}

/// Filter for [`TicketStore::list`].
#[derive(Clone, Debug, Default)]
pub struct TicketFilter {
    pub state: Option<TicketState>,
    pub kind: Option<TicketKind>,
    pub bot_id: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TicketFile {
    #[serde(default)]
    tickets: Vec<Ticket>,
}

/// The shared interrupted-turn recovery rules (DESIGN.md §4/§7),
/// applied identically by boot recovery, zombie recovery (F4)
/// and blocked reconciliation: an unconfirmed `attempted`
/// delivery is NEVER resent (→ `unknown` + `needs_human`); a
/// persisted-but-unsent reply goes to send-retry (`failed`, due
/// now — the SEND retries, never the turn); anything else returns
/// to `pending` for re-drive. `note` names the recovery cause
/// (`host restarted` / `zombie_recovered` / …).
fn recover_interrupted(t: &mut Ticket, now: i64, note: &str) {
    if t.state == TicketState::Blocked {
        t.blocked_reason = None;
    }
    if t.delivery.status == DeliveryStatus::Attempted {
        t.delivery.status = DeliveryStatus::Unknown;
        t.state = TicketState::NeedsHuman;
        t.blocked_reason = Some("delivery_unconfirmed".to_string());
        t.note(now, "delivery_unconfirmed", None);
    } else if t.delivery.status == DeliveryStatus::Pending && t.delivery.reply_text.is_some() {
        t.state = TicketState::Failed;
        t.next_attempt_at = Some(now);
        t.note(now, &format!("{note} (delivery pending)"), None);
    } else {
        t.state = TicketState::Pending;
        t.next_attempt_at = None;
        t.note(now, note, None);
    }
}

/// ---------------------------------------------------------------------------
/// Live-execution registry (N1): the set of ticket ids whose
/// execution segment is running IN THIS PROCESS right now.
///
/// F4's zombie recovery originally inferred liveness from age +
/// parklessness. That inference is sound for channel turns (hard
/// 180 s dispatch timeout) but FALSE for routine turns, which
/// have no timeout at any layer and can legitimately run for
/// over 30 minutes unparked (multi-step work, a synchronous
/// `spawn_subagent` await, browser work) — and for their delivery
/// phase, which runs after the turn returns (and after the
/// per-bot turn lock has been released). Age-based recovery
/// could flip such a LIVE routine ticket: the pump's re-drive
/// then burned the shared attempt budget on a `Busy` refusal,
/// could force `needs_human(busy_exhausted)` and record a Busy
/// outcome that F1's dedupe then used to suppress the real
/// outcome, and raced the live turn's own state writes.
///
/// In-process liveness does not need to be inferred: every
/// execution segment (`cron::execute_ticket`,
/// `channel_runner::dispatch_claimed`, and the shared
/// `channel_runner::deliver_ticket_reply` — which also covers
/// both send-retry entries) registers its ticket id here for the
/// WHOLE segment, turn and delivery alike, and zombie recovery /
/// blocked reconciliation never touch a registered ticket.
/// Registrations are refcounted because segments nest (a ticket's
/// delivery runs inside its `execute_ticket` segment).
///
/// A genuinely dead dispatch loses its registration on its own:
/// the guard is RAII, so a panic unwinds it and an aborted /
/// dropped task drops it; a never-started ticket never registers.
/// Once the registration is gone the staleness bound governs
/// recovery exactly as before, so dead routine tickets are still
/// recovered in-process. A process crash empties the registry
/// with the process — boot recovery owns the persisted tickets
/// from there. Deliberate trade-off: a turn hung forever outside
/// any park keeps its registration and is never zombie-recovered;
/// recovery cannot distinguish hung from legitimately long, and
/// disturbing a live turn is the worse failure (it is N1 itself).
/// ---------------------------------------------------------------------------
static LIVE_EXECUTIONS: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();

fn live_executions() -> &'static Mutex<HashMap<String, usize>> {
    LIVE_EXECUTIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// RAII registration of one in-process execution segment for a
/// ticket. Hold it for the whole segment (turn + delivery); the
/// registration ends when the guard drops — normally, on task
/// abort, or on panic unwind.
#[must_use = "the registration ends when the guard is dropped — bind it for the whole execution segment"]
pub struct LiveExecutionGuard {
    ticket_id: String,
}

impl Drop for LiveExecutionGuard {
    fn drop(&mut self) {
        let mut map = live_executions()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        match map.get_mut(&self.ticket_id) {
            Some(n) if *n > 1 => *n -= 1,
            _ => {
                map.remove(&self.ticket_id);
            }
        }
    }
}

/// Register the calling execution segment as live for
/// `ticket_id`. Zombie recovery and blocked reconciliation skip
/// registered tickets unconditionally (any age, parked or not).
pub fn register_live_execution(ticket_id: &str) -> LiveExecutionGuard {
    let mut map = live_executions()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    *map.entry(ticket_id.to_string()).or_insert(0) += 1;
    LiveExecutionGuard {
        ticket_id: ticket_id.to_string(),
    }
}

/// Whether any execution segment for `ticket_id` is live in this
/// process right now.
fn execution_is_live(ticket_id: &str) -> bool {
    live_executions()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .contains_key(ticket_id)
}

/// The durable ticket store: `$BOOM_HOME/tickets.json` in
/// production, in-memory or temp-path in tests.
pub struct TicketStore {
    path: Option<PathBuf>,
    inner: Mutex<TicketFile>,
}

impl TicketStore {
    /// Open (or create lazily on first write) the store at `path`.
    /// A corrupt file is NEVER silently loaded as empty (F6) —
    /// that would discard all outstanding work on the next save:
    /// it is renamed aside (`tickets.json.corrupt-<ts>`), logged
    /// loudly, and the store starts empty with the evidence kept.
    pub fn at_path(path: PathBuf) -> Self {
        let file = match std::fs::read_to_string(&path) {
            Ok(body) => match serde_json::from_str::<TicketFile>(&body) {
                Ok(f) => f,
                Err(e) => {
                    let aside = path.with_file_name(format!(
                        "{}.corrupt-{}",
                        path.file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "tickets.json".to_string()),
                        now_epoch()
                    ));
                    eprintln!(
                        "tickets: {} is corrupt ({e}) — moving it aside to {} and starting empty",
                        path.display(),
                        aside.display()
                    );
                    if let Err(re) = std::fs::rename(&path, &aside) {
                        eprintln!("tickets: failed to move corrupt file aside: {re}");
                    }
                    TicketFile::default()
                }
            },
            Err(_) => TicketFile::default(),
        };
        Self {
            path: Some(path),
            inner: Mutex::new(file),
        }
    }

    /// Production store: `$BOOM_HOME/tickets.json`.
    pub fn production() -> Self {
        Self::at_path(super::state::boom_home_dir().join("tickets.json"))
    }

    /// In-memory store (tests / embedders that never persist).
    pub fn in_memory() -> Self {
        Self {
            path: None,
            inner: Mutex::new(TicketFile::default()),
        }
    }

    fn save_locked(&self, file: &TicketFile) {
        let Some(path) = &self.path else { return };
        // F6: the file holds full inbound payloads + reply texts,
        // so it is written owner-only (0600) via the same atomic
        // helper the other BOOM_HOME secret-adjacent stores use,
        // and save errors are LOGGED, never swallowed — a silently
        // failed save would lose the work ledger of record.
        let body = match serde_json::to_string_pretty(file) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("tickets: failed to serialize {}: {e}", path.display());
                return;
            }
        };
        let (Some(dir), Some(name)) = (
            path.parent(),
            path.file_name().map(|n| n.to_string_lossy().into_owned()),
        ) else {
            eprintln!("tickets: cannot derive store path {}", path.display());
            return;
        };
        if let Err(e) = super::state::atomic_write_secret(dir, &name, &body) {
            eprintln!("tickets: failed to save {}: {e}", path.display());
        }
    }

    /// Atomic create-if-absent: the same event intaked twice
    /// yields ONE ticket; the second call returns the existing
    /// ticket with `created = false`.
    pub fn intake(&self, new: NewTicket) -> Intake {
        let now = now_epoch();
        self.intake_at(new, now)
    }

    pub fn intake_at(&self, new: NewTicket, now: i64) -> Intake {
        let mut file = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(existing) = file.tickets.iter().find(|t| t.id == new.id) {
            return Intake {
                ticket: existing.clone(),
                created: false,
            };
        }
        let mut ticket = Ticket {
            id: new.id,
            kind: new.kind,
            state: TicketState::Pending,
            bot_id: new.bot_id,
            session_id: new.session_id,
            channel: new.channel,
            chat_id: new.chat_id,
            sender: new.sender,
            job_id: new.job_id,
            trigger_source: new.trigger_source,
            msg: new.msg,
            prompt: new.prompt,
            delivery: Delivery::default(),
            attempts: 0,
            next_attempt_at: None,
            last_error: None,
            outcome_note: None,
            blocked_reason: None,
            outcome_recorded: false,
            attention: None,
            created_at: now,
            updated_at: now,
            history: Vec::new(),
        };
        ticket.note(now, "intaked", None);
        file.tickets.push(ticket.clone());
        self.save_locked(&file);
        Intake {
            ticket,
            created: true,
        }
    }

    pub fn get(&self, id: &str) -> Option<Ticket> {
        let file = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        file.tickets.iter().find(|t| t.id == id).cloned()
    }

    pub fn list(&self, filter: &TicketFilter) -> Vec<Ticket> {
        let file = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        file.tickets
            .iter()
            .filter(|t| filter.state.is_none_or(|s| t.state == s))
            .filter(|t| filter.kind.is_none_or(|k| t.kind == k))
            .filter(|t| {
                filter
                    .bot_id
                    .as_deref()
                    .is_none_or(|b| t.bot_id == b)
            })
            .cloned()
            .collect()
    }

    /// The ticket a turn on `session_id` belongs to — the join
    /// key for digests / approvals in the trace workstream.
    ///
    /// Resolution semantics (F2): a session id is shared by every
    /// ticket of a chat / routine job, so newest-wins is wrong —
    /// a freshly intaked `pending` ticket for the NEXT message
    /// would shadow the ticket whose turn is running right now.
    /// Prefer the session's LIVE ticket: `running`/`blocked`
    /// first, then `claimed`, then the newest remaining
    /// non-terminal ticket (`pending`/`failed`/`needs_human`).
    /// A terminal (`done`) ticket is returned only when no live
    /// or non-terminal ticket exists for the session (late stamps
    /// for a just-finished turn still resolve). Within a rank,
    /// newest `created_at` wins (ties: later intake wins).
    pub fn by_session(&self, session_id: &str) -> Option<Ticket> {
        fn rank(state: TicketState) -> u8 {
            match state {
                TicketState::Running | TicketState::Blocked => 5,
                TicketState::Claimed => 4,
                TicketState::Pending | TicketState::Failed => 3,
                TicketState::NeedsHuman => 2,
                TicketState::Done => 1,
            }
        }
        let file = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        file.tickets
            .iter()
            .enumerate()
            .filter(|(_, t)| t.session_id == session_id)
            .max_by_key(|(idx, t)| (rank(t.state), t.created_at, *idx))
            .map(|(_, t)| t.clone())
    }

    /// Guarded state transition: succeeds only when the ticket is
    /// currently in one of `from`. Returns the updated ticket.
    pub fn transition(
        &self,
        id: &str,
        from: &[TicketState],
        to: TicketState,
        note: &str,
    ) -> Option<Ticket> {
        self.transition_at(id, from, to, note, now_epoch())
    }

    pub fn transition_at(
        &self,
        id: &str,
        from: &[TicketState],
        to: TicketState,
        note: &str,
        now: i64,
    ) -> Option<Ticket> {
        let mut file = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let ticket = file.tickets.iter_mut().find(|t| t.id == id)?;
        if !from.contains(&ticket.state) {
            return None;
        }
        ticket.state = to;
        ticket.note(now, note, None);
        let out = ticket.clone();
        self.save_locked(&file);
        Some(out)
    }

    /// Patch arbitrary fields under the lock (delivery updates,
    /// error stamps, session resolution). Persists before return.
    pub fn update(&self, id: &str, patch: impl FnOnce(&mut Ticket)) -> Option<Ticket> {
        self.update_at(id, now_epoch(), patch)
    }

    pub fn update_at(
        &self,
        id: &str,
        now: i64,
        patch: impl FnOnce(&mut Ticket),
    ) -> Option<Ticket> {
        let mut file = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let ticket = file.tickets.iter_mut().find(|t| t.id == id)?;
        patch(ticket);
        ticket.updated_at = now;
        let out = ticket.clone();
        self.save_locked(&file);
        Some(out)
    }

    /// Record a failed turn attempt: back to `failed` with the
    /// backoff-scheduled `next_attempt_at`, or — when the attempt
    /// budget is exhausted — to `needs_human`. Returns the ticket.
    pub fn fail_attempt(&self, id: &str, error: &str, exhausted_reason: &str) -> Option<Ticket> {
        self.fail_attempt_at(id, error, exhausted_reason, now_epoch())
    }

    pub fn fail_attempt_at(
        &self,
        id: &str,
        error: &str,
        exhausted_reason: &str,
        now: i64,
    ) -> Option<Ticket> {
        let mut file = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let ticket = file.tickets.iter_mut().find(|t| t.id == id)?;
        ticket.last_error = Some(error.to_string());
        if ticket.attempts >= MAX_ATTEMPTS {
            ticket.state = TicketState::NeedsHuman;
            ticket.blocked_reason = Some(exhausted_reason.to_string());
            ticket.next_attempt_at = None;
            ticket.note(now, "retry_exhausted", Some(error.to_string()));
        } else {
            ticket.state = TicketState::Failed;
            ticket.next_attempt_at = Some(now + turn_backoff_secs(ticket.attempts));
            ticket.note(now, "attempt_failed", Some(error.to_string()));
        }
        let out = ticket.clone();
        self.save_locked(&file);
        Some(out)
    }

    /// Claim due work, oldest first: `pending` tickets, plus
    /// `failed` tickets whose `next_attempt_at` is due. Claiming
    /// is the guarded `→ claimed` transition + `attempts += 1`,
    /// done under one lock so the live path and the pump can
    /// never both win the same ticket. Channel tickets are
    /// additionally limited to one non-terminal ticket per
    /// `(channel, chat_id)` in flight.
    pub fn claim_due(&self, now: i64, limit: usize) -> Vec<Ticket> {
        let mut file = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        // Chats that already have a ticket in flight.
        let mut busy_chats: HashSet<(String, String)> = file
            .tickets
            .iter()
            .filter(|t| {
                t.kind == TicketKind::ChannelMessage
                    && matches!(
                        t.state,
                        TicketState::Claimed | TicketState::Running | TicketState::Blocked
                    )
            })
            .filter_map(|t| Some((t.channel.clone()?, t.chat_id.clone()?)))
            .collect();
        let mut order: Vec<usize> = (0..file.tickets.len()).collect();
        order.sort_by_key(|&i| (file.tickets[i].created_at, file.tickets[i].id.clone()));
        let mut claimed = Vec::new();
        for i in order {
            if claimed.len() >= limit {
                break;
            }
            let t = &file.tickets[i];
            let due = t.state == TicketState::Pending
                || (t.state == TicketState::Failed
                    && t.next_attempt_at.is_some_and(|at| at <= now));
            if !due {
                continue;
            }
            if t.kind == TicketKind::ChannelMessage {
                if let (Some(ch), Some(chat)) = (&t.channel, &t.chat_id) {
                    if busy_chats.contains(&(ch.clone(), chat.clone())) {
                        continue;
                    }
                }
            }
            let t = &mut file.tickets[i];
            t.state = TicketState::Claimed;
            t.attempts += 1;
            t.next_attempt_at = None;
            t.note(now, "claimed", None);
            if t.kind == TicketKind::ChannelMessage {
                if let (Some(ch), Some(chat)) = (&t.channel, &t.chat_id) {
                    busy_chats.insert((ch.clone(), chat.clone()));
                }
            }
            claimed.push(t.clone());
        }
        if !claimed.is_empty() {
            self.save_locked(&file);
        }
        claimed
    }

    /// Claim ONE specific pending ticket (the live channel path
    /// claims the ticket it just intaked). Guarded: only a
    /// `pending` ticket can be claimed this way.
    pub fn claim_one(&self, id: &str, now: i64) -> Option<Ticket> {
        let mut file = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let ticket = file.tickets.iter_mut().find(|t| t.id == id)?;
        if ticket.state != TicketState::Pending {
            return None;
        }
        ticket.state = TicketState::Claimed;
        ticket.attempts += 1;
        ticket.next_attempt_at = None;
        ticket.note(now, "claimed", None);
        let out = ticket.clone();
        self.save_locked(&file);
        Some(out)
    }

    /// Boot recovery: interrupted (`claimed`/`running`) tickets go
    /// back to `pending` with a `host restarted` note — EXCEPT the
    /// delivery cases (DESIGN.md §4): an unconfirmed `attempted`
    /// delivery is never resent (→ `unknown` + `needs_human`), and
    /// a persisted-but-unsent reply goes to send-retry (`failed`,
    /// due now) instead of turn-retry. Also prunes `done` tickets
    /// older than the retention window. Returns the tickets whose
    /// state changed.
    pub fn recover_on_boot(&self, now: i64) -> Vec<Ticket> {
        let mut file = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let mut changed = Vec::new();
        for t in file.tickets.iter_mut() {
            // `Blocked` included (IDEA 1 follow-up): a ticket blocked
            // on a broker park when the host died can never be
            // unblocked by that park — broker pendings are in-memory
            // — so it recovers exactly like a running one instead of
            // stranding in `blocked` forever.
            if !matches!(
                t.state,
                TicketState::Claimed | TicketState::Running | TicketState::Blocked
            ) {
                continue;
            }
            recover_interrupted(t, now, "host restarted");
            changed.push(t.clone());
        }
        file.tickets.retain(|t| {
            !(t.is_terminal_done() && now - t.updated_at > DONE_RETENTION_SECS)
        });
        self.save_locked(&file);
        changed
    }

    /// In-process zombie recovery (F4, N1): a `claimed`/`running`
    /// ticket whose turn is provably not live — NO live execution
    /// registered for it in this process (see
    /// [`register_live_execution`]), its session has NO live
    /// broker park, AND its last update is older than
    /// [`ZOMBIE_STALE_SECS`] — is recovered with the same rules
    /// as boot recovery and becomes re-drivable by the pump in
    /// this process, instead of stranding until restart (and
    /// deadlocking its chat's queue: `claim_due` treats it as in
    /// flight forever). A genuinely live turn is never touched:
    /// its execution segment holds a registration for the whole
    /// turn AND its delivery phase, at any age, parked or not —
    /// the registry check is what makes this sound for routine
    /// turns, which have no timeout and can outlive the staleness
    /// bound unparked. A dead dispatch has no registration (RAII
    /// guard dropped on panic/abort/completion; a never-started
    /// claim never registered), so the age + park guards govern
    /// it exactly as before. Returns the tickets whose state
    /// changed.
    pub fn recover_zombies(&self, live_park_sessions: &HashSet<String>) -> Vec<Ticket> {
        self.recover_zombies_at(live_park_sessions, now_epoch())
    }

    pub fn recover_zombies_at(
        &self,
        live_park_sessions: &HashSet<String>,
        now: i64,
    ) -> Vec<Ticket> {
        let mut file = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let mut changed = Vec::new();
        for t in file.tickets.iter_mut() {
            if !matches!(t.state, TicketState::Claimed | TicketState::Running) {
                continue;
            }
            // N1: a live execution (turn or delivery, any kind,
            // any age) is never disturbed — this check comes
            // first and is unconditional.
            if execution_is_live(&t.id) {
                continue;
            }
            if live_park_sessions.contains(&t.session_id) {
                continue;
            }
            if now - t.updated_at < ZOMBIE_STALE_SECS {
                continue;
            }
            recover_interrupted(t, now, "zombie_recovered");
            changed.push(t.clone());
        }
        if !changed.is_empty() {
            self.save_locked(&file);
        }
        changed
    }

    /// Anti-stranding reconciliation (IDEA 1 follow-up, F4): a
    /// ticket in `blocked` whose session has NO live broker park,
    /// which has NO live execution registered in this process
    /// (N1 — a blocked ticket's turn is still inside its
    /// execution segment, e.g. on the eager park-resolution path),
    /// AND which has been blocked beyond [`ZOMBIE_STALE_SECS`] is
    /// a leftover — every real park resolution unblocks eagerly,
    /// and a live park lasts at most the broker timeout (900 s,
    /// well under the bound), so a stale parkless blocked ticket
    /// with no live execution has its turn provably gone. It
    /// re-enters the re-drivable states via the shared recovery
    /// rules (`pending` for a fresh re-drive; the delivery
    /// branches exactly as at boot) instead of landing in
    /// `running`, which nothing re-drives. A fresh parkless
    /// blocked ticket is left alone: its turn may still be
    /// finishing on the resolution path. Returns the tickets
    /// whose state changed.
    pub fn reconcile_blocked(&self, live_park_sessions: &HashSet<String>) -> Vec<Ticket> {
        self.reconcile_blocked_at(live_park_sessions, now_epoch())
    }

    pub fn reconcile_blocked_at(
        &self,
        live_park_sessions: &HashSet<String>,
        now: i64,
    ) -> Vec<Ticket> {
        let mut file = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let mut changed = Vec::new();
        for t in file.tickets.iter_mut() {
            if t.state != TicketState::Blocked {
                continue;
            }
            if execution_is_live(&t.id) {
                continue;
            }
            if live_park_sessions.contains(&t.session_id) {
                continue;
            }
            if now - t.updated_at < ZOMBIE_STALE_SECS {
                continue;
            }
            recover_interrupted(t, now, "blocked_reconciled_no_live_park");
            changed.push(t.clone());
        }
        if !changed.is_empty() {
            self.save_locked(&file);
        }
        changed
    }

    /// Human requeue: `needs_human` / `failed` → `pending` with the
    /// attempt budget reset. A delivery left `attempted`/`unknown`
    /// with a stored reply is reset to `pending` — the human
    /// explicitly accepts the resend risk by requeueing.
    pub fn requeue(&self, id: &str) -> Option<Ticket> {
        self.requeue_at(id, now_epoch())
    }

    pub fn requeue_at(&self, id: &str, now: i64) -> Option<Ticket> {
        let mut file = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let ticket = file.tickets.iter_mut().find(|t| t.id == id)?;
        if !matches!(ticket.state, TicketState::NeedsHuman | TicketState::Failed) {
            return None;
        }
        ticket.state = TicketState::Pending;
        ticket.attempts = 0;
        ticket.next_attempt_at = None;
        ticket.blocked_reason = None;
        if ticket.delivery.reply_text.is_some()
            && matches!(
                ticket.delivery.status,
                DeliveryStatus::Attempted | DeliveryStatus::Unknown
            )
        {
            ticket.delivery.status = DeliveryStatus::Pending;
            ticket.delivery.attempts = 0;
        }
        ticket.note(now, "requeued_by_human", None);
        let out = ticket.clone();
        self.save_locked(&file);
        Some(out)
    }

    /// Human discard: → `done` with note `discarded_by_human`.
    /// Only from `needs_human` / `failed` (DESIGN §2/§3, F5):
    /// discarding a `pending`/`claimed`/`running`/`blocked`
    /// ticket is refused — those states have (or may imminently
    /// have) a live turn whose completion writes would otherwise
    /// resurrect the discarded ticket and still send its reply.
    /// With the guard, a discarded ticket never has a live turn.
    pub fn discard(&self, id: &str) -> Option<Ticket> {
        let now = now_epoch();
        let mut file = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let ticket = file.tickets.iter_mut().find(|t| t.id == id)?;
        if !matches!(ticket.state, TicketState::NeedsHuman | TicketState::Failed) {
            return None;
        }
        ticket.state = TicketState::Done;
        ticket.outcome_note = Some("discarded_by_human".to_string());
        ticket.blocked_reason = None;
        ticket.next_attempt_at = None;
        ticket.note(now, "discarded_by_human", None);
        let out = ticket.clone();
        self.save_locked(&file);
        Some(out)
    }

    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .tickets
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// ---------------------------------------------------------------------------
/// Trace propagation (IDEA 1 follow-up): the ONE store instance of the
/// running server, installed by `AppState` construction so layers that
/// never see `AppState` — the wiring layer (turn digests), the global
/// permission broker (audit lines, park → `blocked` wiring) and the
/// ReAct loop (subagent job records) — can still join a turn to its
/// ticket by session id. There is exactly one production `AppState`
/// per process; a later construction replaces the installation (the
/// newest server wins). Absent an installation every helper below is
/// a no-op / `None`, which is how tests and non-server embedders stay
/// byte-identical to the pre-ticket behaviour.
/// ---------------------------------------------------------------------------
static INSTALLED_STORE: OnceLock<RwLock<Option<Arc<TicketStore>>>> = OnceLock::new();

fn installed_slot() -> &'static RwLock<Option<Arc<TicketStore>>> {
    INSTALLED_STORE.get_or_init(|| RwLock::new(None))
}

/// Install `store` as the process-wide ticket store for trace joins.
pub fn install_ticket_store(store: Arc<TicketStore>) {
    if let Ok(mut slot) = installed_slot().write() {
        *slot = Some(store);
    }
}

/// The installed ticket store, if a server state was constructed.
pub fn installed_ticket_store() -> Option<Arc<TicketStore>> {
    installed_slot().read().ok().and_then(|s| s.clone())
}

/// The id of the ticket that ran (or is running) on `session_id`,
/// resolved through the installed store's `by_session` join. `None`
/// for direct-chat turns and whenever no store is installed — the
/// trace sinks treat `None` as "no ticket", never as an error.
pub fn ticket_id_for_session(session_id: &str) -> Option<String> {
    installed_ticket_store()?.by_session(session_id).map(|t| t.id)
}

/// Park → `blocked`: a broker park was created for a turn on
/// `session_id`; move its ticket `running → blocked` with the pinned
/// reason. Guarded, so a ticket in any other state (already done,
/// not yet running, direct chat) is untouched. Returns the ticket id
/// when a transition happened.
pub fn block_ticket_for_park(session_id: &str) -> Option<String> {
    let store = installed_ticket_store()?;
    let ticket = store.by_session(session_id)?;
    if ticket.state != TicketState::Running {
        return None;
    }
    store.update(&ticket.id, |t| {
        t.blocked_reason = Some("awaiting_approval".to_string());
    })?;
    store
        .transition(
            &ticket.id,
            &[TicketState::Running],
            TicketState::Blocked,
            "blocked_awaiting_approval",
        )
        .map(|t| t.id)
}

/// Park resolved → back to `running`: move a `blocked` ticket whose
/// session parked back to `running` and clear the park reason.
/// Guarded on `Blocked`, so a ticket that meanwhile reached a
/// terminal state (or was reconciled by the pump) is untouched.
pub fn unblock_ticket_after_park(session_id: &str) -> Option<String> {
    let store = installed_ticket_store()?;
    let ticket = store.by_session(session_id)?;
    if ticket.state != TicketState::Blocked {
        return None;
    }
    let out = store.transition(
        &ticket.id,
        &[TicketState::Blocked],
        TicketState::Running,
        "approval_resolved",
    )?;
    store.update(&ticket.id, |t| {
        if t.blocked_reason.as_deref() == Some("awaiting_approval") {
            t.blocked_reason = None;
        }
    });
    Some(out.id)
}

impl std::fmt::Debug for TicketStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TicketStore")
            .field("path", &self.path)
            .field("tickets", &self.len())
            .finish()
    }
}

/// Cap stored reply text at [`REPLY_TEXT_CAP`] chars.
pub fn cap_reply(text: &str) -> String {
    let mut out: String = text.chars().take(REPLY_TEXT_CAP).collect();
    if text.chars().count() > REPLY_TEXT_CAP {
        out.push('…');
    }
    out
}

// ---------------------------------------------------------------------------
// Pump: boot recovery + due-ticket re-drive.
// ---------------------------------------------------------------------------

/// Spawn the ticket pump. Called ONLY from the real serve paths
/// alongside `channel_runner::spawn` — never from `AppState`
/// construction. Boot recovery runs once, synchronously inside
/// the spawned task before the first claim pass.
pub fn spawn_pump(state: super::state::AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let recovered = state.tickets.recover_on_boot(now_epoch());
        if !recovered.is_empty() {
            state.api_log(format!(
                "tickets: boot recovery touched {} ticket(s)",
                recovered.len()
            ));
        }
        loop {
            pump_once(&state).await;
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    })
}

/// One pump pass: claim due tickets (global cap aligned with the
/// channel runner's `MAX_CONCURRENT_TURNS`) and re-drive each
/// through the same post-gate dispatch the live path uses.
pub async fn pump_once(state: &super::state::AppState) {
    // Anti-stranding: a blocked ticket with no live broker park for
    // its session returns to running before anything claims work.
    let live: HashSet<String> = super::approvals::pending_session_ids()
        .into_iter()
        .collect();
    let reconciled = state.tickets.reconcile_blocked(&live);
    if !reconciled.is_empty() {
        state.api_log(format!(
            "tickets: reconciled {} blocked ticket(s) with no live park",
            reconciled.len()
        ));
    }
    // F4/N1: in-process zombie recovery — a claimed/running
    // ticket with no live execution registered, no live park and
    // no update beyond the staleness bound has no live turn
    // behind it; recover it so this same pass can re-drive it
    // instead of stranding it until restart.
    let zombies = state.tickets.recover_zombies(&live);
    if !zombies.is_empty() {
        state.api_log(format!(
            "tickets: recovered {} zombie ticket(s) with no live turn",
            zombies.len()
        ));
    }
    // F1: a routine fire that crashed between its send and its
    // outcome recording leaves a terminal ticket with no
    // CronOutcome — record it (once, keyed by the ticket) here.
    super::cron::sweep_unrecorded_outcomes(state);
    // Follow-up: a scheduler claim whose host died BEFORE the
    // fire's ticket was intaked leaves no ticket at all — record
    // the slot as missed (once, keyed by its deterministic id).
    super::cron::sweep_missed_schedule_slots(state);
    let due = state.tickets.claim_due(now_epoch(), 4);
    for ticket in due {
        let state = state.clone();
        tokio::spawn(async move {
            redrive(&state, ticket).await;
        });
    }
}

/// Re-drive one claimed ticket. Channel tickets with a persisted
/// unsent reply retry the SEND only; other channel tickets go
/// through the shared claimed dispatch; routine tickets re-enter
/// the shared fire segment with their stored prompt.
async fn redrive(state: &super::state::AppState, ticket: Ticket) {
    match ticket.kind {
        TicketKind::ChannelMessage => {
            let Some(msg) = ticket.msg.clone() else {
                let _ = state.tickets.update(&ticket.id, |t| {
                    t.state = TicketState::NeedsHuman;
                    t.blocked_reason = Some("payload_missing".to_string());
                });
                return;
            };
            let channel = ticket.channel.clone().unwrap_or_default();
            // Send-retry: a persisted reply means the turn already
            // ran — never re-run it.
            if ticket.delivery.reply_text.is_some()
                && ticket.delivery.status == DeliveryStatus::Pending
            {
                super::channel_runner::retry_ticket_delivery(state, &ticket).await;
                return;
            }
            let Some(binding) = state.channels.auto_reply_binding(&channel) else {
                let _ = state.tickets.update(&ticket.id, |t| {
                    t.state = TicketState::NeedsHuman;
                    t.blocked_reason = Some("binding_missing".to_string());
                });
                return;
            };
            if binding.bot_id != ticket.bot_id {
                let _ = state.tickets.update(&ticket.id, |t| {
                    t.state = TicketState::NeedsHuman;
                    t.blocked_reason = Some("binding_changed".to_string());
                });
                return;
            }
            let _ = state.tickets.transition(
                &ticket.id,
                &[TicketState::Claimed],
                TicketState::Running,
                "pump_redrive",
            );
            super::channel_runner::dispatch_claimed(
                state,
                &ticket.id,
                &channel,
                &binding,
                msg,
                is_redrive(&ticket),
            )
            .await;
        }
        TicketKind::RoutineSchedule
        | TicketKind::RoutineChannel
        | TicketKind::RoutineWebhook
        | TicketKind::RoutineEmail
        | TicketKind::RoutineWebChange
        | TicketKind::RoutineLocation
        | TicketKind::RoutineTest => {
            // Send-retry for a routine whose turn already produced
            // the reply but whose delivery failed.
            if ticket.delivery.reply_text.is_some()
                && ticket.delivery.status == DeliveryStatus::Pending
            {
                super::cron::retry_ticket_delivery(state, &ticket).await;
                return;
            }
            let Some(job_id) = ticket.job_id.clone() else {
                return;
            };
            let jobs = crate::tools::cron::list_jobs_at(
                &super::state::boom_home_dir(),
                None,
            );
            let Some(job) = jobs.into_iter().find(|j| j.id == job_id) else {
                let _ = state.tickets.update(&ticket.id, |t| {
                    t.state = TicketState::NeedsHuman;
                    t.blocked_reason = Some("job_missing".to_string());
                });
                return;
            };
            // Pause / disabled gate (bug hunt 2026-11-05, Bug C):
            // every other automatic fire path refuses a paused or
            // disabled job — the scheduler claim (`take_due_jobs_at`
            // checks `enabled && !paused`), the channel matcher and
            // the webhook route (paused → uniform 404) — and the
            // job's own contract is "no automatic path fires it"
            // while paused. The pump is an automatic path too: a
            // ticket intaked just before the owner paused/disabled
            // the routine (or a retry left outstanding when the
            // failure guardrail auto-disabled it) must not fire.
            // Defer WITHOUT dropping the work and WITHOUT burning
            // the attempt this claim just counted: back to `failed`,
            // due again in 5 minutes, so resuming the routine lets
            // a later pump pass pick it up. (Delivery-only retries
            // returned above, before this gate: sending an
            // already-produced reply is not a fire.)
            if !job.enabled || job.paused {
                let now = now_epoch();
                let _ = state.tickets.update(&ticket.id, |t| {
                    t.state = TicketState::Failed;
                    t.attempts = t.attempts.saturating_sub(1);
                    t.next_attempt_at = Some(now + 300);
                    t.note(now, "deferred_routine_inactive", None);
                });
                return;
            }
            // Accept-mode re-check: admission ran when the ticket
            // was intaked, but the mode is the owner's STANDING
            // instruction for externally-triggered work — if it has
            // since been set to Off, an automatic re-drive must
            // not fire the ticket either (the same reasoning as
            // the pause gate above: the pump is an automatic
            // path). Deferred with the same mechanics — no fire,
            // no attempt burned, due again in 5 minutes — so
            // switching the mode back lets a later pass pick the
            // work up, and the ticket's history note records
            // truthfully why it did not fire. Scheduled fires and
            // owner test-runs carry no admission and are not gated
            // here; delivery-only retries returned above, before
            // this gate, exactly like the pause gate.
            if matches!(
                ticket.kind,
                TicketKind::RoutineChannel
                    | TicketKind::RoutineWebhook
                    | TicketKind::RoutineEmail
                    | TicketKind::RoutineWebChange
                    | TicketKind::RoutineLocation
            ) && job.accept_mode == crate::tools::cron::AcceptMode::Off
            {
                let now = now_epoch();
                let _ = state.tickets.update(&ticket.id, |t| {
                    t.state = TicketState::Failed;
                    t.attempts = t.attempts.saturating_sub(1);
                    t.next_attempt_at = Some(now + 300);
                    t.note(now, "deferred_accept_mode_off", None);
                });
                return;
            }
            let _ = state.tickets.transition(
                &ticket.id,
                &[TicketState::Claimed],
                TicketState::Running,
                "pump_redrive",
            );
            super::cron::execute_ticket(state, &job, &ticket).await;
        }
    }
}

#[cfg(test)]
#[path = "tickets_tests.rs"]
mod tests;
