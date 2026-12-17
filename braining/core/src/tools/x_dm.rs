//! `x_dm_conversations` / `x_dm_read` / `x_dm_send` — X (Twitter)
//! direct messages through the calling bot's OWN browser.
//!
//! There is deliberately no X API and no separate bridge process:
//! the bot's persistent Chromium profile already carries its X
//! session (the owner signs in once, themselves, in the bot's live
//! browser view), and these tools drive that browser through the
//! same sidecar seam `meeting.rs` uses
//! (`super::browser::manager().call(...)`). Nothing here reads,
//! asks for, or stores an X password or cookie — a signed-out
//! profile is reported honestly as `not_logged_in` for the owner
//! to fix in the live view, and an identity challenge is reported
//! as `challenge` for the owner to clear via `browser_request_help`;
//! the bot never tries to solve one.
//!
//! Per-bot isolation is the standing rule: the schema declares no
//! `bot_id`, and the effective bot is resolved from the turn
//! context via `browser::resolve_bot_id` — a bot can only ever
//! read or send DMs in its own X account.

use std::collections::HashSet;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};

use super::browser::{check_permission, manager, resolve_bot_id};
use super::{req_str, schema_of, Tool, ToolError};

/// X's DM inbox.
const MESSAGES_URL: &str = "https://x.com/messages";
/// Default / cap for `x_dm_conversations`' `limit`.
const DEFAULT_LIMIT: usize = 20;
const MAX_LIMIT: usize = 50;
/// Longest DM text `x_dm_send` accepts.
const MAX_TEXT_CHARS: usize = 10_000;
/// Thread parse caps: messages kept and total text characters kept.
const MAX_MESSAGES: usize = 100;
const MAX_THREAD_CHARS: usize = 20_000;
/// Whole-flow deadline for every tool in this module.
const FLOW_TIMEOUT_SECS: u64 = 120;

// ---------------------------------------------------------------------------
// Snapshot helpers (small local copies of meeting.rs's private helpers —
// meeting's are not pub, and this module must not edit meeting.rs)
// ---------------------------------------------------------------------------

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

fn snapshot_title(snapshot: &Value) -> String {
    snapshot
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// Visible label of one snapshot element, whichever field the
/// sidecar populated (label / text / name / placeholder / aria).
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

fn elements_of(snapshot: &Value) -> &[Value] {
    snapshot
        .get("elements")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// First element ref whose label contains any needle
/// (case-insensitive) — the local twin of `meeting::find_ref`.
fn find_ref(snapshot: &Value, needles: &[&str]) -> Option<String> {
    for el in elements_of(snapshot) {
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

// ---------------------------------------------------------------------------
// Page-state classification (pure, fixture-tested)
// ---------------------------------------------------------------------------

/// Positive evidence that the snapshot shows a SIGNED-IN DM inbox
/// or thread — as opposed to a page that merely sits on a
/// `/messages` URL. A signed-out profile can land on
/// `https://x.com/messages` with an empty shell (no redirect, no
/// password field), so the URL alone proves nothing: `Ready`
/// requires at least one of these signs.
///
/// - a conversation element (an `href` naming `/messages/<id>`,
///   the same pattern the inbox parser reads);
/// - an element labelled "Search Direct Messages" or "New message";
/// - a compose box (the same lookup `x_dm_send` uses);
/// - on a thread page (`/messages/<id>`), at least one message
///   parsed out of the page text.
pub fn has_logged_in_evidence(snapshot: &Value) -> bool {
    if !parse_conversations(snapshot).is_empty() {
        return true;
    }
    for el in elements_of(snapshot) {
        let label = element_label(el).to_ascii_lowercase();
        if label.contains("search direct messages") || label.contains("new message") {
            return true;
        }
    }
    if compose_ref(snapshot).is_some() {
        return true;
    }
    let url = snapshot_url(snapshot).to_ascii_lowercase();
    if let Some(idx) = url.find("/messages/") {
        let rest = &url[idx + "/messages/".len()..];
        let thread_id = rest.split(['?', '#', '/']).next().unwrap_or("");
        if !thread_id.is_empty() && !parse_thread(snapshot).is_empty() {
            return true;
        }
    }
    false
}

/// Where the bot's browser sits with respect to X DMs, read off a
/// snapshot. Login and challenge walls win over everything else:
/// acting on a walled page would fabricate results. Past the
/// walls, `Ready` requires positive evidence of a signed-in inbox
/// or thread (`has_logged_in_evidence`) — a `/messages` URL by
/// itself is NOT enough, because a signed-out profile can sit on
/// that URL with an empty page and would otherwise be misreported
/// as a ready, empty inbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XPageState {
    /// Signed-in DM UI is present (positive evidence seen).
    Ready,
    /// The bot's profile is not signed in to X.
    LoginRequired,
    /// X wants an identity check only the owner may complete.
    Challenge,
    /// None of the known shapes matched (or the page is empty).
    Unknown,
}

pub fn classify_snapshot(snapshot: &Value) -> XPageState {
    let url = snapshot_url(snapshot).to_ascii_lowercase();
    let text = snapshot_text(snapshot).to_ascii_lowercase();

    if url.contains("/account/access") {
        return XPageState::Challenge;
    }
    if [
        "verify your identity",
        "confirm your identity",
        "unusual login activity",
        "account is temporarily locked",
    ]
    .iter()
    .any(|n| text.contains(n))
    {
        return XPageState::Challenge;
    }
    if url.contains("/i/flow/login") || url.contains("/login") {
        return XPageState::LoginRequired;
    }
    let has_password_input = elements_of(snapshot).iter().any(|el| {
        el.get("tag").and_then(Value::as_str) == Some("input")
            && el
                .get("type")
                .and_then(Value::as_str)
                .map(|t| t.eq_ignore_ascii_case("password"))
                .unwrap_or(false)
    });
    if has_password_input {
        return XPageState::LoginRequired;
    }
    if has_logged_in_evidence(snapshot) {
        return XPageState::Ready;
    }
    XPageState::Unknown
}

/// The honest status payload for a walled page, or `None` when the
/// page is not walled. Login/challenge are RESULTS, not errors:
/// the bot reports them and the owner acts in the live view.
fn wall_payload(snapshot: &Value) -> Option<Value> {
    match classify_snapshot(snapshot) {
        XPageState::LoginRequired => Some(json!({
            "status": "not_logged_in",
            "url": snapshot_url(snapshot),
            "guidance": "This bot is not signed in to X. The account owner needs to sign in to X \
                         once in this bot's browser (live view); the session then persists in the \
                         bot's profile. Do NOT ask the owner for their X password in chat, and do \
                         not try to sign in for them.",
        })),
        XPageState::Challenge => Some(json!({
            "status": "challenge",
            "url": snapshot_url(snapshot),
            "guidance": "X is asking for an identity check on this account. Do not try to solve \
                         it. Use browser_request_help to park this and let the owner clear the \
                         challenge in the bot's live browser view, then retry.",
        })),
        _ => None,
    }
}

/// `Unknown` pages are an honest error naming what was actually
/// seen — never a fabricated empty result.
fn unknown_page_error(snapshot: &Value) -> ToolError {
    ToolError::Other(format!(
        "could not recognize the X page the bot's browser is on (title='{}', url='{}') — \
         the DM UI may have changed, or the page did not finish loading. \
         The sign-in state could not be verified from this page; if the owner has not \
         signed in to X in this bot's browser yet, that may be the first thing to check. \
         Take a browser_snapshot to inspect it before retrying.",
        snapshot_title(snapshot),
        snapshot_url(snapshot)
    ))
}

// ---------------------------------------------------------------------------
// Conversation-id validation + list parsing (pure, fixture-tested)
// ---------------------------------------------------------------------------

/// X conversation ids are `123-456` (1:1) or a single number
/// (group). Anything else is refused before it can reach a URL.
pub fn validate_conversation_id(raw: &str) -> Result<String, ToolError> {
    let id = raw.trim();
    let valid = !id.is_empty()
        && id.chars().all(|c| c.is_ascii_digit() || c == '-')
        && id.matches('-').count() <= 1
        && !id.starts_with('-')
        && !id.ends_with('-')
        && id.split('-').all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()));
    if valid {
        Ok(id.to_string())
    } else {
        Err(ToolError::InvalidArgs(format!(
            "invalid conversation_id '{raw}' — X conversation ids look like '123-456' or a single number"
        )))
    }
}

/// Extract the conversation id from an element `href`, relative
/// (`/messages/111-222`) or absolute
/// (`https://x.com/messages/111-222?foo=bar`).
fn conversation_id_from_href(href: &str) -> Option<String> {
    let idx = href.find("/messages/")?;
    let rest = &href[idx + "/messages/".len()..];
    let id: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    validate_conversation_id(&id).ok()
}

/// One conversation row parsed from the inbox snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conversation {
    pub conversation_id: String,
    pub label: String,
    pub reference: String,
}

/// Parse the conversation list out of an inbox snapshot's
/// elements: anchors whose href names a conversation, deduped by
/// id (first ref wins), label = first line of the element's label.
pub fn parse_conversations(snapshot: &Value) -> Vec<Conversation> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for el in elements_of(snapshot) {
        let Some(href) = el.get("href").and_then(Value::as_str) else {
            continue;
        };
        let Some(id) = conversation_id_from_href(href) else {
            continue;
        };
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(reference) = el.get("ref").and_then(Value::as_str) else {
            continue;
        };
        let label = element_label(el)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        out.push(Conversation {
            conversation_id: id.clone(),
            label: if label.is_empty() { id } else { label },
            reference: reference.to_string(),
        });
    }
    out
}

fn conversation_json(c: &Conversation) -> Value {
    json!({
        "conversation_id": c.conversation_id,
        "label": c.label,
        "ref": c.reference,
    })
}

// ---------------------------------------------------------------------------
// Thread parsing (pure, fixture-tested)
// ---------------------------------------------------------------------------

/// X web chrome lines that ride along in a snapshot's text; they
/// are navigation/composer furniture, never message content.
const CHROME_LINES: &[&str] = &[
    "Message",
    "Send",
    "Search",
    "Home",
    "Explore",
    "Notifications",
    "Messages",
    "Bookmarks",
    "Profile",
    "More",
    "Post",
];

fn is_chrome_line(line: &str) -> bool {
    CHROME_LINES.iter().any(|c| line.eq_ignore_ascii_case(c))
}

/// A standalone time separator: `h:mm AM/PM`.
fn is_time_line(line: &str) -> bool {
    let mut parts = line.split_whitespace();
    let (Some(hm), Some(ampm), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    if !ampm.eq_ignore_ascii_case("AM") && !ampm.eq_ignore_ascii_case("PM") {
        return false;
    }
    let mut hm_parts = hm.split(':');
    let (Some(h), Some(m), None) = (hm_parts.next(), hm_parts.next(), hm_parts.next()) else {
        return false;
    };
    (1..=2).contains(&h.len())
        && h.chars().all(|c| c.is_ascii_digit())
        && m.len() == 2
        && m.chars().all(|c| c.is_ascii_digit())
}

/// A standalone date separator: `Nov 22, 2026`, `22 Nov 2026`,
/// `2026-11-22`, or `11/22/2026`.
fn is_date_line(line: &str) -> bool {
    const MONTHS: &[&str] = &[
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
        "january", "february", "march", "april", "june", "july", "august", "september",
        "october", "november", "december",
    ];
    let lower = line.to_ascii_lowercase();
    let has_month = MONTHS
        .iter()
        .any(|m| lower.split(|c: char| !c.is_alphabetic()).any(|w| w == *m));
    let has_digit = line.chars().any(|c| c.is_ascii_digit());
    if has_month && has_digit && line.chars().count() <= 20 {
        return true;
    }
    // 2026-11-22
    let b = line.as_bytes();
    if b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && line
            .chars()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
    {
        return true;
    }
    // 11/22/2026
    let parts: Vec<&str> = line.split('/').collect();
    parts.len() == 3
        && parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        && parts[2].len() == 4
}

fn is_separator_line(line: &str) -> bool {
    is_time_line(line) || is_date_line(line)
}

/// One parsed DM. There is deliberately NO sender field: the
/// snapshot text does not reliably say who sent what, and guessing
/// a direction would fabricate evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmMessage {
    pub text: String,
    pub time: Option<String>,
}

/// Parse a thread snapshot's text into messages. Content lines
/// accumulate into the current message; a time/date separator
/// closes the current message and stamps it (a separator seen
/// before any content stamps the NEXT message instead — X renders
/// separators both ways around a group).
pub fn parse_thread(snapshot: &Value) -> Vec<DmMessage> {
    let text = snapshot_text(snapshot);
    let mut messages: Vec<DmMessage> = Vec::new();
    let mut buffer: Vec<String> = Vec::new();
    let mut pending_time: Option<String> = None;
    let mut total_chars: usize = 0;

    let flush = |buffer: &mut Vec<String>,
                 pending_time: &mut Option<String>,
                 messages: &mut Vec<DmMessage>,
                 total_chars: &mut usize,
                 time: Option<String>| {
        if buffer.is_empty() {
            return;
        }
        let body = buffer.join("\n");
        buffer.clear();
        *total_chars += body.chars().count();
        if messages.len() >= MAX_MESSAGES || *total_chars > MAX_THREAD_CHARS {
            return;
        }
        messages.push(DmMessage {
            text: body,
            time: time.or_else(|| pending_time.take()),
        });
        *pending_time = None;
    };

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || is_chrome_line(line) {
            continue;
        }
        if is_separator_line(line) {
            if buffer.is_empty() {
                if pending_time.is_none() {
                    pending_time = Some(line.to_string());
                }
            } else {
                flush(
                    &mut buffer,
                    &mut pending_time,
                    &mut messages,
                    &mut total_chars,
                    Some(line.to_string()),
                );
            }
            continue;
        }
        buffer.push(line.to_string());
    }
    flush(
        &mut buffer,
        &mut pending_time,
        &mut messages,
        &mut total_chars,
        None,
    );
    messages
}

fn message_json(m: &DmMessage) -> Value {
    match &m.time {
        Some(t) => json!({ "text": m.text, "time": t }),
        None => json!({ "text": m.text, "time": Value::Null }),
    }
}

// ---------------------------------------------------------------------------
// Browser-driving machinery
// ---------------------------------------------------------------------------

async fn snap(bot_id: &str) -> Result<Value, ToolError> {
    manager()
        .call("snapshot", json!({ "bot_id": bot_id }))
        .await
}

async fn open_url(bot_id: &str, url: &str) -> Result<Value, ToolError> {
    check_permission("visit")?;
    manager()
        .call("open", json!({ "url": url, "bot_id": bot_id }))
        .await
}

/// Resolve the target conversation for read/send: an explicit id
/// wins; otherwise a participant name/handle is matched against
/// the inbox list (label contains it, case-insensitive). A miss is
/// a NotFound carrying the visible labels as suggestions.
async fn resolve_conversation(bot_id: &str, args: &Value) -> Result<String, ToolError> {
    if let Some(raw) = args.get("conversation_id").and_then(Value::as_str) {
        if !raw.trim().is_empty() {
            return validate_conversation_id(raw);
        }
    }
    let participant = args
        .get("participant")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ToolError::InvalidArgs(
                "give either 'conversation_id' or 'participant'".to_string(),
            )
        })?;
    let snapshot = open_url(bot_id, MESSAGES_URL).await?;
    if let Some(wall) = wall_payload(&snapshot) {
        return Err(ToolError::Other(
            wall["guidance"].as_str().unwrap_or("X is not reachable").to_string(),
        ));
    }
    if classify_snapshot(&snapshot) == XPageState::Unknown {
        return Err(unknown_page_error(&snapshot));
    }
    let conversations = parse_conversations(&snapshot);
    let needle = participant.to_ascii_lowercase();
    if let Some(hit) = conversations
        .iter()
        .find(|c| c.label.to_ascii_lowercase().contains(&needle))
    {
        return Ok(hit.conversation_id.clone());
    }
    let suggestions: Vec<&str> = conversations.iter().take(10).map(|c| c.label.as_str()).collect();
    Err(ToolError::NotFound(format!(
        "no X conversation matching participant '{participant}'. Visible conversations: {}",
        if suggestions.is_empty() {
            "(none visible)".to_string()
        } else {
            suggestions.join(", ")
        }
    )))
}

/// Open one conversation and return its snapshot, mapping walls to
/// status payloads and unknown pages to honest errors.
async fn open_conversation(bot_id: &str, conversation_id: &str) -> Result<Result<Value, Value>, ToolError> {
    let url = format!("{MESSAGES_URL}/{conversation_id}");
    let snapshot = open_url(bot_id, &url).await?;
    if let Some(wall) = wall_payload(&snapshot) {
        return Ok(Err(wall));
    }
    if classify_snapshot(&snapshot) == XPageState::Unknown {
        return Err(unknown_page_error(&snapshot));
    }
    Ok(Ok(snapshot))
}

/// The compose box: a textbox/contenteditable whose label mentions
/// "message"; fallback is the first textbox on the page.
fn compose_ref(snapshot: &Value) -> Option<String> {
    let is_box = |el: &Value| {
        let tag = el.get("tag").and_then(Value::as_str).unwrap_or("");
        let role = el.get("role").and_then(Value::as_str).unwrap_or("");
        role.eq_ignore_ascii_case("textbox")
            || tag == "textarea"
            || tag == "input"
            || el.get("contenteditable").is_some()
    };
    for el in elements_of(snapshot) {
        if is_box(el) && element_label(el).to_ascii_lowercase().contains("message") {
            if let Some(r) = el.get("ref").and_then(Value::as_str) {
                return Some(r.to_string());
            }
        }
    }
    for el in elements_of(snapshot) {
        if is_box(el) {
            if let Some(r) = el.get("ref").and_then(Value::as_str) {
                return Some(r.to_string());
            }
        }
    }
    None
}

async fn with_timeout<F, T>(fut: F) -> Result<T, ToolError>
where
    F: std::future::Future<Output = Result<T, ToolError>>,
{
    match tokio::time::timeout(Duration::from_secs(FLOW_TIMEOUT_SECS), fut).await {
        Ok(result) => result,
        Err(_) => Err(ToolError::Timeout(FLOW_TIMEOUT_SECS)),
    }
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

pub struct XDmConversations;

#[async_trait]
impl Tool for XDmConversations {
    fn name(&self) -> &str {
        "x_dm_conversations"
    }
    fn description(&self) -> &str {
        "List this bot's X (Twitter) DM conversations by opening x.com/messages in THIS bot's \
         own browser (its persistent profile carries its X sign-in — there is no X API). \
         Returns conversation ids + labels, newest page order. If the bot is not signed in, \
         the result status is 'not_logged_in': the owner must sign in once in the bot's live \
         browser view — never ask for the X password in chat. If status is 'challenge', X \
         wants an identity check: park with browser_request_help and let the owner clear it."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[(
                "limit",
                "integer",
                "Max conversations to return (default 20, cap 50)",
            )],
            &[],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        with_timeout(async {
            let bot_id = resolve_bot_id(&Value::Null)?;
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| (n as usize).clamp(1, MAX_LIMIT))
                .unwrap_or(DEFAULT_LIMIT);
            let snapshot = open_url(&bot_id, MESSAGES_URL).await?;
            if let Some(mut wall) = wall_payload(&snapshot) {
                wall["conversations"] = json!([]);
                return Ok(wall);
            }
            if classify_snapshot(&snapshot) == XPageState::Unknown {
                return Err(unknown_page_error(&snapshot));
            }
            let conversations = parse_conversations(&snapshot);
            let total = conversations.len();
            let listed: Vec<Value> = conversations
                .iter()
                .take(limit)
                .map(conversation_json)
                .collect();
            Ok(json!({
                "status": "ready",
                "conversations": listed,
                "count": listed.len(),
                "total_visible": total,
            }))
        })
        .await
    }
}

pub struct XDmRead;

#[async_trait]
impl Tool for XDmRead {
    fn name(&self) -> &str {
        "x_dm_read"
    }
    fn description(&self) -> &str {
        "Read the visible messages of one of this bot's X (Twitter) DM conversations, in the \
         bot's own browser. Give conversation_id (from x_dm_conversations, like '123-456') or \
         participant (a name/handle matched against the inbox list). Messages carry text and, \
         when the page shows one, the time separator — never a guessed sender. Statuses \
         'not_logged_in' / 'challenge' mean the owner must act in the bot's live browser view \
         first (never ask for the X password in chat)."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "conversation_id",
                    "string",
                    "Conversation id from x_dm_conversations ('123-456' or a single number)",
                ),
                (
                    "participant",
                    "string",
                    "Name or handle to resolve against the inbox conversation list",
                ),
            ],
            &[],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        with_timeout(async {
            let bot_id = resolve_bot_id(&Value::Null)?;
            let conversation_id = resolve_conversation(&bot_id, &args).await?;
            let snapshot = match open_conversation(&bot_id, &conversation_id).await? {
                Ok(s) => s,
                Err(wall) => return Ok(wall),
            };
            let messages = parse_thread(&snapshot);
            Ok(json!({
                "status": "ready",
                "conversation_id": conversation_id,
                "messages": messages.iter().map(message_json).collect::<Vec<_>>(),
                "count": messages.len(),
            }))
        })
        .await
    }
}

pub struct XDmSend;

#[async_trait]
impl Tool for XDmSend {
    fn name(&self) -> &str {
        "x_dm_send"
    }
    fn description(&self) -> &str {
        "Send one X (Twitter) DM from THIS bot's own X account, through its own browser. Give \
         conversation_id (from x_dm_conversations) or participant, plus the text. The result's \
         'confirmed' is honest: true only when the sent text is seen in the conversation after \
         sending; false means it could not be verified — report that, do not claim success. \
         Statuses 'not_logged_in' / 'challenge' mean the owner must act in the bot's live \
         browser view first (never ask for the X password in chat)."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "conversation_id",
                    "string",
                    "Conversation id from x_dm_conversations ('123-456' or a single number)",
                ),
                (
                    "participant",
                    "string",
                    "Name or handle to resolve against the inbox conversation list",
                ),
                ("text", "string", "The DM text to send (non-empty, max 10000 chars)"),
            ],
            &["text"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        with_timeout(async {
            let text = req_str(&args, "text")?;
            if text.trim().is_empty() {
                return Err(ToolError::InvalidArgs("text must not be empty".to_string()));
            }
            if text.chars().count() > MAX_TEXT_CHARS {
                return Err(ToolError::InvalidArgs(format!(
                    "text is too long (max {MAX_TEXT_CHARS} chars)"
                )));
            }
            let bot_id = resolve_bot_id(&Value::Null)?;
            let conversation_id = resolve_conversation(&bot_id, &args).await?;
            let snapshot = match open_conversation(&bot_id, &conversation_id).await? {
                Ok(s) => s,
                Err(wall) => return Ok(wall),
            };
            let input_ref = compose_ref(&snapshot).ok_or_else(|| {
                ToolError::Other(
                    "could not find the DM compose box on the conversation page — \
                     take a browser_snapshot to inspect it"
                        .to_string(),
                )
            })?;
            let mut current = manager()
                .call(
                    "type",
                    json!({ "ref": input_ref, "text": text, "submit": false, "bot_id": bot_id }),
                )
                .await?;
            // Prefer the explicit Send button; Enter is the fallback.
            match find_ref(&current, &["send"]) {
                Some(send_ref) => {
                    current = manager()
                        .call("click", json!({ "ref": send_ref, "bot_id": bot_id }))
                        .await?;
                }
                None => {
                    current = manager()
                        .call(
                            "type",
                            json!({ "ref": input_ref, "text": text, "submit": true, "bot_id": bot_id }),
                        )
                        .await?;
                }
            }
            // Verify honestly: re-snapshot and look for the sent
            // text in the fresh page text. A long text is probed by
            // its first 200 chars (page text can be truncated).
            let fresh = snap(&bot_id).await.unwrap_or(current);
            let page_text = snapshot_text(&fresh);
            let probe: String = text.chars().take(200).collect();
            let confirmed = !probe.is_empty() && page_text.contains(&probe);
            let mut out = json!({
                "status": "sent",
                "conversation_id": conversation_id,
                "confirmed": confirmed,
            });
            if !confirmed {
                out["note"] = json!(
                    "the send actions completed but the message text was not seen in the \
                     conversation afterwards — delivery is NOT confirmed; tell the owner \
                     it may not have been sent"
                );
            }
            Ok(out)
        })
        .await
    }
}

#[cfg(test)]
#[path = "x_dm_tests.rs"]
mod x_dm_tests;
