//! `meeting_join` / `meeting_status` / `meeting_leave` — the bot
//! attends a web meeting (Google Meet first-class; Zoom / Teams /
//! Jitsi web clients best-effort) in its OWN real browser profile
//! and takes notes from what appears on screen.
//!
//! How it works:
//! * `meeting_join` opens the meeting URL in the calling bot's
//!   browser, walks the platform's pre-join flow deterministically
//!   (continue without mic/camera when the browser blocks them, keep
//!   mic + camera OFF, fill the guest name as "Boom Bot" when the
//!   platform demands one, click Join / Ask to join), then — the
//!   moment the bot is actually inside — posts a visible disclosure
//!   message into the meeting chat and tries to switch captions on.
//! * A background watch task then polls a browser snapshot every
//!   [`POLL_SECS`] and harvests the NEW on-screen lines (live captions
//!   and chat share the snapshot text; see [`harvest_new_lines`]) into
//!   the session's note lines until the meeting ends, the watch has
//!   failed repeatedly, or [`MAX_WATCH_SECS`] elapses.
//! * Hearing (wave/meeting-audio-a): before the meeting page opens,
//!   the sidecar context is armed with a passive RTCPeerConnection
//!   hook (`audio_arm`); once inside, `audio_start` builds a WebAudio
//!   pipeline over the REMOTE audio tracks other participants send,
//!   and the watch drains short WAV chunks (`audio_poll`) and
//!   transcribes them locally with whisper (auto-detected language,
//!   meeting priority) into note lines marked `source: Audio`.
//!   Processing-not-recording: a chunk exists only as a temp file
//!   long enough to transcribe and is deleted in every outcome; only
//!   the transcript text is kept. Whether audio is actually captured
//!   decides which disclosure is posted ([`CONSENT_MESSAGE_AUDIO`]
//!   when active, [`CONSENT_MESSAGE`] otherwise) and is reported
//!   honestly in the session payload and the notes' Method section.
//! * `meeting_leave` stops the watch, clicks Leave when still inside,
//!   and compiles the notes file (transcript/chat lines in order,
//!   questions seen, method + consent disclosure) into the bot's
//!   workspace. Summarising those notes into a summary + action items
//!   is the model's job in its reply — the `meeting-join-notes` skill
//!   carries that procedure; this module only gathers honest evidence.
//!
//! Guardrails (by design, do not relax):
//! * The bot joins ONLY the exact link in this call — the owner hands
//!   it over for that occasion. Nothing here reads a calendar or
//!   auto-joins anything.
//! * The bot never RECORDS audio or video and never unmutes itself:
//!   meeting audio is transcribed in passing chunks that are never
//!   saved (only the transcript text remains), video is never
//!   captured, and the first chat message it sends is the consent
//!   disclosure ([`CONSENT_MESSAGE`] or [`CONSENT_MESSAGE_AUDIO`],
//!   chosen by whether audio capture actually started).
//! * Browser action permissions apply exactly as for the browser
//!   tools: `visit` gates the open, `submit` gates the disclosure
//!   post (it is a form submit like any other).
//! * A platform that walls the bot (sign-in required, host admission
//!   never granted, changed web UI) yields an honest status, never a
//!   fabricated attendance record.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::task::AbortHandle;

use super::browser::{check_permission, manager, resolve_bot_id};
use super::speech::whisper;
use super::{req_str, schema_of, Tool, ToolError};
use crate::server::state::boom_home_dir;

/// Seconds between watch polls of the meeting tab.
const POLL_SECS: u64 = 20;
/// Spread of the per-session poll jitter, in seconds (see
/// [`poll_delay`]).
const POLL_JITTER_SECS: u64 = 10;

/// The delay before one watch poll: the fixed [`POLL_SECS`]
/// cadence plus a deterministic jitter in `0..=POLL_JITTER_SECS`,
/// hashed from the session id and the poll index. When many bots
/// sit in meetings at once, identical 20 s cadences would land
/// every snapshot on the sidecar in the same second; the jitter
/// desynchronises them. Deterministic (FNV-1a over id + index)
/// rather than random so drills and tests are reproducible, and
/// so one session's cadence is stable instead of drifting.
fn poll_delay(session_id: &str, poll_index: u64) -> Duration {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in session_id.bytes().chain(poll_index.to_le_bytes()) {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    Duration::from_secs(POLL_SECS + (hash % (POLL_JITTER_SECS + 1)))
}

/// Default RSS allowance (MB) the sidecar watchdog grants a bot
/// whose browser is hosting a meeting tab. Sized by the parallel
/// drill (2026-11-24): at 1500 the watchdog still recycled a shard
/// ~14 minutes into a live meeting under a 3-meeting load and the
/// meeting page died with it; 2048 leaves headroom for the WebRTC
/// page plus its renderer processes. Hosts running several
/// meetings at once must also raise the sidecar's pool-wide RSS
/// budget (`BOOM_BROWSER_POOL_RSS_BUDGET_MB`, default 25% of RAM)
/// — the drill host needed ~4.5 GB for 3 concurrent meetings.
const DEFAULT_MEETING_RSS_CAP_MB: u64 = 2048;

/// Parse the meeting RSS cap override
/// (`BOOM_BROWSER_MEETING_RSS_CAP_MB`): a plausible allowance
/// wins, anything else falls back to the default. Pure so the
/// truth table is unit-testable without touching the process env.
fn parse_meeting_rss_cap(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|mb| (128..=8192).contains(mb))
        .unwrap_or(DEFAULT_MEETING_RSS_CAP_MB)
}

fn meeting_rss_cap_mb() -> u64 {
    parse_meeting_rss_cap(
        std::env::var("BOOM_BROWSER_MEETING_RSS_CAP_MB")
            .ok()
            .as_deref(),
    )
}

/// Raise the bot's sidecar shard RSS allowance for a meeting:
/// WebRTC meeting pages are far heavier than ordinary pages and
/// the stock 600 MB per-bot cap recycled the shard mid-meeting in
/// the first live drill. Best-effort plumbing — a failed call
/// leaves the stock cap in force, never blocks the meeting.
async fn raise_shard_cap_for_meeting(bot_id: &str) {
    let _ = manager()
        .set_shard_cap(bot_id, Some(meeting_rss_cap_mb()))
        .await;
}

/// Clear the meeting RSS allowance once the bot has no active
/// meeting session left (a bot in two meetings keeps it until the
/// last one ends).
async fn release_shard_cap_if_last(bot_id: &str) {
    let still_active = list_sessions()
        .iter()
        .any(|s| s.bot_id == bot_id && s.status.is_active());
    if !still_active {
        let _ = manager().set_shard_cap(bot_id, None).await;
    }
}
/// Hard cap on one watched meeting: 4 hours.
const MAX_WATCH_SECS: i64 = 4 * 60 * 60;
/// Consecutive snapshot failures before the watch gives up and marks
/// the session interrupted (the tab/browser is gone or unreachable).
const MAX_WATCH_FAILURES: u32 = 5;
/// Guest display name used when a platform requires a name before
/// joining and the bot's signed-in account does not provide one. The
/// name itself discloses that this participant is a bot.
pub const GUEST_NAME: &str = "Boom Bot (note-taker)";
/// The disclosure posted into the meeting chat as the bot's first
/// message once it is inside. Wording is deliberately precise: the
/// bot reads captions + chat, records no audio/video, and any
/// participant can have it removed via the owner.
pub const CONSENT_MESSAGE: &str = "Hi everyone — I'm Boom Bot, an AI note-taker joining at my owner's request. \
I read the live captions and this chat to take notes; I do not record audio or video, and my microphone and camera stay off. \
If you'd like me to leave, just say so here or ask my owner.";
/// The disclosure posted when audio capture actually started: the
/// bot transcribes the meeting's speech to text in passing chunks —
/// the audio itself is NOT recorded or saved, only the transcript
/// text is kept. Posted instead of [`CONSENT_MESSAGE`] (never in
/// addition to it), and only when `audio_start` reported `active`.
pub const CONSENT_MESSAGE_AUDIO: &str = "Hi everyone — I'm Boom Bot, an AI note-taker joining at my owner's request. \
To take notes I transcribe the meeting's audio into text on the fly — the audio itself is not recorded or saved, only the transcript text is kept — \
and I also read the live captions and this chat. My microphone and camera stay off. \
If you'd like me to leave, just say so here or ask my owner.";

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Platform + join-state classification (pure, fixture-tested)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MeetingPlatform {
    Meet,
    Zoom,
    Teams,
    Jitsi,
}

impl MeetingPlatform {
    pub fn as_str(&self) -> &'static str {
        match self {
            MeetingPlatform::Meet => "meet",
            MeetingPlatform::Zoom => "zoom",
            MeetingPlatform::Teams => "teams",
            MeetingPlatform::Jitsi => "jitsi",
        }
    }
}

/// The platform serving a meeting URL, from its host. Only the web
/// clients this slice knows how to walk are accepted. Jitsi is an
/// open-source web client deployed on many hosts, so beyond the
/// canonical `meet.jit.si` it is recognised by the `jitsi` token in
/// the host name (self-hosted deployments conventionally carry it:
/// `jitsi.example.org`, `jitsi.meet.coop`, …) plus a short list of
/// well-known public instances that do not.
pub fn platform_for_url(url: &str) -> Option<MeetingPlatform> {
    let after_scheme = url.split("://").nth(1).unwrap_or(url);
    let host = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .split('@')
        .last()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match host.as_str() {
        "meet.google.com" => Some(MeetingPlatform::Meet),
        "zoom.us" => Some(MeetingPlatform::Zoom),
        "teams.microsoft.com" | "teams.live.com" => Some(MeetingPlatform::Teams),
        "meet.jit.si" | "meet.ffmuc.net" => Some(MeetingPlatform::Jitsi),
        h if h.ends_with(".zoom.us") => Some(MeetingPlatform::Zoom),
        h if h.ends_with(".jit.si") || h.contains("jitsi") => Some(MeetingPlatform::Jitsi),
        _ => None,
    }
}

/// Where the bot's browser currently sits in the join flow, read off a
/// snapshot. Classification order matters: terminal and in-meeting
/// signals win over lobby text that may still be on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinState {
    /// Lobby / pre-join screen (name field, mic/cam toggles, Join).
    PreJoin,
    /// Asked to join; the host has not let the bot in yet.
    WaitingAdmission,
    /// Inside the call (a Leave/End-call control is present).
    InMeeting,
    /// The meeting is over or the bot was removed / left.
    Ended,
    /// A sign-in wall: the bot's profile is not signed in.
    SignInRequired,
    /// The browser blocked mic/camera and offers the
    /// continue-without-them path.
    BlockedDevices,
    /// None of the known shapes matched.
    Unknown,
}

fn snapshot_text(snapshot: &Value) -> String {
    snapshot
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn snapshot_url(snapshot: &Value) -> String {
    snapshot
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// Visible label of one snapshot element, whichever field the sidecar
/// populated (label / text / placeholder / aria-label variants).
fn element_label(el: &Value) -> String {
    for key in ["label", "text", "name", "placeholder", "aria_label", "ariaLabel"] {
        if let Some(s) = el.get(key).and_then(Value::as_str) {
            if !s.trim().is_empty() {
                return s.trim().to_string();
            }
        }
    }
    String::new()
}

fn element_labels(snapshot: &Value) -> Vec<String> {
    snapshot
        .get("elements")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(element_label).collect())
        .unwrap_or_default()
}

/// First element ref whose label contains any needle (case-insensitive).
pub fn find_ref(snapshot: &Value, needles: &[&str]) -> Option<String> {
    let elements = snapshot.get("elements").and_then(Value::as_array)?;
    for el in elements {
        let label = element_label(el).to_ascii_lowercase();
        if label.is_empty() {
            continue;
        }
        if needles.iter().any(|n| label.contains(n)) {
            if let Some(r) = el.get("ref").and_then(Value::as_str) {
                return Some(r.to_string());
            }
        }
    }
    None
}

pub fn classify_snapshot(platform: MeetingPlatform, snapshot: &Value) -> JoinState {
    let text = snapshot_text(snapshot).to_ascii_lowercase();
    let url = snapshot_url(snapshot).to_ascii_lowercase();
    let labels: Vec<String> = element_labels(snapshot)
        .iter()
        .map(|l| l.to_ascii_lowercase())
        .collect();
    let has_label = |needles: &[&str]| {
        labels
            .iter()
            .any(|l| needles.iter().any(|n| l.contains(n)))
    };
    let text_has = |needles: &[&str]| needles.iter().any(|n| text.contains(n));

    // Sign-in wall first among equals: a signed-out Meet visit lands
    // on accounts.google.com before any lobby text exists.
    if url.contains("accounts.google.com") || url.contains("/signin") {
        return JoinState::SignInRequired;
    }
    if text_has(&[
        "you left the meeting",
        "you've left the meeting",
        "you have left the meeting",
        "return to home screen",
        "the meeting has ended",
        "this meeting has been ended",
        "meeting has ended",
    ]) {
        return JoinState::Ended;
    }
    // A name prompt means the join walk still has work to do, even
    // when a Leave control is also on screen: Jitsi's device-blocked
    // pre-join ("Please enter your name to join the meeting" / "You
    // need to enable microphone and camera access") renders both, and
    // the leave label alone misread as InMeeting in the live drill —
    // the bot reported `watching` while never entering the room.
    if empty_name_field_ref(snapshot).is_some()
        || text_has(&["please enter your name", "enter your name to join"])
    {
        return JoinState::PreJoin;
    }
    if has_label(&[
        "leave call",
        "end call",
        "leave meeting",
        "leave the meeting",
        "leave the call",
        "hang up",
    ]) {
        return JoinState::InMeeting;
    }
    if text_has(&[
        "when someone lets you in",
        "waiting to be let in",
        "waiting for the host",
        "please wait, the meeting host will let you in",
        "the host will let you in soon",
        "waiting room",
        // Jitsi lobby: anonymous guests wait for a moderator/host.
        "asking to join meeting",
        "the conference has not yet started",
        "no moderators have yet arrived",
        "waiting for a moderator",
    ]) {
        return JoinState::WaitingAdmission;
    }
    if text_has(&[
        "continue without microphone and camera",
        "camera is blocked",
        "microphone is blocked",
        "can't use your microphone or camera",
    ]) {
        return JoinState::BlockedDevices;
    }
    if matches!(platform, MeetingPlatform::Meet)
        && text_has(&["sign in to join", "to join, sign in", "sign in with your google account"])
    {
        return JoinState::SignInRequired;
    }
    if has_label(&["join now", "ask to join", "join meeting", "join call"])
        || text_has(&["ready to join", "what's your name", "enter your name"])
    {
        return JoinState::PreJoin;
    }
    JoinState::Unknown
}

/// Refs to click so mic + camera end up OFF on a pre-join screen. A
/// toggle labelled "Turn off microphone/camera" is currently ON (the
/// label names the action it performs); "Turn on …" means already
/// off and is left alone.
pub fn mute_click_refs(snapshot: &Value) -> Vec<String> {
    let mut refs = Vec::new();
    if let Some(elements) = snapshot.get("elements").and_then(Value::as_array) {
        for el in elements {
            let label = element_label(el).to_ascii_lowercase();
            if label.contains("turn off microphone") || label.contains("turn off camera") {
                if let Some(r) = el.get("ref").and_then(Value::as_str) {
                    refs.push(r.to_string());
                }
            }
        }
    }
    refs
}

/// The guest-name field on a pre-join screen, when it is present and
/// empty (a signed-in account pre-fills it and it must not be
/// overwritten).
pub fn empty_name_field_ref(snapshot: &Value) -> Option<String> {
    let elements = snapshot.get("elements").and_then(Value::as_array)?;
    for el in elements {
        let label = element_label(el).to_ascii_lowercase();
        if !(label.contains("your name") || label.contains("enter your name")) {
            continue;
        }
        let value = el.get("value").and_then(Value::as_str).unwrap_or("");
        if value.trim().is_empty() {
            if let Some(r) = el.get("ref").and_then(Value::as_str) {
                return Some(r.to_string());
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// On-screen line harvesting (pure, fixture-tested)
// ---------------------------------------------------------------------------

/// UI chrome phrases that appear/disappear between snapshots as the
/// meeting UI shifts; they are controls and toasts, never spoken or
/// chatted content, so the harvest drops them.
const CHROME_PHRASES: &[&str] = &[
    "turn on captions",
    "turn off captions",
    "raise hand",
    "lower hand",
    "send a message",
    "type a message",
    "chat with everyone",
    "leave call",
    "end call",
    "join now",
    "ask to join",
    "more options",
    "present now",
    "add others",
    "meeting details",
    "host controls",
    "call options",
    "your microphone is off",
    "your microphone is on",
    "microphone off",
    "camera off",
    "is presenting",
    "screen sharing",
    "activities",
    "participants",
    "security",
    "settings",
    "feedback",
    "help",
];

fn normalize_line(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_chrome_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    if line.chars().count() < 2 || line.chars().count() > 400 {
        return true;
    }
    if !line.chars().any(|c| c.is_alphabetic()) {
        return true; // pure timestamps, counts, icon glyphs
    }
    CHROME_PHRASES.iter().any(|p| lower == *p || lower.starts_with(&format!("{p} ")))
}

/// Lines visible in `next` that were not visible in `prev`, minus UI
/// chrome — during a meeting these are overwhelmingly new caption
/// fragments and chat messages. Order is preserved; exact repeats
/// within the batch collapse.
pub fn harvest_new_lines(prev: &str, next: &str) -> Vec<String> {
    let prev_set: HashSet<String> = prev.lines().map(normalize_line).collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for raw in next.lines() {
        let line = normalize_line(raw);
        if line.is_empty() || prev_set.contains(&line) || !seen.insert(line.clone()) {
            continue;
        }
        if is_chrome_line(&line) {
            continue;
        }
        out.push(line);
    }
    out
}

/// Candidate questions among harvested lines: anything ending in (or
/// containing) a question mark. Deliberately simple — the model
/// judges relevance when the owner asks what was raised.
pub fn questions_from_lines(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter(|l| l.contains('?') || l.contains('؟'))
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// Participant extraction (pure, fixture-tested from a live probe)
// ---------------------------------------------------------------------------
//
// Grounded in a live probe of meet.ffmuc.net (Jitsi) with two named
// guests — dumps + analysis in boom-ts-bridges/restock-meeting-2026-12/
// evidence/probe/NOTES.md. What the page actually exposes:
//
// * Panel OPEN: the roster is a text region in `innerText` anchored
//   by a "Meeting participants (N)" header line and ending at
//   "Add breakout room" / "Mute all". Each row interleaves an
//   avatar-initials line ("PS"), the name line, then row chrome:
//   "Mute" (remote rows), "(you)" on its own line (the local row),
//   "Moderator" (role line). Panel elements add aria-labels
//   "Mute {name}" on each remote row's mute button.
// * Panel CLOSED: no roster region, but tile controls still carry
//   names — "{name} - Pin" pin-button labels and the local tile's
//   aria-label "Edit display name, {name}".
//
// Only these Jitsi-shaped signals are read. Other platforms produce
// none of them, so extraction returns empty there rather than
// guessing at a roster surface that was never probed.

/// Hard cap on names kept per session — a roster bigger than this
/// is not plausible for the meetings the bot note-takes, and the cap
/// bounds damage if a non-roster region ever matches the anchor.
const MAX_PARTICIPANTS: usize = 50;

/// Lines inside the roster region that are panel chrome, not names
/// (verbatim from the probe dump).
const ROSTER_CHROME_LINES: &[&str] = &[
    "invite someone",
    "start typing to filter participants",
    "search participants",
    // A remote row's mute button label, rendered as its own line.
    "mute",
    // Role line under the local participant's name.
    "moderator",
    // The local-participant marker, rendered as its own line.
    "(you)",
    "(me)",
];

/// One candidate name, cleaned: a trailing "(you)"/"(me)" marker is
/// stripped (the name itself is kept), roster chrome / generic UI
/// chrome / avatar-initials lines / implausible lengths are dropped.
fn clean_roster_name(raw: &str) -> Option<String> {
    let mut name = normalize_line(raw);
    loop {
        let lower = name.to_ascii_lowercase();
        let stripped = ["(you)", "(me)"]
            .iter()
            .find_map(|suffix| lower.strip_suffix(suffix));
        match stripped {
            Some(rest) => name = name[..rest.len()].trim_end().to_string(),
            None => break,
        }
    }
    if name.is_empty() || name.chars().count() > 80 {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    if ROSTER_CHROME_LINES.contains(&lower.as_str()) || is_chrome_line(&name) {
        return None;
    }
    // Avatar initials ("PS", "DS"): a short all-uppercase line is
    // the tile/panel avatar, never a display name worth recording.
    if name.chars().count() <= 3
        && name.chars().all(|c| c.is_alphabetic() && c.is_uppercase())
    {
        return None;
    }
    Some(name)
}

fn push_participant(out: &mut Vec<String>, name: String) {
    if out.len() < MAX_PARTICIPANTS && !out.contains(&name) {
        out.push(name);
    }
}

/// Whether the snapshot's text contains the roster region anchor —
/// i.e. the participants panel was open (or at least rendered) when
/// the snapshot was taken, regardless of whether any row survived
/// filtering.
pub fn snapshot_has_roster(snapshot: &Value) -> bool {
    snapshot_text(snapshot)
        .lines()
        .map(normalize_line)
        .any(|l| l.to_ascii_lowercase().starts_with("meeting participants"))
}

/// Participant display names visible in one snapshot, in
/// first-appearance order (roster region first — it is the panel's
/// own ordering — then tile/element signals). Empty when the page
/// exposes none of the probed signals; never invents names.
pub fn extract_participants(platform: MeetingPlatform, snapshot: &Value) -> Vec<String> {
    // The signals are platform-shaped (Jitsi's, per the probe);
    // `platform` is accepted so call sites stay uniform and a
    // future probed platform can branch here. Non-Jitsi pages
    // simply match nothing below.
    let _ = platform;
    let mut out: Vec<String> = Vec::new();

    let text = snapshot_text(snapshot);
    let lines: Vec<String> = text.lines().map(normalize_line).collect();
    if let Some(start) = lines
        .iter()
        .position(|l| l.to_ascii_lowercase().starts_with("meeting participants"))
    {
        for line in &lines[start + 1..] {
            let lower = line.to_ascii_lowercase();
            if lower == "add breakout room" || lower == "mute all" {
                break;
            }
            if let Some(name) = clean_roster_name(line) {
                push_participant(&mut out, name);
            }
        }
    }

    if let Some(elements) = snapshot.get("elements").and_then(Value::as_array) {
        for el in elements {
            let label = element_label(el);
            // Filmstrip tile pin buttons: "{name} - Pin".
            if let Some(name) = label.strip_suffix(" - Pin") {
                if let Some(name) = clean_roster_name(name) {
                    push_participant(&mut out, name);
                }
                continue;
            }
            let aria = el
                .get("aria_label")
                .or_else(|| el.get("ariaLabel"))
                .and_then(Value::as_str)
                .unwrap_or("");
            // The local tile's name button: "Edit display name, {name}".
            if let Some(name) = aria.strip_prefix("Edit display name, ") {
                if let Some(name) = clean_roster_name(name) {
                    push_participant(&mut out, name);
                }
                continue;
            }
            // A roster row's mute button: visible label exactly
            // "Mute", aria-label "Mute {name}". The label guard is
            // what keeps the toolbar's "Mute microphone" toggle
            // from yielding a participant named "microphone".
            if label == "Mute" {
                if let Some(name) = aria.strip_prefix("Mute ") {
                    if let Some(name) = clean_roster_name(name) {
                        push_participant(&mut out, name);
                    }
                }
            }
        }
    }
    out
}

/// Union `names` into the session's participant list, preserving
/// first-seen order and the cap.
pub fn merge_participants(into: &mut Vec<String>, names: Vec<String>) {
    for name in names {
        push_participant(into, name);
    }
}

// ---------------------------------------------------------------------------
// Session store (persisted index + in-memory watch handles)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Joining,
    Waiting,
    Watching,
    Ended,
    Left,
    Interrupted,
    Failed,
}

impl SessionStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            SessionStatus::Joining => "joining",
            SessionStatus::Waiting => "waiting",
            SessionStatus::Watching => "watching",
            SessionStatus::Ended => "ended",
            SessionStatus::Left => "left",
            SessionStatus::Interrupted => "interrupted",
            SessionStatus::Failed => "failed",
        }
    }
    /// The session is still in (or entering) a meeting.
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            SessionStatus::Joining | SessionStatus::Waiting | SessionStatus::Watching
        )
    }
}

/// Post-meeting follow-up state (Phần 2): after a meeting ends with
/// harvested lines, a durable flag in `meetings.json` asks the
/// server-side poll (`server::meeting_followup`) to open ONE summary
/// turn on session `meeting_<id>` and deliver it via `notify_owner`.
/// The claim-before-run discipline on this flag is the only dedupe
/// the flow has — the proactive ledger mints a fresh key per
/// `bot_note`, so it cannot dedupe for us.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FollowupState {
    /// No follow-up owed (session never ended with content, or the
    /// join itself failed — a failed join is not a meeting).
    NotNeeded,
    /// Ended with lines; the poll has not claimed it yet.
    Pending,
    /// Claimed by the poll at `at` (unix secs); the turn is running
    /// (or died with the server — boot reconcile resolves it).
    Claimed { at: i64 },
    /// The follow-up turn ran to completion.
    Done,
    /// The meeting ended with zero harvested lines: honestly
    /// nothing to summarise, no turn is opened.
    SkippedEmpty,
    /// The follow-up could not run (bot gone, daily budget spent,
    /// turn kept refusing, turn error) — `reason` says which.
    Failed { reason: String },
}

impl Default for FollowupState {
    fn default() -> Self {
        FollowupState::NotNeeded
    }
}

impl FollowupState {
    pub fn as_str(&self) -> &'static str {
        match self {
            FollowupState::NotNeeded => "not_needed",
            FollowupState::Pending => "pending",
            FollowupState::Claimed { .. } => "claimed",
            FollowupState::Done => "done",
            FollowupState::SkippedEmpty => "skipped_empty",
            FollowupState::Failed { .. } => "failed",
        }
    }
}

/// Mark a just-ended session's follow-up from its harvested lines.
/// Pure + idempotent: only a terminal (left / ended / interrupted),
/// not-yet-marked session transitions — a failed join keeps
/// `NotNeeded`, an already-claimed/done follow-up is never rewound.
pub fn mark_followup_pending(session: &mut MeetingSession) {
    if session.status.is_active()
        || session.status == SessionStatus::Failed
        || !matches!(session.followup, FollowupState::NotNeeded)
    {
        return;
    }
    session.followup = if session.lines.is_empty() {
        FollowupState::SkippedEmpty
    } else {
        FollowupState::Pending
    };
}

/// Where a note line came from: harvested from the screen
/// (captions/chat) or transcribed from the meeting's audio.
/// `#[serde(default)]` on the field keeps indexes written before
/// audio existed reading as `Screen`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum NoteSource {
    #[default]
    Screen,
    Audio,
}

/// How meeting-audio capture stands for a session. Persisted so the
/// payload and the notes' Method section report what actually
/// happened, never what was hoped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AudioState {
    /// `audio_arm` has not been attempted yet (or the index predates
    /// audio capture entirely).
    #[default]
    NotAttempted,
    /// The sidecar context carries the RTC hook; capture has not
    /// started (the bot is not inside yet).
    Armed,
    /// The in-page pipeline is running with at least one remote
    /// audio track connected.
    Active,
    /// Capture was attempted and cannot work (hook missing,
    /// AudioContext cannot run, …) — `audio_error` says why.
    Failed,
    /// Capture is running but no remote audio track appeared (or
    /// the meeting page is gone) — `audio_error` says why.
    Unavailable,
}

impl AudioState {
    pub fn as_str(&self) -> &'static str {
        match self {
            AudioState::NotAttempted => "not_attempted",
            AudioState::Armed => "armed",
            AudioState::Active => "active",
            AudioState::Failed => "failed",
            AudioState::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteLine {
    /// Seconds since the session started when the line was harvested.
    pub at_secs: i64,
    pub text: String,
    #[serde(default)]
    pub source: NoteSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeetingSession {
    pub id: String,
    pub bot_id: String,
    pub platform: MeetingPlatform,
    pub url: String,
    pub title: String,
    pub status: SessionStatus,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub consent_posted: bool,
    /// `None` until a captions control was found either way.
    pub captions_on: Option<bool>,
    pub lines: Vec<NoteLine>,
    pub questions: Vec<String>,
    /// Display names read from the meeting page's participant
    /// roster / video tiles, in first-seen order. `#[serde(default)]`
    /// so indexes written before participants existed still load.
    #[serde(default)]
    pub participants: Vec<String>,
    /// Whether at least one snapshot exposed a readable roster
    /// region (even one whose rows all filtered out) — distinct
    /// from "names were found": an unreadable page and an empty
    /// roster must not read the same in the notes.
    #[serde(default)]
    pub participants_roster_seen: bool,
    /// Whether the one-shot attempt to open the participants panel
    /// has run for this session (memory only; a restart may retry
    /// it once, which is harmless — the panel is closed again).
    #[serde(skip)]
    pub participants_probe_done: bool,
    pub notes_path: String,
    pub fail_reason: Option<String>,
    /// Post-meeting follow-up (Phần 2). `#[serde(default)]` so
    /// indexes written before the field existed still load.
    #[serde(default)]
    pub followup: FollowupState,
    /// Busy-release count for the follow-up claim (poll retries).
    #[serde(default)]
    pub followup_attempts: u32,
    /// Whether the follow-up turn actually delivered via
    /// `notify_owner` (`None` until a turn settles; `Some(false)`
    /// is the honest "summary exists, owner was NOT notified").
    #[serde(default)]
    pub followup_notified: Option<bool>,
    /// Meeting-audio capture state (wave/meeting-audio-a). All
    /// `#[serde(default)]` so pre-audio indexes load as a session
    /// that never attempted audio.
    #[serde(default)]
    pub audio_state: AudioState,
    /// Why audio capture failed / is unavailable, when it did.
    #[serde(default)]
    pub audio_error: Option<String>,
    /// Chunks successfully transcribed (whether or not the chunk
    /// contained speech that produced a line).
    #[serde(default)]
    pub audio_chunks: u64,
    /// Chunks lost: page-buffer overflow on the sidecar side plus
    /// transcription failures on this side.
    #[serde(default)]
    pub audio_dropped: u64,
    /// When the in-page pipeline started (unix secs) — the anchor
    /// that turns a chunk's page-side `start_ms` into `at_secs`.
    #[serde(default)]
    pub audio_started_at: Option<i64>,
    /// Last page-side cumulative `dropped` count seen, so each poll
    /// adds only the delta to `audio_dropped` (memory only).
    #[serde(skip)]
    pub audio_page_dropped: u64,
    /// Last snapshot text the harvest diffed against (kept in memory
    /// only across a restart it resets, which merely re-harvests the
    /// visible tail once).
    #[serde(skip)]
    pub last_text: String,
}

impl MeetingSession {
    pub fn payload(&self) -> Value {
        let now = now_secs();
        let elapsed = (self.ended_at.unwrap_or(now) - self.started_at).max(0);
        json!({
            "session_id": self.id,
            "bot_id": self.bot_id,
            "platform": self.platform.as_str(),
            "url": self.url,
            "title": self.title,
            "status": self.status.as_str(),
            "started_at": self.started_at,
            "ended_at": self.ended_at,
            "elapsed_secs": elapsed,
            "consent_posted": self.consent_posted,
            "captions_on": self.captions_on,
            "note_lines": self.lines.len(),
            "questions": self.questions,
            "participants": self.participants,
            "participants_roster_seen": self.participants_roster_seen,
            "notes_path": self.notes_path,
            "fail_reason": self.fail_reason,
            "followup": serde_json::to_value(&self.followup).unwrap_or(Value::Null),
            "followup_attempts": self.followup_attempts,
            "followup_notified": self.followup_notified,
            "audio_state": self.audio_state.as_str(),
            "audio_chunks": self.audio_chunks,
            "audio_dropped": self.audio_dropped,
            "audio_error": self.audio_error,
        })
    }
}

fn store() -> &'static Mutex<HashMap<String, MeetingSession>> {
    static STORE: OnceLock<Mutex<HashMap<String, MeetingSession>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(load_index(&boom_home_dir())))
}

fn handles() -> &'static Mutex<HashMap<String, AbortHandle>> {
    static HANDLES: OnceLock<Mutex<HashMap<String, AbortHandle>>> = OnceLock::new();
    HANDLES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn index_path(home: &std::path::Path) -> PathBuf {
    home.join("meetings.json")
}

fn load_index(home: &std::path::Path) -> HashMap<String, MeetingSession> {
    let Ok(raw) = std::fs::read_to_string(index_path(home)) else {
        return HashMap::new();
    };
    let Ok(list) = serde_json::from_str::<Vec<MeetingSession>>(&raw) else {
        return HashMap::new();
    };
    list.into_iter().map(|s| (s.id.clone(), s)).collect()
}

fn persist_at(home: &std::path::Path) {
    let snapshot: Vec<MeetingSession> = match store().lock() {
        Ok(guard) => guard.values().cloned().collect(),
        Err(_) => return,
    };
    if let Ok(body) = serde_json::to_string_pretty(&snapshot) {
        let tmp = home.join("meetings.json.tmp");
        if std::fs::write(&tmp, body).is_ok() {
            let _ = std::fs::rename(&tmp, index_path(home));
        }
    }
}

fn persist() {
    persist_at(&boom_home_dir());
}

fn with_session<R>(id: &str, f: impl FnOnce(&mut MeetingSession) -> R) -> Option<R> {
    let mut guard = store().lock().ok()?;
    let session = guard.get_mut(id)?;
    Some(f(session))
}

fn get_session(id: &str) -> Option<MeetingSession> {
    store().lock().ok()?.get(id).cloned()
}

/// Boot reconciliation: a watch task never survives a restart, so any
/// session the index still calls active is honestly interrupted —
/// its harvested notes stay on record, nothing pretends to still be
/// in the meeting. Called from server startup next to the subagent
/// store warm-up.
/// One session's boot reconciliation, pure over the record so it
/// is unit-testable without the global store. Returns true when
/// the caller must (re)write the session's notes file: an
/// interrupted session's lines live only in the index until a
/// terminal point writes them, and the follow-up turn reads the
/// file. `digest_exists` reports whether a turn digest for this
/// session's follow-up session (`meeting_<id>`) is already on
/// disk — the R1 window closer: a digest proves the claimed turn
/// finished, so a stuck `Claimed` settles to `Done` instead of
/// re-running and double-notifying.
pub fn reconcile_session(session: &mut MeetingSession, digest_exists: bool) -> bool {
    if session.status.is_active() {
        session.status = SessionStatus::Interrupted;
        session.ended_at = Some(now_secs());
        session.fail_reason = Some(
            "the Boom server restarted while the meeting watch was running; \
             notes harvested up to the restart were kept"
                .to_string(),
        );
        mark_followup_pending(session);
        return !session.lines.is_empty();
    }
    if matches!(session.followup, FollowupState::Claimed { .. }) {
        session.followup = if digest_exists {
            FollowupState::Done
        } else {
            FollowupState::Pending
        };
    }
    false
}

pub fn reconcile_on_boot() {
    let (changed, needs_notes) = {
        let mut guard = match store().lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        let mut changed = false;
        let mut needs_notes: Vec<MeetingSession> = Vec::new();
        for session in guard.values_mut() {
            let before = (session.status, session.followup.clone());
            let digest_exists = !crate::server::digests::turn_digests(&format!(
                "meeting_{}",
                session.id
            ))
            .is_empty();
            if reconcile_session(session, digest_exists) {
                needs_notes.push(session.clone());
            }
            if (session.status, session.followup.clone()) != before {
                changed = true;
            }
        }
        (changed, needs_notes)
    };
    if changed {
        persist();
    }
    for session in &needs_notes {
        write_notes_file(session);
    }
}

/// Atomically claim one `Pending` follow-up for the poll: the
/// transition happens under the store lock and is persisted
/// before the caller spawns anything, so two polls can never
/// claim the same session.
/// The claim transition itself, pure over one record: `Pending`
/// → `Claimed` exactly once; any other state refuses.
pub fn try_claim_followup(session: &mut MeetingSession, at: i64) -> bool {
    if matches!(session.followup, FollowupState::Pending) {
        session.followup = FollowupState::Claimed { at };
        true
    } else {
        false
    }
}

pub fn claim_followup(id: &str, at: i64) -> Option<MeetingSession> {
    let claimed = with_session(id, |s| {
        if try_claim_followup(s, at) {
            Some(s.clone())
        } else {
            None
        }
    })?;
    persist();
    claimed
}

/// Settle a claimed follow-up into a terminal state (or back to
/// `Pending` on a Busy release — see [`release_followup_claim`]).
pub fn settle_followup(id: &str, state: FollowupState, notified: Option<bool>) {
    with_session(id, |s| {
        s.followup = state;
        if let Some(n) = notified {
            s.followup_notified = Some(n);
        }
    });
    persist();
}

/// Release a claim whose turn never ran because the bot was busy:
/// back to `Pending` with the attempt counted. Returns the new
/// attempt count so the caller can enforce its retry cap.
/// The Busy-release transition, pure over one record.
pub fn release_claim(session: &mut MeetingSession) -> u32 {
    session.followup_attempts = session.followup_attempts.saturating_add(1);
    if matches!(session.followup, FollowupState::Claimed { .. }) {
        session.followup = FollowupState::Pending;
    }
    session.followup_attempts
}

pub fn release_followup_claim(id: &str) -> u32 {
    let attempts = with_session(id, |s| release_claim(s)).unwrap_or(0);
    persist();
    attempts
}

/// All sessions, newest first — read by the unified Tasks view.
pub fn list_sessions() -> Vec<MeetingSession> {
    let mut all: Vec<MeetingSession> = match store().lock() {
        Ok(guard) => guard.values().cloned().collect(),
        Err(_) => Vec::new(),
    };
    all.sort_by_key(|s| -s.started_at);
    all
}

fn notes_path_for(bot_id: &str, session_id: &str) -> PathBuf {
    super::fs::machine_workspace(bot_id)
        .join("meetings")
        .join(format!("{session_id}.md"))
}

/// Compile the session's notes document — the durable artifact the
/// summary turn (and the owner) reads.
pub fn compile_notes(session: &MeetingSession) -> String {
    let fmt_clock = |secs: i64| {
        let secs = secs.max(0);
        format!("{:02}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
    };
    let started = session.started_at;
    let ended = session.ended_at.unwrap_or(started);
    let mut out = String::new();
    out.push_str(&format!(
        "# Meeting notes — {}\n\n",
        if session.title.trim().is_empty() {
            session.url.as_str()
        } else {
            session.title.as_str()
        }
    ));
    out.push_str(&format!("- Platform: {}\n", session.platform.as_str()));
    out.push_str(&format!("- URL: {}\n", session.url));
    out.push_str(&format!("- Bot: {}\n", session.bot_id));
    out.push_str(&format!("- Started (unix): {started}\n"));
    out.push_str(&format!("- Ended (unix): {ended}\n"));
    out.push_str(&format!("- Duration: {}\n", fmt_clock(ended - started)));
    out.push_str(&format!(
        "- Consent disclosure posted in meeting chat: {}\n",
        if session.consent_posted { "yes" } else { "NO" }
    ));
    out.push_str(&format!(
        "- Captions: {}\n",
        match session.captions_on {
            Some(true) => "on",
            Some(false) => "off (no captions control found)",
            None => "unknown",
        }
    ));
    // Who was in the room, as read from the meeting page itself.
    // An empty list is stated plainly as unreadable — never dressed
    // up as "nobody attended".
    out.push_str("\n## Participants\n\n");
    if session.participants.is_empty() {
        out.push_str(
            "(participant list unavailable — the meeting page did not expose a readable roster)\n",
        );
    } else {
        for name in &session.participants {
            out.push_str(&format!("- {name}\n"));
        }
    }
    // The Method paragraph is compiled from the session's facts:
    // which sources actually contributed lines, whether audio was
    // attempted and failed, and how many chunks were lost.
    let has_audio_lines = session
        .lines
        .iter()
        .any(|l| l.source == NoteSource::Audio);
    let mut method = String::new();
    if has_audio_lines {
        method.push_str(
            "these notes combine the new on-screen lines harvested from the meeting's \
             live captions and chat every 20 seconds with speech transcribed from the \
             meeting's audio by a local whisper model (language auto-detected). The \
             audio was processed in short chunks and was NOT saved — no recording \
             exists; only the transcript text was kept. Lines transcribed from audio \
             are marked (audio). Caption and transcript text can lag, merge, or drop \
             — treat wording as close paraphrase unless the same text also appears \
             in chat.",
        );
        if session.audio_dropped > 0 {
            method.push_str(&format!(
                " {} audio chunk(s) were dropped or failed transcription, so some \
                 speech may be missing from these notes.",
                session.audio_dropped
            ));
        }
    } else {
        method.push_str(
            "these notes are the new on-screen lines harvested from the meeting's \
             live captions and chat every 20 seconds. The bot recorded no audio or \
             video. Caption text can lag, merge, or drop — treat wording as close \
             paraphrase unless the same text also appears in chat.",
        );
        if matches!(
            session.audio_state,
            AudioState::Failed | AudioState::Unavailable
        ) {
            method.push_str(&format!(
                " Audio transcription was attempted but {}: {}. These notes \
                 therefore rest on captions/chat only.",
                session.audio_state.as_str(),
                session
                    .audio_error
                    .as_deref()
                    .unwrap_or("no reason was recorded")
            ));
        }
        if session.audio_dropped > 0 {
            method.push_str(&format!(
                " {} audio chunk(s) were dropped or failed transcription.",
                session.audio_dropped
            ));
        }
    }
    out.push_str(&format!("\n> Method: {method}\n\n"));
    if has_audio_lines {
        out.push_str("## Captions, chat & transcribed speech, in the order they appeared\n\n");
    } else {
        out.push_str("## Captions & chat lines, in the order they appeared\n\n");
    }
    if session.lines.is_empty() {
        out.push_str("_(no lines were harvested — captions may have been off, or the meeting was silent/short)_\n");
    } else {
        // Chronological by offset into the meeting: audio
        // transcripts land later than the screen harvest of the
        // same moment (transcription takes time), so append order
        // is not appearance order once the two sources mix. The
        // sort is stable — same-offset lines keep harvest order.
        let mut ordered: Vec<&NoteLine> = session.lines.iter().collect();
        ordered.sort_by_key(|l| l.at_secs);
        for line in ordered {
            match line.source {
                NoteSource::Audio => {
                    out.push_str(&format!("[{}] (audio) {}\n", fmt_clock(line.at_secs), line.text))
                }
                NoteSource::Screen => {
                    out.push_str(&format!("[{}] {}\n", fmt_clock(line.at_secs), line.text))
                }
            }
        }
    }
    out.push_str("\n## Questions seen in the harvested lines\n\n");
    if session.questions.is_empty() {
        out.push_str("_(none)_\n");
    } else {
        for q in &session.questions {
            out.push_str(&format!("- {q}\n"));
        }
    }
    out
}

fn write_notes_file(session: &MeetingSession) {
    let path = PathBuf::from(&session.notes_path);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, compile_notes(session));
}

// ---------------------------------------------------------------------------
// Browser-driving machinery (join flow, in-meeting setup, watch loop)
// ---------------------------------------------------------------------------

async fn snap(bot_id: &str) -> Result<Value, ToolError> {
    manager().call("snapshot", json!({ "bot_id": bot_id })).await
}

/// Click a ref; the sidecar answers with a fresh snapshot, which we
/// hand back so callers can chain without an extra snapshot call.
async fn click(bot_id: &str, reference: &str) -> Result<Value, ToolError> {
    manager()
        .call("click", json!({ "ref": reference, "bot_id": bot_id }))
        .await
}

async fn press_key(bot_id: &str, key: &str) -> Result<Value, ToolError> {
    manager()
        .call("key", json!({ "bot_id": bot_id, "key": key }))
        .await
}

/// Jitsi's keyboard shortcut that toggles the chat panel.
const JITSI_CHAT_SHORTCUT: &str = "c";

/// Seconds of audio per chunk the in-page pipeline cuts. Fifteen
/// seconds balances whisper latency against note freshness.
const AUDIO_CHUNK_SECS: u64 = 15;
/// Bounded hand-off queue between a session's watch (which drains
/// the page buffer) and its transcription worker. Fifteen-second
/// chunks make 32 slots ≈ 8 minutes of speech — far beyond any
/// realistic burst, since the page buffer itself caps at 24.
const AUDIO_QUEUE_BOUND: usize = 32;
/// How long a terminal path waits for the transcription worker to
/// finish the queued tail before the notes are compiled without
/// it (the unfinished tail is recorded as dropped, never hidden).
const AUDIO_FINALIZE_TIMEOUT_SECS: u64 = 120;

// ---------------------------------------------------------------------------
// Meeting audio: drain + transcribe (processing-not-recording)
// ---------------------------------------------------------------------------

/// One WAV chunk drained from the meeting page's buffer.
struct AudioChunk {
    seq: u64,
    start_ms: i64,
    wav_b64: String,
}

fn parse_audio_chunks(result: &Value) -> Vec<AudioChunk> {
    result
        .get("chunks")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|c| {
                    Some(AudioChunk {
                        seq: c.get("seq").and_then(Value::as_u64)?,
                        start_ms: c.get("start_ms").and_then(Value::as_i64)?,
                        wav_b64: c.get("wav_b64").and_then(Value::as_str)?.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Fold one poll/stop result's page-side stats into the session:
/// the buffer-overflow drop delta, and — while the session is still
/// active — a capture state that died in the page (hook gone after
/// a navigation, context wedged) downgrades the recorded state with
/// the page's own reason.
fn apply_audio_stats(session_id: &str, result: &Value) {
    let Some(stats) = result.get("stats") else {
        return;
    };
    let dropped = stats.get("dropped").and_then(Value::as_u64);
    let state = stats.get("state").and_then(Value::as_str).unwrap_or("");
    let error = stats
        .get("error")
        .and_then(Value::as_str)
        .map(|s| s.to_string());
    with_session(session_id, |s| {
        if let Some(d) = dropped {
            if d >= s.audio_page_dropped {
                s.audio_dropped += d - s.audio_page_dropped;
                s.audio_page_dropped = d;
            }
        }
        if s.status.is_active() {
            match state {
                "failed" if s.audio_state == AudioState::Active => {
                    s.audio_state = AudioState::Failed;
                    s.audio_error = error.or_else(|| {
                        Some("audio capture failed in the meeting page".to_string())
                    });
                }
                "unavailable" if s.audio_state == AudioState::Active => {
                    s.audio_state = AudioState::Unavailable;
                    s.audio_error = error.or_else(|| {
                        Some("audio capture became unavailable in the meeting page".to_string())
                    });
                }
                _ => {}
            }
        }
    });
}

/// Transcribe one drained chunk with the local whisper tier
/// (meeting priority, auto-detected language — no language is ever
/// pinned). The chunk's WAV exists only as a uniquely-named temp
/// file for the duration of this call and is deleted in EVERY
/// outcome; only the transcript text is kept, as an `Audio` note
/// line anchored at the chunk's offset in the meeting.
async fn transcribe_audio_chunk(session_id: &str, bot_id: &str, chunk: &AudioChunk) {
    use base64::Engine;
    let bytes = match base64::engine::general_purpose::STANDARD.decode(chunk.wav_b64.trim()) {
        Ok(b) if b.len() > 44 => b,
        _ => {
            with_session(session_id, |s| {
                s.audio_dropped += 1;
                s.audio_error = Some(format!(
                    "audio chunk {} was not valid base64 WAV and was dropped",
                    chunk.seq
                ));
            });
            persist();
            return;
        }
    };
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = std::env::temp_dir().join(format!(
        "boom-meeting-audio-{session_id}-{}-{stamp}.wav",
        chunk.seq
    ));
    if let Err(e) = std::fs::write(&tmp, &bytes) {
        with_session(session_id, |s| {
            s.audio_dropped += 1;
            s.audio_error = Some(format!("could not stage audio chunk for transcription: {e}"));
        });
        persist();
        return;
    }
    let result = match whisper::discover() {
        Some(install) => {
            let ctx = whisper::TranscribeCtx {
                bot_id: Some(bot_id.to_string()),
                priority: whisper::TranscribePriority::Meeting,
            };
            whisper::transcribe_ctx(&install, &tmp, None, &ctx).await
        }
        None => Err(ToolError::Other(whisper::missing_message())),
    };
    // The audio is gone whatever happened — success, failure, or a
    // whisper error. Only the transcript text below survives.
    let _ = std::fs::remove_file(&tmp);
    match result {
        Ok(outcome) => {
            let text = outcome.text.trim().to_string();
            let questions = if text.is_empty() {
                Vec::new()
            } else {
                questions_from_lines(&[text.clone()])
            };
            with_session(session_id, |s| {
                s.audio_chunks += 1;
                if s.audio_state != AudioState::Active {
                    s.audio_state = AudioState::Active;
                }
                if !text.is_empty() {
                    let base = s.audio_started_at.unwrap_or(s.started_at);
                    let at_secs = (base - s.started_at) + chunk.start_ms / 1000;
                    s.lines.push(NoteLine {
                        at_secs: at_secs.max(0),
                        text,
                        source: NoteSource::Audio,
                    });
                    for q in questions {
                        if !s.questions.contains(&q) && s.questions.len() < 100 {
                            s.questions.push(q);
                        }
                    }
                }
            });
        }
        Err(e) => {
            with_session(session_id, |s| {
                s.audio_dropped += 1;
                s.audio_error = Some(format!(
                    "transcription of audio chunk {} failed: {e}",
                    chunk.seq
                ));
            });
        }
    }
    persist();
}

/// Per-session transcription queues: session id → the sender half
/// of the channel feeding that session's audio worker.
fn audio_senders() -> &'static Mutex<HashMap<String, tokio::sync::mpsc::Sender<AudioChunk>>> {
    static SENDERS: OnceLock<Mutex<HashMap<String, tokio::sync::mpsc::Sender<AudioChunk>>>> =
        OnceLock::new();
    SENDERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Per-session transcription worker handles, so a terminal path
/// can wait (bounded) for the queued tail to land in the notes.
fn audio_workers() -> &'static Mutex<HashMap<String, tokio::task::JoinHandle<()>>> {
    static WORKERS: OnceLock<Mutex<HashMap<String, tokio::task::JoinHandle<()>>>> = OnceLock::new();
    WORKERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Spawn the session's transcription worker if none is running.
/// The worker owns the slow half of the audio path: it receives
/// drained chunks and transcribes them one at a time via
/// [`transcribe_audio_chunk`]. Keeping transcription OFF the watch
/// loop is a correctness property, not a nicety — the first live
/// audio drill wedged the whole watch (screen harvest included)
/// for minutes behind one slow whisper inference.
fn ensure_audio_worker(session_id: &str, bot_id: &str) {
    let mut senders = match audio_senders().lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    if senders.contains_key(session_id) {
        return;
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel::<AudioChunk>(AUDIO_QUEUE_BOUND);
    senders.insert(session_id.to_string(), tx);
    drop(senders);
    let sid = session_id.to_string();
    let bid = bot_id.to_string();
    let handle = tokio::spawn(async move {
        while let Some(chunk) = rx.recv().await {
            transcribe_audio_chunk(&sid, &bid, &chunk).await;
        }
    });
    if let Ok(mut workers) = audio_workers().lock() {
        workers.insert(session_id.to_string(), handle);
    }
}

/// Hand drained chunks to the session's transcription worker.
/// Never blocks the caller: a full queue (or a worker that died)
/// counts the excess as dropped, with the reason recorded — the
/// same honesty the inline path had, minus the wedge.
fn enqueue_audio_chunks(session_id: &str, bot_id: &str, chunks: Vec<AudioChunk>) {
    if chunks.is_empty() {
        return;
    }
    ensure_audio_worker(session_id, bot_id);
    let mut dropped: usize = 0;
    {
        let senders = match audio_senders().lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        let Some(tx) = senders.get(session_id) else {
            return;
        };
        for chunk in chunks {
            match tx.try_send(chunk) {
                Ok(()) => {}
                Err(tokio::sync::mpsc::error::TrySendError::Full(_))
                | Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => dropped += 1,
            }
        }
    }
    if dropped > 0 {
        with_session(session_id, |s| {
            s.audio_dropped += dropped as u64;
            s.audio_error = Some(format!(
                "{dropped} audio chunk(s) arrived faster than transcription and were dropped"
            ));
        });
        persist();
    }
}

/// Drain the meeting page's audio buffer into the transcription
/// queue. `stop = false` is the watch's per-poll drain (one RPC +
/// enqueue — it returns in milliseconds, however slow whisper is);
/// `stop = true` additionally stops the in-page pipeline. The
/// actual transcription happens on the session's worker (see
/// [`ensure_audio_worker`]); terminal paths call
/// [`finalize_audio`] to wait for the tail. Best-effort
/// throughout: a sidecar failure is recorded in `audio_error`,
/// never fatal to the meeting flow.
async fn poll_audio(session_id: &str, bot_id: &str, stop: bool) {
    let Some(session) = get_session(session_id) else {
        return;
    };
    if session.audio_started_at.is_none() {
        return; // capture never started — nothing to drain
    }
    let method = if stop { "audio_stop" } else { "audio_poll" };
    let result = match manager().call(method, json!({ "bot_id": bot_id })).await {
        Ok(v) => v,
        Err(e) => {
            if stop {
                with_session(session_id, |s| {
                    if s.audio_error.is_none() {
                        s.audio_error = Some(format!("audio_stop failed: {e}"));
                    }
                });
                persist();
            }
            return;
        }
    };
    apply_audio_stats(session_id, &result);
    let chunks = parse_audio_chunks(&result);
    enqueue_audio_chunks(session_id, bot_id, chunks);
    persist();
}

/// Terminal audio path: stop the pipeline, hand the tail to the
/// worker, then wait — bounded by [`AUDIO_FINALIZE_TIMEOUT_SECS`]
/// — for the worker to finish so the notes compiled right after
/// include every transcript that is coming. A worker still busy
/// at the bound is aborted and the unfinished tail is recorded
/// as dropped; the notes never wait forever on whisper.
async fn finalize_audio(session_id: &str, bot_id: &str) {
    poll_audio(session_id, bot_id, true).await;
    // Closing the sender is what ends the worker's receive loop
    // once the queue is empty.
    if let Ok(mut senders) = audio_senders().lock() {
        senders.remove(session_id);
    }
    let handle = audio_workers()
        .lock()
        .ok()
        .and_then(|mut w| w.remove(session_id));
    if let Some(mut handle) = handle {
        match tokio::time::timeout(
            Duration::from_secs(AUDIO_FINALIZE_TIMEOUT_SECS),
            &mut handle,
        )
        .await
        {
            Ok(_) => {}
            Err(_) => {
                handle.abort();
                with_session(session_id, |s| {
                    s.audio_error = Some(format!(
                        "audio transcription was still running {AUDIO_FINALIZE_TIMEOUT_SECS}s \
                         after the meeting ended; the unfinished tail was dropped"
                    ));
                });
                persist();
            }
        }
    }
}

/// Whether `in_meeting_setup` should fall back to the keyboard
/// shortcut to open the chat panel. Pure so the decision is
/// fixture-tested without a browser.
///
/// The fallback exists because Jitsi's chat toolbar button does
/// not accept synthetic clicks — measured live in the Meetings
/// drill from three sides: the sidecar's click died with
/// ACTION_TIMEOUT, a plain Playwright client timed out on the same
/// button, and the speaker rig only got its panel open by pressing
/// `c`. So: ONLY Jitsi, and ONLY when the chat input is still
/// absent after the click attempt. Every other platform keeps the
/// click-only flow byte-for-byte.
pub fn should_try_chat_shortcut(platform: MeetingPlatform, input_present: bool) -> bool {
    matches!(platform, MeetingPlatform::Jitsi) && !input_present
}

async fn fill(bot_id: &str, reference: &str, text: &str, submit: bool) -> Result<Value, ToolError> {
    manager()
        .call(
            "type",
            json!({ "ref": reference, "text": text, "submit": submit, "bot_id": bot_id }),
        )
        .await
}

fn set_status(id: &str, status: SessionStatus) {
    with_session(id, |s| s.status = status);
    persist();
}

fn fail_session(id: &str, reason: String) {
    with_session(id, |s| {
        s.status = SessionStatus::Failed;
        s.ended_at = Some(now_secs());
        s.fail_reason = Some(reason);
    });
    persist();
}

/// Merge whatever participant names one snapshot exposes into the
/// session record, and mark the roster as seen when the snapshot
/// carried a roster region. Bookkeeping only — persists solely when
/// something actually changed.
fn collect_participants(session_id: &str, platform: MeetingPlatform, snapshot: &Value) {
    let names = extract_participants(platform, snapshot);
    let roster = snapshot_has_roster(snapshot);
    if names.is_empty() && !roster {
        return;
    }
    let changed = with_session(session_id, |s| {
        let before_len = s.participants.len();
        let before_seen = s.participants_roster_seen;
        if roster {
            s.participants_roster_seen = true;
        }
        merge_participants(&mut s.participants, names);
        s.participants.len() != before_len || s.participants_roster_seen != before_seen
    })
    .unwrap_or(false);
    if changed {
        persist();
    }
}

/// Captions on (best effort) + the consent disclosure into the
/// meeting chat (exactly once per session). Runs when the bot first
/// finds itself inside the meeting — from the join flow, or from the
/// watch when admission was granted after `meeting_join` returned.
/// Returns the freshest snapshot seen.
async fn in_meeting_setup(bot_id: &str, session_id: &str, snapshot: &Value) -> Value {
    let mut current = snapshot.clone();

    // Captions: an explicit "turn on" control, or already on.
    let already = get_session(session_id).map(|s| s.captions_on).unwrap_or(None);
    if already.is_none() {
        if let Some(r) = find_ref(&current, &["turn off captions"]) {
            let _ = r; // a "turn off" control exists → captions are on
            with_session(session_id, |s| s.captions_on = Some(true));
        } else if let Some(r) = find_ref(&current, &["turn on captions"]) {
            if let Ok(next) = click(bot_id, &r).await {
                current = next;
            }
            with_session(session_id, |s| s.captions_on = Some(true));
        }
    }

    // Audio capture: start the in-page pipeline BEFORE the
    // disclosure is posted, because which disclosure is honest
    // depends on whether capture actually started. Attempted
    // exactly once per session — the first attempt moves the state
    // out of NotAttempted/Armed whatever the outcome, so a setup
    // re-run (disclosure still unposted) never restarts capture or
    // re-decides the disclosure basis.
    let needs_audio_start = get_session(session_id)
        .map(|s| matches!(s.audio_state, AudioState::NotAttempted | AudioState::Armed))
        .unwrap_or(false);
    if needs_audio_start {
        match manager()
            .call(
                "audio_start",
                json!({ "bot_id": bot_id, "chunk_secs": AUDIO_CHUNK_SECS }),
            )
            .await
        {
            Ok(stats) => {
                let state = stats.get("state").and_then(Value::as_str).unwrap_or("");
                let error = stats
                    .get("error")
                    .and_then(Value::as_str)
                    .map(|s| s.to_string());
                with_session(session_id, |s| match state {
                    "active" => {
                        s.audio_state = AudioState::Active;
                        s.audio_started_at = Some(now_secs());
                        s.audio_error = None;
                    }
                    "failed" => {
                        s.audio_state = AudioState::Failed;
                        s.audio_error = error.or_else(|| {
                            Some("audio_start failed in the meeting page".to_string())
                        });
                    }
                    _ => {
                        s.audio_state = AudioState::Unavailable;
                        s.audio_error = error.or_else(|| {
                            Some("audio capture is unavailable in the meeting page".to_string())
                        });
                    }
                });
            }
            Err(e) => {
                with_session(session_id, |s| {
                    s.audio_state = AudioState::Failed;
                    s.audio_error = Some(format!("audio_start failed: {e}"));
                });
            }
        }
        persist();
    }

    // Consent disclosure — the bot's first chat message, always.
    let posted = get_session(session_id).map(|s| s.consent_posted).unwrap_or(false);
    if !posted {
        // Open the chat panel if it is not open yet: prefer the
        // element labelled exactly "chat"; fall back to any chat
        // entry point.
        let input_present = find_ref(&current, &["send a message", "type a message"]).is_some();
        if !input_present {
            let chat_ref = find_ref(&current, &["chat with everyone"])
                .or_else(|| find_ref(&current, &["chat"]));
            if let Some(r) = chat_ref {
                if let Ok(next) = click(bot_id, &r).await {
                    current = next;
                }
            }
            // Fallback (Jitsi only): the click may have timed out
            // or landed without opening the panel — if the chat
            // input is STILL absent, press the platform's chat
            // shortcut and re-read the page before giving up on
            // the disclosure.
            let platform = get_session(session_id)
                .map(|s| s.platform)
                .unwrap_or(MeetingPlatform::Meet);
            let input_now_present =
                find_ref(&current, &["send a message", "type a message"]).is_some();
            if should_try_chat_shortcut(platform, input_now_present) {
                if let Ok(next) = press_key(bot_id, JITSI_CHAT_SHORTCUT).await {
                    current = next;
                }
            }
        }
        if let Some(input_ref) = find_ref(&current, &["send a message", "type a message"]) {
            // Posting the disclosure is a form submit; the browser
            // `submit` permission gates it like any other submit.
            if check_permission("submit").is_ok() {
                // The wording matches the method actually in use:
                // the audio disclosure only when capture is active.
                let audio_active = get_session(session_id)
                    .map(|s| s.audio_state == AudioState::Active)
                    .unwrap_or(false);
                let message = if audio_active {
                    CONSENT_MESSAGE_AUDIO
                } else {
                    CONSENT_MESSAGE
                };
                if let Ok(next) = fill(bot_id, &input_ref, message, true).await {
                    current = next;
                    with_session(session_id, |s| s.consent_posted = true);
                    persist();
                }
            }
        }
    }

    // Participants: one best-effort pass at the roster, AFTER the
    // disclosure so it can never disturb captions/audio/consent.
    // The current snapshot may already expose names (tiles, or a
    // panel the user left open); otherwise open the participants
    // panel once, read it, and close it again. Every failure is
    // swallowed as "no roster read" — a missing or unclickable
    // panel must never break the in-meeting flow.
    let probe_done = get_session(session_id)
        .map(|s| s.participants_probe_done)
        .unwrap_or(true);
    if !probe_done {
        with_session(session_id, |s| s.participants_probe_done = true);
        let platform = get_session(session_id)
            .map(|s| s.platform)
            .unwrap_or(MeetingPlatform::Meet);
        collect_participants(session_id, platform, &current);
        let panel_already_open =
            find_ref(&current, &["close participants pane"]).is_some();
        if !panel_already_open {
            if let Some(r) = find_ref(&current, &["participants panel"]) {
                if let Ok(opened) = click(bot_id, &r).await {
                    collect_participants(session_id, platform, &opened);
                    current = match find_ref(&opened, &["close participants pane"]) {
                        Some(close_ref) => click(bot_id, &close_ref)
                            .await
                            .unwrap_or(opened),
                        None => opened,
                    };
                }
            }
        }
    }
    current
}

/// The deterministic join walk. Drives the session record to
/// Watching / Waiting (with the watch spawned) or Failed, and
/// returns the final session.
async fn run_join(bot_id: &str, session_id: &str, platform: MeetingPlatform) -> Option<MeetingSession> {
    if let Err(e) = check_permission("visit") {
        fail_session(session_id, format!("browser 'visit' permission denied: {e}"));
        return get_session(session_id);
    }
    let url = get_session(session_id)?.url.clone();
    // Arm the meeting-audio hook BEFORE the meeting page opens: the
    // sidecar's init script only reaches pages created after it is
    // installed. Best-effort — a failure is recorded honestly on the
    // session and the join proceeds captions/chat-only.
    match manager().call("audio_arm", json!({ "bot_id": bot_id })).await {
        Ok(_) => {
            with_session(session_id, |s| s.audio_state = AudioState::Armed);
        }
        Err(e) => {
            with_session(session_id, |s| {
                s.audio_state = AudioState::Failed;
                s.audio_error = Some(format!("audio_arm failed: {e}"));
            });
        }
    }
    persist();
    // WebRTC meeting pages are heavy from the first load: raise the
    // bot's shard RSS allowance BEFORE opening the page, for the
    // meeting's lifetime (released at every terminal point below, in
    // the watch's terminal branches, and in meeting_leave). The
    // parallel drill (2026-11-24) showed the default allowance
    // recycling shards mid-join while `open` was still loading the
    // page, when the raise still sat after the `open` call.
    raise_shard_cap_for_meeting(bot_id).await;
    let mut current = match manager().call("open", json!({ "url": url, "bot_id": bot_id })).await {
        Ok(s) => s,
        Err(e) => {
            fail_session(session_id, format!("could not open the meeting page: {e}"));
            release_shard_cap_if_last(bot_id).await;
            return get_session(session_id);
        }
    };

    for _attempt in 0..14 {
        if let Some(title) = current.get("title").and_then(Value::as_str) {
            if !title.trim().is_empty() {
                with_session(session_id, |s| {
                    if s.title.is_empty() {
                        s.title = title.trim().to_string();
                    }
                });
            }
        }
        match classify_snapshot(platform, &current) {
            JoinState::InMeeting => {
                let latest = in_meeting_setup(bot_id, session_id, &current).await;
                with_session(session_id, |s| {
                    s.status = SessionStatus::Watching;
                    s.last_text = snapshot_text(&latest);
                });
                persist();
                spawn_watch(session_id);
                return get_session(session_id);
            }
            JoinState::WaitingAdmission => {
                with_session(session_id, |s| {
                    s.status = SessionStatus::Waiting;
                    s.last_text = snapshot_text(&current);
                });
                persist();
                spawn_watch(session_id);
                return get_session(session_id);
            }
            JoinState::Ended => {
                fail_session(session_id, "the meeting has already ended".to_string());
                release_shard_cap_if_last(bot_id).await;
                return get_session(session_id);
            }
            JoinState::SignInRequired => {
                fail_session(
                    session_id,
                    "sign-in required: the bot's browser profile is not signed in to this \
                     platform. The owner can sign the bot in from its Browser view, then \
                     share the link again."
                        .to_string(),
                );
                release_shard_cap_if_last(bot_id).await;
                return get_session(session_id);
            }
            JoinState::BlockedDevices => {
                // The browser cannot grant mic/camera (headless): take
                // the platform's own continue-without-them path. The
                // bot never enables either device.
                match find_ref(&current, &["continue without"]) {
                    Some(r) => {
                        if let Ok(next) = click(bot_id, &r).await {
                            current = next;
                            continue;
                        }
                    }
                    None => {
                        fail_session(
                            session_id,
                            "the browser blocked microphone/camera and the page offered no \
                             'continue without' path"
                                .to_string(),
                        );
                        release_shard_cap_if_last(bot_id).await;
                        return get_session(session_id);
                    }
                }
            }
            JoinState::PreJoin => {
                for r in mute_click_refs(&current) {
                    if let Ok(next) = click(bot_id, &r).await {
                        current = next;
                    }
                }
                if let Some(name_ref) = empty_name_field_ref(&current) {
                    if let Ok(next) = fill(bot_id, &name_ref, GUEST_NAME, false).await {
                        current = next;
                    }
                }
                let join_ref = find_ref(&current, &["join now"])
                    .or_else(|| find_ref(&current, &["ask to join"]))
                    .or_else(|| find_ref(&current, &["join meeting"]));
                match join_ref {
                    Some(r) => {
                        if let Ok(next) = click(bot_id, &r).await {
                            current = next;
                        }
                    }
                    None => {
                        // Lobby still rendering; wait and re-read.
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        if let Ok(next) = snap(bot_id).await {
                            current = next;
                        }
                    }
                }
            }
            JoinState::Unknown => {
                tokio::time::sleep(Duration::from_secs(3)).await;
                if let Ok(next) = snap(bot_id).await {
                    current = next;
                }
            }
        }
    }
    fail_session(
        session_id,
        "could not complete the join flow automatically (the page never reached a known \
         in-meeting state). The bot's browser is left open on the meeting page so the owner \
         can inspect it in the Browser view."
            .to_string(),
    );
    release_shard_cap_if_last(bot_id).await;
    get_session(session_id)
}

fn spawn_watch(session_id: &str) {
    {
        let guard = match handles().lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if guard.contains_key(session_id) {
            return;
        }
    }
    let id = session_id.to_string();
    let handle = tokio::spawn(async move { watch_loop(&id).await }).abort_handle();
    if let Ok(mut guard) = handles().lock() {
        guard.entry(session_id.to_string()).or_insert(handle);
    }
}

async fn watch_loop(session_id: &str) {
    let mut failures: u32 = 0;
    let mut poll_index: u64 = 0;
    loop {
        tokio::time::sleep(poll_delay(session_id, poll_index)).await;
        poll_index += 1;
        let Some(session) = get_session(session_id) else {
            return;
        };
        if !session.status.is_active() {
            return;
        }
        if now_secs() - session.started_at > MAX_WATCH_SECS {
            finalize_audio(session_id, &session.bot_id.clone()).await;
            with_session(session_id, |s| {
                s.status = SessionStatus::Ended;
                s.ended_at = Some(now_secs());
                s.fail_reason = Some(format!(
                    "watch stopped at the {}-hour cap",
                    MAX_WATCH_SECS / 3600
                ));
                mark_followup_pending(s);
            });
            if let Some(s) = get_session(session_id) {
                write_notes_file(&s);
            }
            persist();
            release_shard_cap_if_last(&session.bot_id).await;
            return;
        }
        let bot_id = session.bot_id.clone();
        let platform = session.platform;
        match snap(&bot_id).await {
            Err(_) => {
                failures += 1;
                if failures >= MAX_WATCH_FAILURES {
                    finalize_audio(session_id, &bot_id).await;
                    with_session(session_id, |s| {
                        s.status = SessionStatus::Interrupted;
                        s.ended_at = Some(now_secs());
                        s.fail_reason = Some(
                            "the meeting tab stopped answering snapshots (browser closed \
                             or sidecar unreachable); notes harvested so far were kept"
                                .to_string(),
                        );
                        mark_followup_pending(s);
                    });
                    if let Some(s) = get_session(session_id) {
                        write_notes_file(&s);
                    }
                    persist();
                    release_shard_cap_if_last(&bot_id).await;
                    return;
                }
            }
            Ok(current) => {
                failures = 0;
                match classify_snapshot(platform, &current) {
                    JoinState::Ended => {
                        // Stop capture and transcribe the tail
                        // BEFORE the notes are compiled below.
                        finalize_audio(session_id, &bot_id).await;
                        with_session(session_id, |s| {
                            s.status = SessionStatus::Ended;
                            s.ended_at = Some(now_secs());
                            mark_followup_pending(s);
                        });
                        if let Some(s) = get_session(session_id) {
                            write_notes_file(&s);
                        }
                        persist();
                        release_shard_cap_if_last(&bot_id).await;
                        return;
                    }
                    JoinState::InMeeting => {
                        if !session.consent_posted {
                            in_meeting_setup(&bot_id, session_id, &current).await;
                        }
                        collect_participants(session_id, platform, &current);
                        let text = snapshot_text(&current);
                        let prev = get_session(session_id)
                            .map(|s| s.last_text)
                            .unwrap_or_default();
                        let fresh = harvest_new_lines(&prev, &text);
                        if !fresh.is_empty() {
                            let at = now_secs();
                            with_session(session_id, |s| {
                                s.status = SessionStatus::Watching;
                                let base = s.started_at;
                                for line in &fresh {
                                    s.lines.push(NoteLine {
                                        at_secs: at - base,
                                        text: line.clone(),
                                        source: NoteSource::Screen,
                                    });
                                }
                                for q in questions_from_lines(&fresh) {
                                    if !s.questions.contains(&q) && s.questions.len() < 100 {
                                        s.questions.push(q);
                                    }
                                }
                            });
                        }
                        with_session(session_id, |s| s.last_text = text);
                        persist();
                        // Hearing: drain whatever speech chunks the
                        // page buffered since the last poll and
                        // transcribe them into Audio note lines.
                        poll_audio(session_id, &bot_id, false).await;
                    }
                    JoinState::WaitingAdmission => {
                        set_status(session_id, SessionStatus::Waiting);
                    }
                    _ => {}
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

fn resolve_session_for(args: &Value) -> Result<MeetingSession, ToolError> {
    if let Some(id) = args.get("session_id").and_then(Value::as_str) {
        if !id.trim().is_empty() {
            return get_session(id.trim()).ok_or_else(|| {
                ToolError::NotFound(format!("no meeting session '{id}'"))
            });
        }
    }
    let bot_id = resolve_bot_id(args)?;
    let mine: Vec<MeetingSession> = list_sessions()
        .into_iter()
        .filter(|s| s.bot_id == bot_id)
        .collect();
    // list_sessions is newest-first; prefer an active session.
    if let Some(active) = mine.iter().find(|s| s.status.is_active()) {
        return Ok(active.clone());
    }
    mine.into_iter().next().ok_or_else(|| {
        ToolError::NotFound(format!(
            "no meeting session found for bot '{bot_id}' — meeting_join first"
        ))
    })
}

pub struct MeetingJoin;

#[async_trait]
impl Tool for MeetingJoin {
    fn name(&self) -> &str {
        "meeting_join"
    }
    fn description(&self) -> &str {
        "Join a Google Meet / Zoom / Teams / Jitsi web meeting in THIS bot's own browser and start \
         taking notes from its live captions + chat and — when audio capture starts — from the \
         meeting's speech, transcribed locally in passing chunks (the audio itself is never \
         recorded or saved; only the transcript text is kept). Use ONLY with a meeting link the \
         owner just gave you for this occasion — never invent or reuse an old link, and never \
         join from a calendar on your own. The bot enters muted with camera off, identifies \
         itself ('Boom Bot (note-taker)' when a guest name is needed), and its first chat \
         message is a disclosure that says exactly which method is in use (captions/chat, plus \
         audio transcription when audio_state comes back 'active'). A background watch keeps \
         harvesting notes after this call returns; use meeting_status to check \
         progress/questions and meeting_leave at the end. If the result status is 'failed', \
         the bot did NOT attend — relay the fail_reason to the owner honestly."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "url",
                    "string",
                    "The meeting link the owner gave you (meet.google.com, zoom.us, teams.microsoft.com / teams.live.com, or a Jitsi host such as meet.jit.si)",
                ),
                (
                    "bot_id",
                    "string",
                    "Optional bot whose browser joins; defaults to the current turn's bot",
                ),
            ],
            &["url"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let url = req_str(&args, "url")?.trim().to_string();
        let platform = platform_for_url(&url).ok_or_else(|| {
            ToolError::InvalidArgs(format!(
                "'{url}' is not a Google Meet, Zoom, Teams or Jitsi meeting link — \
                 meeting_join only walks those web clients"
            ))
        })?;
        let bot_id = resolve_bot_id(&args)?;

        // Idempotent: an active session for the same bot + link is
        // the same occasion, not a second join.
        if let Some(existing) = list_sessions()
            .into_iter()
            .find(|s| s.bot_id == bot_id && s.url == url && s.status.is_active())
        {
            return Ok(existing.payload());
        }

        let started = now_secs();
        let id = format!(
            "meet_{}_{}",
            started,
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        );
        let notes_path = notes_path_for(&bot_id, &id);
        let session = MeetingSession {
            id: id.clone(),
            bot_id: bot_id.clone(),
            platform,
            url,
            title: String::new(),
            status: SessionStatus::Joining,
            started_at: started,
            ended_at: None,
            consent_posted: false,
            captions_on: None,
            lines: Vec::new(),
            questions: Vec::new(),
            participants: Vec::new(),
            participants_roster_seen: false,
            participants_probe_done: false,
            notes_path: notes_path.to_string_lossy().into_owned(),
            fail_reason: None,
            followup: FollowupState::NotNeeded,
            followup_attempts: 0,
            followup_notified: None,
            audio_state: AudioState::NotAttempted,
            audio_error: None,
            audio_chunks: 0,
            audio_dropped: 0,
            audio_started_at: None,
            audio_page_dropped: 0,
            last_text: String::new(),
        };
        if let Ok(mut guard) = store().lock() {
            guard.insert(id.clone(), session);
        }
        persist();

        match run_join(&bot_id, &id, platform).await {
            Some(final_session) => Ok(final_session.payload()),
            None => Err(ToolError::Other(
                "meeting session disappeared during join".to_string(),
            )),
        }
    }
}

pub struct MeetingStatus;

#[async_trait]
impl Tool for MeetingStatus {
    fn name(&self) -> &str {
        "meeting_status"
    }
    fn description(&self) -> &str {
        "Check a meeting this bot joined with meeting_join: status (joining / waiting for \
         the host to admit / watching / ended / left / interrupted / failed), elapsed time, \
         whether the consent disclosure was posted, how many caption/chat lines have been \
         harvested, the questions seen so far, and the audio capture state (audio_state: \
         not_attempted / armed / active / failed / unavailable, with audio_chunks transcribed \
         and audio_dropped lost, plus audio_error when capture failed). With no session_id, \
         reports this bot's most relevant session."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("session_id", "string", "Optional session id from meeting_join"),
                ("bot_id", "string", "Optional bot; defaults to the current turn's bot"),
            ],
            &[],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        Ok(resolve_session_for(&args)?.payload())
    }
}

pub struct MeetingLeave;

#[async_trait]
impl Tool for MeetingLeave {
    fn name(&self) -> &str {
        "meeting_leave"
    }
    fn description(&self) -> &str {
        "Leave the meeting (stops the note watch, clicks Leave when still inside) and compile \
         the notes file. The result carries the notes path plus an excerpt: use it — together \
         with the full file when it is long — to post the meeting summary and action items \
         (owner + due date only when the notes actually name them) into this conversation. \
         If the watch already ended the session, this just compiles the final notes."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("session_id", "string", "Optional session id from meeting_join"),
                ("bot_id", "string", "Optional bot; defaults to the current turn's bot"),
            ],
            &[],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let session = resolve_session_for(&args)?;
        let id = session.id.clone();

        if let Ok(mut guard) = handles().lock() {
            if let Some(handle) = guard.remove(&id) {
                handle.abort();
            }
        }

        if session.status.is_active() {
            // Best-effort real leave: only when we are actually in.
            if let Ok(current) = snap(&session.bot_id).await {
                if matches!(
                    classify_snapshot(session.platform, &current),
                    JoinState::InMeeting
                ) {
                    if let Some(r) = find_ref(
                        &current,
                        &["leave call", "end call", "leave meeting", "leave the call", "hang up"],
                    ) {
                        let _ = click(&session.bot_id, &r).await;
                    }
                }
            }
            with_session(&id, |s| {
                if s.status.is_active() {
                    s.status = SessionStatus::Left;
                }
                s.ended_at = Some(now_secs());
            });
        }

        // Stop audio capture and transcribe the tail before the
        // notes are compiled (a no-op when capture never started,
        // or when the watch already drained on its terminal path).
        finalize_audio(&id, &session.bot_id).await;

        // Follow-up flag rides the same persist as the notes
        // write below: a failed join keeps `NotNeeded` (the helper
        // refuses Failed), an already-terminal session keeps the
        // state its own ending already set.
        with_session(&id, |s| mark_followup_pending(s));
        let final_session = get_session(&id).unwrap_or(session);
        write_notes_file(&final_session);
        persist();
        release_shard_cap_if_last(&final_session.bot_id).await;

        let notes = compile_notes(&final_session);
        let excerpt: String = notes.chars().take(6000).collect();
        let mut payload = final_session.payload();
        payload["notes_excerpt"] = json!(excerpt);
        payload["notes_truncated"] = json!(notes.chars().count() > 6000);
        Ok(payload)
    }
}

// ---------------------------------------------------------------------------
// Tests — fixture-level: classifier, harvester, notes compiler,
// persistence. No sidecar, no network (the live join itself is
// environment-gated and reported as such).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn snap_json(url: &str, text: &str, elements: Vec<Value>) -> Value {
        json!({ "title": "Meet", "url": url, "text": text, "elements": elements })
    }

    fn el(r: &str, label: &str) -> Value {
        json!({ "ref": r, "label": label })
    }

    #[test]
    fn platform_detection_covers_the_three_web_clients() {
        assert_eq!(
            platform_for_url("https://meet.google.com/abc-defg-hij"),
            Some(MeetingPlatform::Meet)
        );
        assert_eq!(
            platform_for_url("https://us02web.zoom.us/j/123456"),
            Some(MeetingPlatform::Zoom)
        );
        assert_eq!(
            platform_for_url("https://zoom.us/j/123456"),
            Some(MeetingPlatform::Zoom)
        );
        assert_eq!(
            platform_for_url("https://teams.microsoft.com/l/meetup-join/19%3ameeting"),
            Some(MeetingPlatform::Teams)
        );
        assert_eq!(
            platform_for_url("https://teams.live.com/meet/abc"),
            Some(MeetingPlatform::Teams)
        );
        assert_eq!(platform_for_url("https://example.com/meet"), None);
        assert_eq!(platform_for_url("https://meet.google.com.evil.example/x"), None);
    }

    #[test]
    fn platform_detection_covers_jitsi_hosts() {
        assert_eq!(
            platform_for_url("https://meet.jit.si/boomdrill-123456"),
            Some(MeetingPlatform::Jitsi)
        );
        assert_eq!(
            platform_for_url("https://meet.ffmuc.net/boomdrill-123456"),
            Some(MeetingPlatform::Jitsi)
        );
        assert_eq!(
            platform_for_url("https://jitsi.example.org/team-room"),
            Some(MeetingPlatform::Jitsi)
        );
        assert_eq!(
            platform_for_url("https://jitsi.meet.coop/room"),
            Some(MeetingPlatform::Jitsi)
        );
        // A Jitsi lookalike on an unrelated host stays rejected.
        assert_eq!(platform_for_url("https://example.com/jitsi-ish"), None);
    }

    #[test]
    fn classify_jitsi_prejoin_lobby_in_meeting() {
        // Pre-join: name field + "Join meeting" button (labels as the
        // Jitsi web client presents them to the snapshot).
        let prejoin = snap_json(
            "https://meet.jit.si/boomdrill-123456",
            "Join meeting\nYour devices are working properly",
            vec![
                json!({ "ref": "e1", "label": "", "placeholder": "Enter your name" }),
                el("e2", "Join meeting"),
            ],
        );
        assert_eq!(
            classify_snapshot(MeetingPlatform::Jitsi, &prejoin),
            JoinState::PreJoin
        );

        // Lobby on a members-only deployment: no moderator yet.
        let lobby = snap_json(
            "https://meet.jit.si/boomdrill-123456",
            "Asking to join meeting…\nThe conference has not yet started because \
             no moderators have yet arrived. If you'd like to become a moderator \
             please log-in. Otherwise, please wait.",
            vec![],
        );
        assert_eq!(
            classify_snapshot(MeetingPlatform::Jitsi, &lobby),
            JoinState::WaitingAdmission
        );

        // Inside: the hang-up control is labelled "Leave the call".
        let inside = snap_json(
            "https://meet.jit.si/boomdrill-123456",
            "Boomdrill 123456\nDrill Speaker",
            vec![el("e9", "Leave the call"), el("e10", "Chat")],
        );
        assert_eq!(
            classify_snapshot(MeetingPlatform::Jitsi, &inside),
            JoinState::InMeeting
        );
    }

    #[test]
    fn classify_jitsi_device_blocked_prejoin_is_not_in_meeting() {
        // The exact shape the live drill hit on meet.ffmuc.net: a name
        // prompt AND a "Leave the meeting" control on the same screen.
        // The name prompt must win — the bot is not inside yet.
        let blocked_prejoin = snap_json(
            "https://meet.ffmuc.net/boomdrill-123456",
            "Boomdrill 123456\nPlease enter your name to join the meeting\n\
             You need to enable microphone and camera access",
            vec![
                json!({ "ref": "e2", "label": "", "placeholder": "Enter your name" }),
                el("e10", "Leave the meeting"),
                el("e11", "Join meeting"),
            ],
        );
        assert_eq!(
            classify_snapshot(MeetingPlatform::Jitsi, &blocked_prejoin),
            JoinState::PreJoin
        );
        // The join walk can act on this screen: name field + join ref.
        assert_eq!(
            empty_name_field_ref(&blocked_prejoin),
            Some("e2".to_string())
        );
        assert_eq!(
            find_ref(&blocked_prejoin, &["join meeting"]),
            Some("e11".to_string())
        );
    }

    #[test]
    fn classify_meet_prejoin_waiting_in_meeting_ended() {
        let prejoin = snap_json(
            "https://meet.google.com/abc-defg-hij",
            "Ready to join?\nWhat's your name?",
            vec![el("e1", "Turn off microphone"), el("e2", "Join now")],
        );
        assert_eq!(
            classify_snapshot(MeetingPlatform::Meet, &prejoin),
            JoinState::PreJoin
        );

        let waiting = snap_json(
            "https://meet.google.com/abc-defg-hij",
            "Asking to join\nYou'll join the meeting when someone lets you in",
            vec![],
        );
        assert_eq!(
            classify_snapshot(MeetingPlatform::Meet, &waiting),
            JoinState::WaitingAdmission
        );

        let inside = snap_json(
            "https://meet.google.com/abc-defg-hij",
            "Team standup",
            vec![el("e9", "Leave call"), el("e10", "Chat")],
        );
        assert_eq!(
            classify_snapshot(MeetingPlatform::Meet, &inside),
            JoinState::InMeeting
        );

        let ended = snap_json(
            "https://meet.google.com/",
            "You left the meeting\nReturn to home screen",
            vec![],
        );
        assert_eq!(
            classify_snapshot(MeetingPlatform::Meet, &ended),
            JoinState::Ended
        );
    }

    #[test]
    fn classify_signin_blocked_and_zoom_waiting() {
        let signin = snap_json(
            "https://accounts.google.com/v3/signin/identifier",
            "Sign in to continue",
            vec![],
        );
        assert_eq!(
            classify_snapshot(MeetingPlatform::Meet, &signin),
            JoinState::SignInRequired
        );

        let blocked = snap_json(
            "https://meet.google.com/abc-defg-hij",
            "Camera is blocked\nContinue without microphone and camera",
            vec![el("e1", "Continue without microphone and camera")],
        );
        assert_eq!(
            classify_snapshot(MeetingPlatform::Meet, &blocked),
            JoinState::BlockedDevices
        );

        let zoom_waiting = snap_json(
            "https://us02web.zoom.us/j/123",
            "Please wait, the meeting host will let you in soon",
            vec![],
        );
        assert_eq!(
            classify_snapshot(MeetingPlatform::Zoom, &zoom_waiting),
            JoinState::WaitingAdmission
        );
    }

    #[test]
    fn mute_refs_only_click_on_toggles_that_are_on() {
        let s = snap_json(
            "https://meet.google.com/x",
            "",
            vec![
                el("e1", "Turn off microphone"),
                el("e2", "Turn on camera"),
                el("e3", "Turn off camera"),
                el("e4", "Join now"),
            ],
        );
        assert_eq!(mute_click_refs(&s), vec!["e1".to_string(), "e3".to_string()]);
    }

    #[test]
    fn harvest_takes_only_new_content_lines() {
        let prev = "Team standup\nTurn on captions\n10:02";
        let next = "Team standup\nTurn on captions\n10:02\nLan: we ship the fix on Friday\nCan we move the deadline?\nRaise hand";
        let fresh = harvest_new_lines(prev, next);
        assert_eq!(
            fresh,
            vec![
                "Lan: we ship the fix on Friday".to_string(),
                "Can we move the deadline?".to_string()
            ]
        );
        // Nothing new → nothing harvested.
        assert!(harvest_new_lines(next, next).is_empty());
        // Questions are picked out of the harvest.
        assert_eq!(
            questions_from_lines(&fresh),
            vec!["Can we move the deadline?".to_string()]
        );
    }

    fn demo_session() -> MeetingSession {
        MeetingSession {
            id: "meet_test".to_string(),
            bot_id: "bot_a".to_string(),
            platform: MeetingPlatform::Meet,
            url: "https://meet.google.com/abc-defg-hij".to_string(),
            title: "Team standup".to_string(),
            status: SessionStatus::Left,
            started_at: 1_700_000_000,
            ended_at: Some(1_700_000_000 + 1800),
            consent_posted: true,
            captions_on: Some(true),
            lines: vec![
                NoteLine { at_secs: 65, text: "Lan: we ship the fix on Friday".to_string(), source: NoteSource::Screen },
                NoteLine { at_secs: 120, text: "Can we move the deadline?".to_string(), source: NoteSource::Screen },
            ],
            questions: vec!["Can we move the deadline?".to_string()],
            participants: Vec::new(),
            participants_roster_seen: false,
            participants_probe_done: false,
            notes_path: "/tmp/meet_test.md".to_string(),
            fail_reason: None,
            followup: FollowupState::NotNeeded,
            followup_attempts: 0,
            followup_notified: None,
            audio_state: AudioState::NotAttempted,
            audio_error: None,
            audio_chunks: 0,
            audio_dropped: 0,
            audio_started_at: None,
            audio_page_dropped: 0,
            last_text: String::new(),
        }
    }

    #[test]
    fn compile_notes_carries_evidence_and_disclosure() {
        let notes = compile_notes(&demo_session());
        assert!(notes.contains("Team standup"));
        assert!(notes.contains("Consent disclosure posted in meeting chat: yes"));
        assert!(notes.contains("[00:01:05] Lan: we ship the fix on Friday"));
        assert!(notes.contains("## Questions seen"));
        assert!(notes.contains("recorded no audio or video"));
        assert!(notes.contains("Duration: 00:30:00"));
    }

    #[test]
    fn index_roundtrips_through_disk() {
        let dir = std::env::temp_dir().join(format!(
            "boom-meeting-test-{}",
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // load of a missing index is an empty map, not an error.
        assert!(load_index(&dir).is_empty());
        let mut map = HashMap::new();
        map.insert("meet_test".to_string(), demo_session());
        let body = serde_json::to_string_pretty(
            &map.values().cloned().collect::<Vec<_>>(),
        )
        .unwrap();
        std::fs::write(index_path(&dir), body).unwrap();
        let loaded = load_index(&dir);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded["meet_test"].lines.len(), 2);
        assert_eq!(loaded["meet_test"].status, SessionStatus::Left);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn followup_mark_pending_only_for_terminal_with_lines() {
        // Ended with lines → Pending.
        let mut s = demo_session();
        s.status = SessionStatus::Ended;
        mark_followup_pending(&mut s);
        assert_eq!(s.followup, FollowupState::Pending);
        // Idempotent: a second mark never rewinds.
        s.followup = FollowupState::Done;
        mark_followup_pending(&mut s);
        assert_eq!(s.followup, FollowupState::Done);
        // Ended with no lines → SkippedEmpty (no turn is owed).
        let mut s = demo_session();
        s.status = SessionStatus::Left;
        s.lines.clear();
        mark_followup_pending(&mut s);
        assert_eq!(s.followup, FollowupState::SkippedEmpty);
        // Failed join → NotNeeded (a failed join is not a meeting).
        let mut s = demo_session();
        s.status = SessionStatus::Failed;
        mark_followup_pending(&mut s);
        assert_eq!(s.followup, FollowupState::NotNeeded);
        // Still active → untouched.
        let mut s = demo_session();
        s.status = SessionStatus::Watching;
        mark_followup_pending(&mut s);
        assert_eq!(s.followup, FollowupState::NotNeeded);
    }

    #[test]
    fn followup_claim_happens_exactly_once_and_busy_release_counts() {
        let mut s = demo_session();
        s.followup = FollowupState::Pending;
        assert!(try_claim_followup(&mut s, 100));
        // A second poll tick cannot claim the same session again.
        assert!(!try_claim_followup(&mut s, 101));
        // Busy release: back to Pending, attempt counted, claimable again.
        assert_eq!(release_claim(&mut s), 1);
        assert_eq!(s.followup, FollowupState::Pending);
        assert!(try_claim_followup(&mut s, 102));
    }

    #[test]
    fn reconcile_interrupted_with_lines_goes_pending_and_writes_notes() {
        let dir = std::env::temp_dir().join(format!(
            "boom-meeting-reconcile-{}",
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = demo_session();
        s.status = SessionStatus::Watching;
        s.notes_path = dir.join("notes.md").to_string_lossy().into_owned();
        let needs_notes = reconcile_session(&mut s, false);
        assert!(needs_notes);
        assert_eq!(s.status, SessionStatus::Interrupted);
        assert_eq!(s.followup, FollowupState::Pending);
        assert!(s.fail_reason.as_deref().unwrap_or("").contains("restarted"));
        write_notes_file(&s);
        assert!(std::path::Path::new(&s.notes_path).exists());
        std::fs::remove_dir_all(&dir).ok();
        // Interrupted with no lines → SkippedEmpty, no notes write.
        let mut s = demo_session();
        s.status = SessionStatus::Watching;
        s.lines.clear();
        assert!(!reconcile_session(&mut s, false));
        assert_eq!(s.followup, FollowupState::SkippedEmpty);
    }

    #[test]
    fn reconcile_claimed_resolves_by_digest_presence() {
        // Claimed, no digest → the turn never finished: re-queue.
        let mut s = demo_session();
        s.followup = FollowupState::Claimed { at: 123 };
        reconcile_session(&mut s, false);
        assert_eq!(s.followup, FollowupState::Pending);
        // Claimed, digest exists → the turn DID finish (R1 window):
        // settle Done, never re-run.
        let mut s = demo_session();
        s.followup = FollowupState::Claimed { at: 123 };
        reconcile_session(&mut s, true);
        assert_eq!(s.followup, FollowupState::Done);
        // Done / Pending pass through untouched.
        let mut s = demo_session();
        s.followup = FollowupState::Done;
        reconcile_session(&mut s, false);
        assert_eq!(s.followup, FollowupState::Done);
        let mut s = demo_session();
        s.followup = FollowupState::Pending;
        reconcile_session(&mut s, false);
        assert_eq!(s.followup, FollowupState::Pending);
    }

    #[test]
    fn old_index_without_followup_fields_still_deserializes() {
        let mut body = serde_json::to_value(demo_session()).unwrap();
        let obj = body.as_object_mut().unwrap();
        obj.remove("followup");
        obj.remove("followup_attempts");
        obj.remove("followup_notified");
        let loaded: MeetingSession = serde_json::from_value(body).unwrap();
        assert_eq!(loaded.followup, FollowupState::NotNeeded);
        assert_eq!(loaded.followup_attempts, 0);
        assert_eq!(loaded.followup_notified, None);
    }

    #[test]
    fn chat_shortcut_fallback_is_jitsi_only_and_only_when_input_absent() {
        // The live-drill failure shape: Jitsi, click attempted, the
        // chat input never appeared → press the shortcut.
        assert!(should_try_chat_shortcut(MeetingPlatform::Jitsi, false));
        // Input already there (click worked, or panel was open):
        // no key press — the disclosure path proceeds untouched.
        assert!(!should_try_chat_shortcut(MeetingPlatform::Jitsi, true));
        // Other platforms keep the click-only flow byte-for-byte,
        // even with the input absent.
        assert!(!should_try_chat_shortcut(MeetingPlatform::Meet, false));
        assert!(!should_try_chat_shortcut(MeetingPlatform::Zoom, false));
        assert!(!should_try_chat_shortcut(MeetingPlatform::Teams, false));
        assert!(!should_try_chat_shortcut(MeetingPlatform::Meet, true));
    }

    #[test]
    fn consent_message_is_precise_about_method() {
        // The plain disclosure must not overclaim: captions + chat
        // only, no audio/video recording, mic/camera off.
        assert!(CONSENT_MESSAGE.contains("captions"));
        assert!(CONSENT_MESSAGE.contains("do not record audio or video"));
        assert!(GUEST_NAME.to_lowercase().contains("bot"));
    }

    #[test]
    fn consent_message_audio_is_precise_about_transcription() {
        // The audio disclosure must say the true mechanism:
        // speech is transcribed to text, the audio itself is NOT
        // recorded or saved, only the transcript text is kept —
        // and it must never claim the bot does not listen (it
        // does: transcription is listening, honestly disclosed).
        assert!(CONSENT_MESSAGE_AUDIO.contains("transcribe"));
        assert!(CONSENT_MESSAGE_AUDIO.contains("not recorded or saved"));
        assert!(CONSENT_MESSAGE_AUDIO.contains("only the transcript text is kept"));
        assert!(CONSENT_MESSAGE_AUDIO.contains("captions"));
        assert!(CONSENT_MESSAGE_AUDIO.contains("microphone and camera stay off"));
        let lower = CONSENT_MESSAGE_AUDIO.to_lowercase();
        assert!(!lower.contains("i do not listen"));
        assert!(!lower.contains("i don't listen"));
        assert!(!lower.contains("do not record audio or video"));
    }

    #[test]
    fn compile_notes_with_audio_lines_describes_transcription_method() {
        let mut s = demo_session();
        s.audio_state = AudioState::Active;
        s.audio_started_at = Some(s.started_at + 10);
        s.audio_chunks = 3;
        s.audio_dropped = 1;
        s.lines.push(NoteLine {
            at_secs: 200,
            text: "We agreed to move the launch to Monday".to_string(),
            source: NoteSource::Audio,
        });
        let notes = compile_notes(&s);
        // Audio lines are marked, screen lines keep the old format.
        assert!(notes.contains("[00:03:20] (audio) We agreed to move the launch to Monday"));
        assert!(notes.contains("[00:01:05] Lan: we ship the fix on Friday"));
        // The Method paragraph tells the truth about transcription:
        // local whisper, audio NOT saved, no recording exists.
        assert!(notes.contains("transcribed from the meeting's audio by a local whisper model"));
        assert!(notes.contains("was NOT saved — no recording exists"));
        assert!(notes.contains("only the transcript text was kept"));
        assert!(!notes.contains("The bot recorded no audio or video"));
        // The dropped chunk is reported, not hidden.
        assert!(notes.contains("1 audio chunk(s) were dropped or failed transcription"));
    }

    #[test]
    fn compile_notes_audio_failed_says_so_and_stays_captions_only() {
        let mut s = demo_session();
        s.audio_state = AudioState::Failed;
        s.audio_error = Some("audio_start failed: AudioContext stayed 'suspended'".to_string());
        let notes = compile_notes(&s);
        assert!(notes.contains("recorded no audio or video"));
        assert!(notes.contains("Audio transcription was attempted but failed"));
        assert!(notes.contains("AudioContext stayed 'suspended'"));
        assert!(notes.contains("captions/chat only"));
        // Unavailable reports the same way, with its own state word.
        let mut s = demo_session();
        s.audio_state = AudioState::Unavailable;
        s.audio_error = Some("no remote audio tracks appeared".to_string());
        let notes = compile_notes(&s);
        assert!(notes.contains("Audio transcription was attempted but unavailable"));
        assert!(notes.contains("no remote audio tracks appeared"));
    }

    #[test]
    fn note_line_source_roundtrips_and_defaults_to_screen() {
        // An audio line survives the index JSON roundtrip as Audio.
        let mut s = demo_session();
        s.lines.push(NoteLine {
            at_secs: 42,
            text: "spoken words".to_string(),
            source: NoteSource::Audio,
        });
        let body = serde_json::to_string(&s).unwrap();
        let loaded: MeetingSession = serde_json::from_str(&body).unwrap();
        assert_eq!(loaded.lines[2].source, NoteSource::Audio);
        assert_eq!(loaded.lines[0].source, NoteSource::Screen);
        // An old index entry without `source` (and without any of
        // the audio fields) still loads, as Screen / NotAttempted.
        let mut v = serde_json::to_value(demo_session()).unwrap();
        let obj = v.as_object_mut().unwrap();
        for line in obj["lines"].as_array_mut().unwrap() {
            line.as_object_mut().unwrap().remove("source");
        }
        for key in ["audio_state", "audio_error", "audio_chunks", "audio_dropped", "audio_started_at"] {
            obj.remove(key);
        }
        let loaded: MeetingSession = serde_json::from_value(v).unwrap();
        assert!(loaded.lines.iter().all(|l| l.source == NoteSource::Screen));
        assert_eq!(loaded.audio_state, AudioState::NotAttempted);
        assert_eq!(loaded.audio_chunks, 0);
        assert_eq!(loaded.audio_started_at, None);
        // The payload surfaces the audio facts for meeting_status.
        let p = demo_session().payload();
        assert_eq!(p["audio_state"], "not_attempted");
        assert_eq!(p["audio_chunks"], 0);
        assert_eq!(p["audio_dropped"], 0);
        assert!(p["audio_error"].is_null());
    }

    #[test]
    fn poll_delay_stays_in_band_and_spreads_across_sessions() {
        // Every delay is the 20 s cadence plus 0..=10 s of jitter.
        for index in 0..50u64 {
            let d = poll_delay("meet_123_456", index);
            assert!(d >= Duration::from_secs(POLL_SECS));
            assert!(d <= Duration::from_secs(POLL_SECS + POLL_JITTER_SECS));
        }
        // Deterministic: same session + index → same delay.
        assert_eq!(poll_delay("meet_a", 7), poll_delay("meet_a", 7));
        // Different sessions do not all share one cadence: across
        // a roster of sessions at the same poll index, more than
        // one distinct delay appears (the desynchronisation the
        // jitter exists for).
        let distinct: std::collections::HashSet<Duration> = (0..24)
            .map(|i| poll_delay(&format!("meet_{i}"), 0))
            .collect();
        assert!(distinct.len() > 1, "jitter collapsed to one delay: {distinct:?}");
    }

    // Fixture reduced from the live probe dump
    // (boom-ts-bridges/restock-meeting-2026-12/evidence/probe/
    // c-panel-open-*): panel OPEN on meet.ffmuc.net, viewer is
    // "Drill Speaker", remote guest is "Probe Second". Line
    // structure is verbatim; only the banner/timer lines moved.
    fn jitsi_panel_open_snapshot() -> Value {
        snap_json(
            "https://meet.ffmuc.net/boomparticipantsprobe354121",
            "Boomparticipantsprobe 354121\n00:55\nPerformance settings\n\
             Probe Second\nVideo thumbnails\nDrill Speaker\nProbe Second\n\
             Toolbar\n2\n\nParticipants\nMeeting participants (2)\n\
             Invite someone\nStart typing to filter participants\nPS\n\
             Probe Second\nMute\nDS\nDrill Speaker\n\u{a0}(you)\nModerator\n\
             Add breakout room\nMute all\nLeave the meeting",
            vec![
                el("e4", "Drill Speaker - Pin"),
                json!({ "ref": "e5", "label": "Drill Speaker", "aria_label": "Edit display name, Drill Speaker" }),
                el("e6", "Probe Second - Pin"),
                el("e7", "Mute microphone"),
                el("e16", "Close participants pane"),
                json!({ "ref": "e23", "label": "Mute", "aria_label": "Mute Probe Second" }),
            ],
        )
    }

    // Same room, panel CLOSED (probe a-panel-closed-*): no roster
    // region in the text; names only on tile controls.
    fn jitsi_panel_closed_snapshot() -> Value {
        snap_json(
            "https://meet.ffmuc.net/boomparticipantsprobe354121",
            "Boomparticipantsprobe 354121\n00:36\nPerformance settings\n\
             Probe Second\nVideo thumbnails\nDrill Speaker\nProbe Second\n\
             PS\nToolbar\n2",
            vec![
                el("e4", "Drill Speaker - Pin"),
                json!({ "ref": "e5", "label": "Drill Speaker", "aria_label": "Edit display name, Drill Speaker" }),
                el("e6", "Probe Second - Pin"),
                el("e7", "Mute microphone"),
                el("e16", "Open participants panel. 2 participants"),
            ],
        )
    }

    #[test]
    fn extract_participants_from_open_panel_roster() {
        let snap = jitsi_panel_open_snapshot();
        assert!(snapshot_has_roster(&snap));
        // Roster order (panel order: remote row first, local row
        // second), initials / "(you)" / "Moderator" / "Mute" rows
        // filtered, nobody invented.
        assert_eq!(
            extract_participants(MeetingPlatform::Jitsi, &snap),
            vec!["Probe Second".to_string(), "Drill Speaker".to_string()]
        );
    }

    #[test]
    fn extract_participants_from_closed_panel_tiles() {
        let snap = jitsi_panel_closed_snapshot();
        assert!(!snapshot_has_roster(&snap));
        // Tile signals only, in element order; the "Mute microphone"
        // toolbar toggle must NOT yield a participant "microphone".
        assert_eq!(
            extract_participants(MeetingPlatform::Jitsi, &snap),
            vec!["Drill Speaker".to_string(), "Probe Second".to_string()]
        );
    }

    #[test]
    fn extract_participants_roster_region_with_no_surviving_rows() {
        // The panel was read (roster_seen) but every row filtered
        // out — extraction is empty WITHOUT claiming nobody was
        // there; the flag is what carries the distinction.
        let snap = snap_json(
            "https://meet.ffmuc.net/room",
            "Meeting participants (1)\nInvite someone\n\
             Start typing to filter participants\nDS\n\u{a0}(you)\n\
             Add breakout room\nMute all",
            vec![],
        );
        assert!(snapshot_has_roster(&snap));
        assert!(extract_participants(MeetingPlatform::Jitsi, &snap).is_empty());
    }

    #[test]
    fn extract_participants_invents_nothing_on_unprobed_platforms() {
        // A Meet-shaped page carries none of the probed signals:
        // bare name-like text lines are NOT a roster.
        let snap = snap_json(
            "https://meet.google.com/abc-defg-hij",
            "Team standup\nLan Nguyen\nMinh Tran\nPeople",
            vec![el("e1", "Leave call"), el("e2", "People")],
        );
        assert!(!snapshot_has_roster(&snap));
        assert!(extract_participants(MeetingPlatform::Meet, &snap).is_empty());
        assert!(extract_participants(MeetingPlatform::Zoom, &snap).is_empty());
        assert!(extract_participants(MeetingPlatform::Teams, &snap).is_empty());
    }

    #[test]
    fn extract_participants_strips_you_suffix_and_caps() {
        let mut text = String::from("Meeting participants (60)\n");
        text.push_str("Lan Nguyen (you)\n");
        for i in 0..60 {
            text.push_str(&format!("Guest Number {i}\n"));
        }
        text.push_str("Add breakout room\n");
        let snap = snap_json("https://meet.ffmuc.net/room", &text, vec![]);
        let names = extract_participants(MeetingPlatform::Jitsi, &snap);
        assert_eq!(names[0], "Lan Nguyen");
        assert_eq!(names.len(), MAX_PARTICIPANTS);
    }

    #[test]
    fn merge_participants_unions_in_first_seen_order() {
        let mut into = vec!["Probe Second".to_string()];
        merge_participants(
            &mut into,
            vec![
                "Drill Speaker".to_string(),
                "Probe Second".to_string(),
                "Drill Speaker".to_string(),
                "Third Guest".to_string(),
            ],
        );
        assert_eq!(into, vec!["Probe Second", "Drill Speaker", "Third Guest"]);
    }

    #[test]
    fn compile_notes_lists_participants_or_states_unavailable() {
        let mut s = demo_session();
        s.participants = vec!["Probe Second".to_string(), "Drill Speaker".to_string()];
        s.participants_roster_seen = true;
        let notes = compile_notes(&s);
        assert!(notes.contains("## Participants\n\n- Probe Second\n- Drill Speaker\n"));
        // The section sits in the facts block, before the Method note.
        assert!(notes.find("## Participants").unwrap() < notes.find("> Method:").unwrap());

        let notes = compile_notes(&demo_session());
        assert!(notes.contains("## Participants"));
        assert!(notes.contains(
            "(participant list unavailable — the meeting page did not expose a readable roster)"
        ));
        assert!(!notes.contains("- Probe Second"));
    }

    #[test]
    fn participants_payload_and_old_index_compat() {
        let mut s = demo_session();
        s.participants = vec!["Drill Speaker".to_string()];
        s.participants_roster_seen = true;
        let p = s.payload();
        assert_eq!(p["participants"], json!(["Drill Speaker"]));
        assert_eq!(p["participants_roster_seen"], true);

        // An index entry written before participants existed loads
        // with an empty list and roster unseen.
        let mut v = serde_json::to_value(demo_session()).unwrap();
        let obj = v.as_object_mut().unwrap();
        obj.remove("participants");
        obj.remove("participants_roster_seen");
        let loaded: MeetingSession = serde_json::from_value(v).unwrap();
        assert!(loaded.participants.is_empty());
        assert!(!loaded.participants_roster_seen);
    }

    #[test]
    fn meeting_rss_cap_parsing_defaults_and_bounds() {
        assert_eq!(parse_meeting_rss_cap(None), DEFAULT_MEETING_RSS_CAP_MB);
        assert_eq!(parse_meeting_rss_cap(Some("1500")), 1500);
        assert_eq!(parse_meeting_rss_cap(Some(" 2048 ")), 2048);
        // Implausible values fall back to the default instead of
        // reaching the watchdog: too small would recycle the
        // meeting tab, absurdly large would disable the cap.
        assert_eq!(parse_meeting_rss_cap(Some("64")), DEFAULT_MEETING_RSS_CAP_MB);
        assert_eq!(parse_meeting_rss_cap(Some("99999")), DEFAULT_MEETING_RSS_CAP_MB);
        assert_eq!(parse_meeting_rss_cap(Some("abc")), DEFAULT_MEETING_RSS_CAP_MB);
        assert_eq!(parse_meeting_rss_cap(Some("")), DEFAULT_MEETING_RSS_CAP_MB);
    }
}
