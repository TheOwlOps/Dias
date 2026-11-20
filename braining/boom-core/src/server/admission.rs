//! Authorization at intake: ONE shared admission evaluator
//! for every proactive / externally-triggered source of bot work —
//! routine channel-message triggers, routine webhooks, routine
//! email triggers, routine web-change triggers, routine location
//! triggers, and direct channel messages to a bound bot.
//!
//! The evaluator is pure: it takes the event, the effective config
//! (per-bot sender allowlist, per-channel-binding sender allowlist,
//! the routine's accept mode, the trigger's exact sender filter and
//! bot-message opt-in) and returns a [`Verdict`]. Callers record the
//! verdict with [`record_decision`] (append-only audit at
//! `$BOOM_HOME/admission-decisions.jsonl`, 0600) and act on it:
//! Admit → today's flow unchanged; Observe → audit only, no ticket,
//! no fire, no turn; Ignore → audit only, dropped.
//!
//! Hard rule (DESIGN §4): a bot-originated sender NEVER reaches
//! admission through an allowlist. The only bot-fire path is the
//! pre-existing explicit per-routine `allow_bot_messages` opt-in,
//! composed with the accept mode.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::state::{boom_home_dir, now_epoch};
use crate::tools::cron::AcceptMode;

/// One allowlist entry: a sender identity on one channel. The
/// identity is exactly the `InboundMessage.sender` string the
/// channel adapters produce (Telegram `@name` / numeric id, raw ids
/// elsewhere); matching is exact after trim, like the routine
/// trigger's `sender` filter.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowedSender {
    pub channel: String,
    pub sender_id: String,
}

/// Validate + normalize an allowlist from a JSON array of
/// `{channel, sender_id}` objects (owner API bodies / bot patches):
/// trims, drops nothing silently — a malformed entry is an error —
/// and dedupes exact repeats.
pub fn parse_allowed_senders(value: &Value) -> Result<Vec<AllowedSender>, String> {
    let arr = value
        .as_array()
        .ok_or_else(|| "sender_allowlist must be an array".to_string())?;
    let mut out: Vec<AllowedSender> = Vec::new();
    for item in arr {
        let channel = item
            .get("channel")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "sender_allowlist entries need a non-empty 'channel'".to_string())?;
        let sender_id = item
            .get("sender_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "sender_allowlist entries need a non-empty 'sender_id'".to_string())?;
        let entry = AllowedSender {
            channel: channel.to_string(),
            sender_id: sender_id.to_string(),
        };
        if !out.contains(&entry) {
            out.push(entry);
        }
    }
    Ok(out)
}

/// Is `list` enforced for `channel`, and if so does `sender` pass?
/// A list is enforced for a channel iff it holds at least one entry
/// for that channel (a telegram-only list does not gate discord).
/// Returns `None` when the list is not enforced for this channel.
fn list_verdict(list: &[AllowedSender], channel: &str, sender: Option<&str>) -> Option<bool> {
    let mut enforced = false;
    for e in list {
        if e.channel == channel {
            enforced = true;
            if sender == Some(e.sender_id.as_str()) {
                return Some(true);
            }
        }
    }
    if enforced {
        Some(false)
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SenderKind {
    Human,
    Bot,
    System,
    Unknown,
}

impl SenderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            SenderKind::Human => "human",
            SenderKind::Bot => "bot",
            SenderKind::System => "system",
            SenderKind::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdmissionSource {
    RoutineChannel,
    RoutineWebhook,
    RoutineEmail,
    RoutineWebChange,
    RoutineLocation,
    ChannelMessage,
}

impl AdmissionSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            AdmissionSource::RoutineChannel => "routine_channel",
            AdmissionSource::RoutineWebhook => "routine_webhook",
            AdmissionSource::RoutineEmail => "routine_email",
            AdmissionSource::RoutineWebChange => "routine_web_change",
            AdmissionSource::RoutineLocation => "routine_location",
            AdmissionSource::ChannelMessage => "channel_message",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Admit,
    Observe,
    Ignore,
}

impl Decision {
    pub fn as_str(&self) -> &'static str {
        match self {
            Decision::Admit => "admitted",
            Decision::Observe => "observed",
            Decision::Ignore => "ignored",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub decision: Decision,
    pub reason: &'static str,
}

fn verdict(decision: Decision, reason: &'static str) -> Verdict {
    Verdict { decision, reason }
}

/// Everything the evaluator needs. Lists are the EFFECTIVE lists for
/// this bot+channel (callers resolve the channel-binding list only
/// when the binding's bot is this bot — DESIGN §2).
pub struct AdmissionInput<'a> {
    pub source: AdmissionSource,
    pub channel: &'a str,
    pub sender: Option<&'a str>,
    pub sender_kind: SenderKind,
    /// Routine accept mode; ignored for `ChannelMessage` (direct
    /// conversations have no mode — allowlist only).
    pub accept_mode: AcceptMode,
    pub bot_allowlist: &'a [AllowedSender],
    pub channel_allowlist: &'a [AllowedSender],
    /// The routine trigger's exact-match sender filter (routine
    /// channel source only; the matcher already applied it — this is
    /// the composed re-check).
    pub exact_sender_filter: Option<&'a str>,
    /// The routine trigger's `allow_bot_messages` opt-in.
    pub allow_bot_messages: bool,
}

/// The one shared evaluator (DESIGN §3 matrix).
pub fn evaluate(input: &AdmissionInput) -> Verdict {
    // Off wins over everything, for every sender kind.
    if input.source != AdmissionSource::ChannelMessage && input.accept_mode == AcceptMode::Off {
        return verdict(Decision::Ignore, "mode_off");
    }

    // Bot-originated senders: never admitted via an allowlist (the
    // lists are not even consulted). The single exception is the
    // pre-existing explicit per-routine opt-in on channel triggers,
    // composed with the accept mode.
    if input.sender_kind == SenderKind::Bot {
        // Email triggers share the channel rule: self-sent mail
        // (from the mailbox's own address) is bot-originated, and
        // the same explicit per-routine opt-in is the only way in.
        if (input.source == AdmissionSource::RoutineChannel
            || input.source == AdmissionSource::RoutineEmail)
            && input.allow_bot_messages
        {
            return match input.accept_mode {
                AcceptMode::Auto => verdict(Decision::Admit, "bot_message_opt_in"),
                AcceptMode::Observe => verdict(Decision::Observe, "bot_opt_in_observe"),
                AcceptMode::Off => verdict(Decision::Ignore, "mode_off"),
            };
        }
        // Direct channel messages never reach here (self-echo is the
        // gate's own case); a bot-kind sender anywhere else is
        // dropped, never observed-or-admitted via a list.
        return verdict(Decision::Ignore, "bot_sender");
    }

    // Webhooks carry no extractable sender: allowlists do not apply
    // (DESIGN §3). The mode is the whole admission control.
    if input.source != AdmissionSource::RoutineWebhook {
        // Composed exact sender filter (routine triggers).
        if let Some(want) = input.exact_sender_filter {
            if input.sender != Some(want) {
                return verdict(Decision::Ignore, "sender_filter_mismatch");
            }
        }
        // Allowlists: bot list AND channel list, each only when
        // enforced for this channel (intersection).
        let sender = input.sender.map(str::trim).filter(|s| !s.is_empty());
        let mut any_enforced = false;
        for list in [input.bot_allowlist, input.channel_allowlist] {
            match list_verdict(list, input.channel, sender) {
                Some(true) => any_enforced = true,
                Some(false) => return verdict(Decision::Ignore, "not_on_allowlist"),
                None => {}
            }
        }
        if input.source == AdmissionSource::ChannelMessage {
            return if any_enforced {
                verdict(Decision::Admit, "allowlist_pass")
            } else {
                verdict(Decision::Admit, "admitted")
            };
        }
        return match input.accept_mode {
            AcceptMode::Auto => {
                if any_enforced {
                    verdict(Decision::Admit, "allowlist_pass")
                } else {
                    verdict(Decision::Admit, "admitted")
                }
            }
            AcceptMode::Observe => verdict(Decision::Observe, "mode_observe"),
            AcceptMode::Off => verdict(Decision::Ignore, "mode_off"),
        };
    }

    match input.accept_mode {
        AcceptMode::Auto => verdict(Decision::Admit, "admitted"),
        AcceptMode::Observe => verdict(Decision::Observe, "mode_observe"),
        AcceptMode::Off => verdict(Decision::Ignore, "mode_off"),
    }
}

// ---------------------------------------------------------------------------
// Audit log + read model
// ---------------------------------------------------------------------------

/// One admission decision, as stored in the jsonl audit and served
/// by `GET /api/admission/decisions`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AdmissionRecord {
    pub ts: i64,
    pub source: String,
    pub bot_id: String,
    pub channel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
    pub sender_kind: String,
    pub decision: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// The real ticket id when admitted; the would-be ticket id
    /// (same deterministic derivation) when observed/ignored.
    pub ticket_id: String,
}

pub fn audit_path() -> PathBuf {
    boom_home_dir().join("admission-decisions.jsonl")
}

pub fn audit_path_at(home: &Path) -> PathBuf {
    home.join("admission-decisions.jsonl")
}

/// Append one record, approvals-audit style: best-effort (a failed
/// write never fails the event), 0600 from creation, tightened on
/// every append.
pub fn record_decision_at(home: &Path, record: &AdmissionRecord) {
    let path = audit_path_at(home);
    let Ok(text) = serde_json::to_string(record) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    if let Ok(mut file) = options.open(&path) {
        let _ = writeln!(file, "{text}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
}

/// Append one record to the production audit log.
pub fn record_decision(record: &AdmissionRecord) {
    record_decision_at(&boom_home_dir(), record);
}

/// Build a record from an evaluation outcome.
#[allow(clippy::too_many_arguments)]
pub fn make_record(
    source: AdmissionSource,
    bot_id: &str,
    channel: &str,
    chat_id: Option<&str>,
    sender: Option<&str>,
    sender_kind: SenderKind,
    v: &Verdict,
    job_id: Option<&str>,
    ticket_id: String,
) -> AdmissionRecord {
    AdmissionRecord {
        ts: now_epoch(),
        source: source.as_str().to_string(),
        bot_id: bot_id.to_string(),
        channel: channel.to_string(),
        chat_id: chat_id.map(str::to_string),
        sender: sender.map(str::to_string),
        sender_kind: sender_kind.as_str().to_string(),
        decision: v.decision.as_str().to_string(),
        reason: v.reason.to_string(),
        job_id: job_id.map(str::to_string),
        ticket_id,
    }
}

/// Record a fire the evaluator ADMITTED but the rate guard then
/// dropped, in the same audit the admission verdict went to. The
/// admission record alone said "admitted" for an event that never
/// ran; for email / web-change triggers the event is consumed
/// either way, so without this second record the drop was the one
/// routine outcome with no durable trace at all (only the
/// in-memory api_log ring, gone on restart).
#[allow(clippy::too_many_arguments)]
pub fn rate_drop_record(
    source: AdmissionSource,
    bot_id: &str,
    channel: &str,
    chat_id: Option<&str>,
    sender: Option<&str>,
    sender_kind: SenderKind,
    job_id: Option<&str>,
    ticket_id: String,
) -> AdmissionRecord {
    AdmissionRecord {
        ts: now_epoch(),
        source: source.as_str().to_string(),
        bot_id: bot_id.to_string(),
        channel: channel.to_string(),
        chat_id: chat_id.map(str::to_string),
        sender: sender.map(str::to_string),
        sender_kind: sender_kind.as_str().to_string(),
        decision: "rate_dropped".to_string(),
        reason: "rate_limit".to_string(),
        job_id: job_id.map(str::to_string),
        ticket_id,
    }
}

/// Append a [`rate_drop_record`] to the production audit log.
#[allow(clippy::too_many_arguments)]
pub fn record_rate_drop(
    source: AdmissionSource,
    bot_id: &str,
    channel: &str,
    chat_id: Option<&str>,
    sender: Option<&str>,
    sender_kind: SenderKind,
    job_id: Option<&str>,
    ticket_id: String,
) {
    record_decision(&rate_drop_record(
        source,
        bot_id,
        channel,
        chat_id,
        sender,
        sender_kind,
        job_id,
        ticket_id,
    ));
}

/// Recent decisions for the management surface: scan the jsonl tail
/// (at most the last 1 MiB), newest first, optionally filtered to
/// one bot, at most `limit` records.
pub fn recent_decisions_at(home: &Path, bot_id: Option<&str>, limit: usize) -> Vec<AdmissionRecord> {
    let limit = limit.clamp(1, 200);
    let path = audit_path_at(home);
    let Ok(mut file) = std::fs::File::open(&path) else {
        return Vec::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(1 << 20);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = String::new();
    if file.read_to_string(&mut buf).is_err() {
        return Vec::new();
    }
    let mut out: Vec<AdmissionRecord> = Vec::new();
    for line in buf.lines().rev() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(rec) = serde_json::from_str::<AdmissionRecord>(line) else {
            continue; // torn first line of the tail window / corrupt line
        };
        if let Some(bot) = bot_id {
            if rec.bot_id != bot {
                continue;
            }
        }
        out.push(rec);
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// The record as a JSON value for API responses (stable key set).
pub fn record_view(rec: &AdmissionRecord) -> Value {
    json!({
        "ts": rec.ts,
        "source": rec.source,
        "bot_id": rec.bot_id,
        "channel": rec.channel,
        "chat_id": rec.chat_id,
        "sender": rec.sender,
        "sender_kind": rec.sender_kind,
        "decision": rec.decision,
        "reason": rec.reason,
        "job_id": rec.job_id,
        "ticket_id": rec.ticket_id,
    })
}

#[cfg(test)]
#[path = "admission_tests.rs"]
mod admission_tests;
