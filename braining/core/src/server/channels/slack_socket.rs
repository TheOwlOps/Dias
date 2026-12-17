//! Slack Socket Mode adapter (BBP P4): an IN-CORE
//! [`ChannelAdapter`] over a slack-morphism Socket Mode client,
//! added beside — never instead of — the legacy REST path in
//! [`super::slack`].
//!
//! ## Dual-stack shape (Amendment A)
//!
//! The legacy Slack path is untouched: `slack.rs` keeps its
//! 0-line diff, its `chat.postMessage` send and its honest 501
//! poll (`slack::poll_ingress_hint`). This adapter is registered
//! in registry v2 under `"slack"` (see `server::defaults`), which
//! makes it:
//!
//! - the PREFERRED SEND path: the runner's `send_reply` consults
//!   registry v2 first and falls back to `slack::send_text`
//!   whenever this adapter is absent, fails, or reports
//!   `unsupported` — so every `act` failure below is an honest
//!   `Failed`/`Unsupported`, never a swallowed success;
//! - the PREFERRED INGRESS path: the runner spawns `subscribe`
//!   (Socket Mode) and, while the subscription is live, uses its
//!   events for that cycle. When `subscribe` has exited — the
//!   designed case is the missing-token fast-fail below — the
//!   runner falls through to the legacy poll path UNCHANGED,
//!   which answers 501 and disables the channel quietly, exactly
//!   as it did before this adapter existed.
//!
//! ## Two tokens (setup)
//!
//! Slack Socket Mode needs TWO tokens, both stored in the SAME
//! `StoredChannel` file the legacy registry reads
//! (`$DIAS_HOME/channels/slack.json`):
//!
//! - the Bot User OAuth Token (`xoxb-...`) — the file's existing
//!   `token` field, landed there by the existing paste-connect
//!   flow; used for `auth.test` and every Web API call;
//! - the app-level token (`xapp-...`) — `secrets["app_token"]`,
//!   persisted additively by the connect route when the connect
//!   body carries an optional `app_token` field; used ONLY to
//!   open the Socket Mode connection
//!   (`apps.connections.open`).
//!
//! Both tokens are re-read from the stored file AT CALL TIME via
//! [`load_stored_channel_from`] — never cached in the adapter,
//! never logged, never formatted into error strings
//! (`StoredChannel`'s `Debug` already redacts `secrets`, and this
//! module never prints token values). The only identity the
//! adapter caches is the bot's own user/bot id (ids, not
//! credentials — the Discord gateway adapter caches its self id
//! the same way), used to pre-filter the bot's own messages.
//!
//! The login flow's instruction step (manifest below) is, in
//! full: create a Slack app (the one-click angle is Slack's
//! app-manifest URL scheme — create-from-manifest pre-fills the
//! scopes + Socket Mode), enable **Socket Mode**, generate the
//! app-level token **with the `connections:write` scope** (without
//! that exact scope `apps.connections.open` is refused — this is
//! the classic two-token gotcha), install the app to the
//! workspace, then paste BOTH tokens (bot token `xoxb-`, app
//! token `xapp-`). Login v1 is token paste only; there is no
//! OAuth install flow.
//!
//! ## Thread addressing
//!
//! A Slack thread reply carries `thread_ts` = its parent message's
//! `ts`. The BBP seam drops `thread_id` in
//! `ChannelMessage::to_inbound` (the chat id is
//! `address.conversation_id`) and replies return through
//! `send_reply(chat_id)` → `act(address{conversation_id: chat_id})`,
//! so a threaded conversation is addressed by the opaque composite
//! `"<channel_id>:<thread_ts>"` as its `conversation_id` (Slack ids
//! are alphanumeric, `:` can never appear inside one, and
//! `ChannelAddress::parse_routing_string` explicitly blesses `:`
//! inside conversation ids). `address.thread_id` ALSO carries the
//! `thread_ts` for model-level consumers. In `act`, a composite
//! conversation id is split back into `(channel, thread_ts)` and
//! the `thread_ts` goes to `chat.postMessage`, so a reply lands in
//! the thread it answered. Top-level messages keep the bare
//! channel id. (This differs from Discord on purpose: a Discord
//! thread id IS a channel id and is directly addressable; a Slack
//! thread is only addressable as channel + `thread_ts`.)
//!
//! ## Envelope ack discipline
//!
//! Socket Mode requires acking every envelope; a missed ack makes
//! Slack redeliver. In slack-morphism 2.31.1 the ack for an
//! Events API envelope is built by
//! `SlackSocketModeClientsManagerListener::on_message` ONLY AFTER
//! the `push_events_callback` future resolves: `Ok(_)` → the bare
//! ack frame is serialized and written to the socket; `Err(_)` →
//! the (default) error handler answers a non-success status and
//! NO ack is sent. Our callback therefore awaits
//! `EventSink::push` for every envelope it produces BEFORE
//! returning `Ok(())` — an event is always in the sink before its
//! envelope is acked — and returns `Err` when a push fails, so
//! Slack redelivers instead of losing the event. Message ids are
//! the Slack `ts` (stable across redelivery), so the runner's
//! seen-id claim dedupes any redelivery that does happen.
//!
//! ## v1 scope
//!
//! `message` events from channels the bot is in (public +
//! private), groups and DMs; subtypes plain / `file_share` /
//! `me_message` / `thread_broadcast` / `bot_message` (other bots),
//! plus `message_changed` → `message.edited` and
//! `message_deleted` → `message.deleted` envelopes (the runner's
//! drain keeps `message.created` only today; the envelopes are
//! emitted for model-level consumers), and reaction add/remove
//! envelopes. `app_mention` is deliberately NOT ingested: it
//! duplicates the `message` event with the same `ts` — mention-
//! ness is derived from `<@BOTID>` markup in the message text,
//! which the text converter carves into `Mention` segments.
//! Typing is `Unsupported` (the capability table declares Slack
//! exposes no bot typing API). `history.list` IS implemented
//! (P7) via `conversations.history`, and the manifest lists it.
//! The capability table's backfill cell nevertheless STAYS
//! `Degraded`: the call is scope-gated (it needs the
//! `channels:history` / `groups:history` scopes, which a given
//! install may not have granted) and the mapping is
//! degraded-fidelity (history payloads carry no user profiles,
//! so display names are best-effort and file segments keep their
//! private URLs unresolved) — `Degraded` remains the honest cell
//! for an implemented-but-partial backfill.
//!
//! ## Panic discipline
//!
//! No `unwrap`/`expect`/`panic` on network or payload data in
//! this module: malformed events are logged-and-skipped, failed
//! file downloads degrade the segment (never the message), and
//! every transport failure collapses to a generic error string
//! that never contains a token.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use base64::Engine;
use serde_json::{json, Value};
use slack_morphism::{
    hyper_tokio::connector::SlackClientHyperHttpsConnector,
    listener::SlackClientEventsListenerEnvironment,
    prelude::{
        SlackEventCallbackBody, SlackMessageEvent, SlackMessageEventType,
        SlackPushEventCallback, SlackReactionAddedEvent, SlackReactionRemovedEvent,
    },
    SlackApiToken, SlackApiTokenValue, SlackClient, SlackClientSocketModeConfig,
    SlackClientSocketModeListener, SlackFile,
    SlackMessageContent as SlackMsgContent, SlackSocketModeListenerCallbacks,
};

use crate::server::state::{now_iso, ChannelError};

use super::{
    load_stored_channel_from,
    model::{
        builtin_capabilities, ActionResponse, Actor, ChannelAction, ChannelAddress,
        ChannelManifest, ChannelMessage, ChannelWorld, ConversationKind, EventEnvelope,
        EventKind, LoginFlow, ManifestKind, ManifestRuntime, ManifestTransport, MediaRef,
        MediaSource, MessageContent, MessageSegment,
    },
    slack, StoredChannel,
};
use crate::server::channels::adapter::{AccountInfo, ChannelAdapter, EventSink};

/// The stored-secret key holding the app-level token (`xapp-...`).
pub const APP_TOKEN_SECRET_KEY: &str = "app_token";

/// Max bytes for one downloaded Slack file — the same 8 MB cap
/// Discord's attachment download enforces
/// (`discord::download_attachment`).
const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;

const HTTP_TIMEOUT: Duration = Duration::from_secs(15);

// ---------------------------------------------------------------------------
// Manifest
// ---------------------------------------------------------------------------

/// The builtin manifest for the Slack Socket Mode adapter (§8),
/// capabilities from the §5.2 table via [`builtin_capabilities`] —
/// the table is the contract; a drift-guard test pins the two
/// equal.
///
/// Login flow: two-token paste (design §6.2), preceded by an
/// external step (creating the Slack app + enabling Socket Mode
/// cannot be done from inside Dias) and followed by a
/// display-and-wait step (the core verifies `auth.test` and opens
/// the socket). `label_i18n` reuses `loginFlow.tokenTitle`, the
/// same token-flow key Telegram's and Discord's manifests use.
pub fn slack_manifest() -> ChannelManifest {
    ChannelManifest {
        manifest_version: 1,
        id: "slack".to_string(),
        display_name: "Slack".to_string(),
        kind: ManifestKind::Builtin,
        version: env!("CARGO_PKG_VERSION").to_string(),
        protocol_versions: vec![1],
        // An official Slack app installed to a workspace (Web API
        // + Socket Mode), not a personal-account route.
        world: ChannelWorld::Business,
        unofficial: false,
        runtime: ManifestRuntime {
            kind: "in-core".to_string(),
            asset: None,
            entry: None,
        },
        transport: ManifestTransport {
            transport_type: "in-core".to_string(),
            bind: None,
            default_port: None,
        },
        state_dir: "channels".to_string(),
        config_schema: json!({ "type": "object", "properties": {} }),
        secrets: Vec::new(),
        capabilities: builtin_capabilities("slack")
            .expect("slack has a builtin capability table"),
        login_flows: vec![LoginFlow {
            id: "token".to_string(),
            label_i18n: "loginFlow.tokenTitle".to_string(),
            steps: vec![
                // Create the app (app-manifest one-click), enable
                // Socket Mode, generate the app-level token WITH
                // the `connections:write` scope, install to the
                // workspace — see the module docs for the full
                // instruction text.
                "external_instructions:create-app".to_string(),
                "user_input:bot_token".to_string(),
                "user_input:app_token".to_string(),
                "display_and_wait:verify-and-socket".to_string(),
            ],
        }],
        // Exactly the actions `act` implements (typing is answered
        // `unsupported` by the catch-all arm and is therefore not
        // listed, Telegram/Discord precedent).
        actions: [
            "message.send",
            "message.edit",
            "message.delete",
            "message.react",
            "message.unreact",
            "user.get",
            "account.status",
            "history.list",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
        // Exactly the event kinds the socket callback emits.
        events: [
            "message.created",
            "message.edited",
            "message.deleted",
            "reaction.added",
            "reaction.removed",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
        pacing: None,
    }
}

// ---------------------------------------------------------------------------
// Addressing + timestamps (pure)
// ---------------------------------------------------------------------------

/// Split a conversation id that may be the composite thread form
/// `"<channel>:<thread_ts>"` (see the module docs) into the bare
/// channel id and the optional thread ts. Slack channel ids and
/// ts values never contain `:`, so the first `:` is the split.
pub fn split_thread_composite(conversation_id: &str) -> (String, Option<String>) {
    match conversation_id.split_once(':') {
        Some((channel, thread_ts)) if !channel.is_empty() && !thread_ts.is_empty() => {
            (channel.to_string(), Some(thread_ts.to_string()))
        }
        _ => (conversation_id.to_string(), None),
    }
}

/// Build the address for one Slack conversation. `thread_ts` =
/// the message's parent ts when the message is a thread reply
/// (a `thread_ts` different from the message's own `ts`); the
/// composite conversation id is minted then (module docs).
fn slack_address(
    account_id: &str,
    channel_id: &str,
    channel_type: Option<&str>,
    own_ts: &str,
    thread_ts: Option<&str>,
) -> ChannelAddress {
    if let Some(parent) = thread_ts.filter(|t| !t.is_empty() && *t != own_ts) {
        let mut addr = ChannelAddress::new(
            "slack",
            account_id,
            format!("{channel_id}:{parent}"),
            ConversationKind::Thread,
        );
        addr.thread_id = Some(parent.to_string());
        return addr;
    }
    let kind = match channel_type {
        Some("im") => ConversationKind::Direct,
        Some("mpim") => ConversationKind::Group,
        Some("channel") | Some("group") => ConversationKind::Channel,
        // Fall back to the id prefix (C public channel, G private
        // channel / mpim, D direct message).
        _ => match channel_id.chars().next() {
            Some('D') => ConversationKind::Direct,
            Some('G') => ConversationKind::Group,
            _ => ConversationKind::Channel,
        },
    };
    ChannelAddress::new("slack", account_id, channel_id, kind)
}

/// Convert a Slack `ts` (`"1700000000.000100"`) to RFC 3339 UTC.
/// Unparseable input yields an empty string (callers substitute
/// `now_iso()`, the model layer's convention).
pub fn slack_ts_to_rfc3339(ts: &str) -> String {
    let (secs, frac) = ts.split_once('.').unwrap_or((ts, ""));
    let Ok(secs) = secs.trim().parse::<i64>() else {
        return String::new();
    };
    // Fractional digits are microseconds in a Slack ts; pad/truncate
    // to nanoseconds.
    let mut nanos: u32 = 0;
    let mut scale: u32 = 100_000_000;
    for ch in frac.chars() {
        let Some(d) = ch.to_digit(10) else { break };
        nanos += d * scale;
        scale /= 10;
        if scale == 0 {
            break;
        }
    }
    chrono::DateTime::from_timestamp(secs, nanos)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Text conversion (pure)
// ---------------------------------------------------------------------------

/// Undo Slack's HTML escaping in message text (`&amp;` `&lt;`
/// `&gt;`). `&amp;` is replaced LAST so an escaped `&amp;lt;`
/// correctly stays the literal text `&lt;`.
fn unescape_slack_text(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// Escape plain text for Slack mrkdwn: Slack requires `&`, `<`
/// and `>` escaped in message text. `&` first, so the escapes
/// themselves are not double-escaped.
pub fn escape_slack_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Carve Slack mrkdwn markup out of message text into segments:
/// `<@U...>` / `<@U...|label>` becomes a `Mention` (mention-ness
/// is how the bot notices it was addressed — there is no separate
/// app_mention ingestion), `<url|label>` / `<url>` becomes a
/// `Link`, everything else — including channel markup `<#C...>`
/// and broadcast markup `<!here>`, which the model's segments
/// cannot represent — stays literal `Text` (Discord precedent:
/// only user mentions are carved).
pub fn mrkdwn_to_segments(text: &str) -> Vec<MessageSegment> {
    let mut segments: Vec<MessageSegment> = Vec::new();
    let mut rest = text;
    let push_text = |segments: &mut Vec<MessageSegment>, chunk: &str| {
        if chunk.is_empty() {
            return;
        }
        let chunk = unescape_slack_text(chunk);
        match segments.last_mut() {
            Some(MessageSegment::Text { text }) => text.push_str(&chunk),
            _ => segments.push(MessageSegment::Text { text: chunk }),
        }
    };
    while let Some(start) = rest.find('<') {
        let Some(end_rel) = rest[start..].find('>') else {
            break;
        };
        let end = start + end_rel;
        let token = &rest[start + 1..end];
        let (head, label) = match token.split_once('|') {
            Some((h, l)) => (h, Some(l)),
            None => (token, None),
        };
        if let Some(user_id) = head.strip_prefix('@') {
            if !user_id.is_empty()
                && user_id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                push_text(&mut segments, &rest[..start]);
                segments.push(MessageSegment::Mention {
                    user_id: user_id.to_string(),
                    display_name: label.map(unescape_slack_text),
                });
                rest = &rest[end + 1..];
                continue;
            }
        }
        if head.starts_with("http://") || head.starts_with("https://") || head.starts_with("mailto:")
        {
            push_text(&mut segments, &rest[..start]);
            segments.push(MessageSegment::Link {
                url: head.to_string(),
                title: label.map(unescape_slack_text),
                media: None,
            });
            rest = &rest[end + 1..];
            continue;
        }
        // Not carveable markup: emit up to and including the `<`
        // as text and keep scanning after it.
        push_text(&mut segments, &rest[..start + 1]);
        rest = &rest[start + 1..];
    }
    push_text(&mut segments, rest);
    segments
}

// ---------------------------------------------------------------------------
// Inbound mapping (pure): slack-morphism events -> envelopes
// ---------------------------------------------------------------------------

/// Inputs the pure inbound mapper needs beyond the event itself:
/// the bot's own ids for the echo pre-filter (`None` disables a
/// filter — the ids are learned from `auth.test`).
#[derive(Clone, Default)]
pub struct MappingCtx {
    pub self_user_id: Option<String>,
    pub self_bot_id: Option<String>,
    pub account_id: String,
}

impl MappingCtx {
    pub fn new(self_user_id: Option<String>, self_bot_id: Option<String>) -> Self {
        Self {
            self_user_id,
            self_bot_id,
            account_id: "default".to_string(),
        }
    }

    fn is_self_user(&self, user: Option<&str>) -> bool {
        match (&self.self_user_id, user) {
            (Some(me), Some(u)) => me == u,
            _ => false,
        }
    }

    fn is_self_bot(&self, bot: Option<&str>) -> bool {
        match (&self.self_bot_id, bot) {
            (Some(me), Some(b)) => me == b,
            _ => false,
        }
    }
}

fn actor_for(user: Option<&str>, bot_id: Option<&str>, display: Option<String>) -> Actor {
    Actor {
        platform_user_id: user
            .map(|s| s.to_string())
            .or_else(|| bot_id.map(|s| s.to_string()))
            .unwrap_or_default(),
        display_name: display,
        avatar_url: None,
        // Slack carries `bot_id` on an event's sender ONLY when a
        // bot/app posted the message (plain human messages have a
        // `user` and no `bot_id`; `bot_message` subtype events always
        // carry one). Its presence is therefore the platform's
        // is-bot signal: wire it into `Actor.is_bot` so
        // `ChannelMessage::to_inbound` projects
        // `InboundMessage.sender_is_bot` and admission classifies
        // third-party Slack bots as bot senders (auth-tighten,
        // closing the IDEA 2 F3 Slack residual). The bot's OWN
        // messages never reach here — the self-echo pre-filter
        // (own user id / own bot id) drops them first — so a
        // surviving `bot_id` is always a third-party bot.
        is_bot: bot_id.is_some(),
    }
}

/// Segments for one message's text + attached files. File sources
/// start as `Url` (the `url_private`); [`resolve_files`] swaps in
/// downloaded bytes where it can. Image mime types map to
/// `Image`, video to `Video`, audio to `Voice` (the table's
/// `Degraded` for voice), everything else to `File`.
fn segments_for(text: Option<&str>, files: Option<&Vec<SlackFile>>) -> Vec<MessageSegment> {
    let mut segments = match text {
        Some(t) if !t.is_empty() => mrkdwn_to_segments(t),
        _ => Vec::new(),
    };
    if let Some(files) = files {
        for file in files {
            let Some(url) = file.url_private.as_ref().map(|u| u.to_string()) else {
                continue;
            };
            let media = MediaRef {
                name: file
                    .name
                    .clone()
                    .or_else(|| file.title.clone()),
                mime: file.mimetype.as_ref().map(|m| m.0.clone()),
                size: None,
                sha256: None,
                source: MediaSource::Url { url },
            };
            let mime = media.mime.as_deref().unwrap_or("");
            if mime.starts_with("image/") {
                segments.push(MessageSegment::Image {
                    media,
                    caption: None,
                });
            } else if mime.starts_with("video/") {
                segments.push(MessageSegment::Video {
                    media,
                    duration_ms: None,
                    thumb: None,
                });
            } else if mime.starts_with("audio/") {
                segments.push(MessageSegment::Voice {
                    media,
                    duration_ms: None,
                });
            } else {
                segments.push(MessageSegment::File { media });
            }
        }
    }
    segments
}

fn envelope_for(
    kind: EventKind,
    event_id: String,
    ctx: &MappingCtx,
    message: ChannelMessage,
) -> EventEnvelope {
    let mut envelope = EventEnvelope::new(
        event_id,
        if message.ts.is_empty() {
            now_iso()
        } else {
            message.ts.clone()
        },
        "slack",
        ctx.account_id.clone(),
        kind,
    );
    envelope.address = Some(message.address.clone());
    envelope.actor = Some(message.author.clone());
    envelope.message = Some(message);
    envelope
}

/// Map one `message` event. Returns no envelopes for events the
/// runner must never see: the bot's OWN messages (user id match,
/// or `bot_message` with our bot id), non-message subtypes
/// (joins/leaves/topic changes/...), and content-less messages.
pub fn envelopes_from_message_event(
    msg: &SlackMessageEvent,
    ctx: &MappingCtx,
) -> Vec<EventEnvelope> {
    match &msg.subtype {
        Some(SlackMessageEventType::MessageChanged) => {
            return envelope_from_message_changed(msg, ctx)
                .into_iter()
                .collect();
        }
        Some(SlackMessageEventType::MessageDeleted) => {
            return envelope_from_message_deleted(msg, ctx)
                .into_iter()
                .collect();
        }
        // Message-bearing subtypes.
        None
        | Some(SlackMessageEventType::FileShare)
        | Some(SlackMessageEventType::MeMessage)
        | Some(SlackMessageEventType::ThreadBroadcast)
        | Some(SlackMessageEventType::BotMessage) => {}
        // Everything else (channel_join, channel_topic, pinned
        // items, huddles, ...) carries no user message for us.
        Some(_) => return Vec::new(),
    }

    // Echo pre-filter: never ingest our own sends.
    let sender_user = msg.sender.user.as_ref().map(|u| u.0.as_str());
    let sender_bot = msg.sender.bot_id.as_ref().map(|b| b.0.as_str());
    if ctx.is_self_user(sender_user) || ctx.is_self_bot(sender_bot) {
        return Vec::new();
    }

    let Some(channel_id) = msg.origin.channel.as_ref().map(|c| c.0.clone()) else {
        return Vec::new();
    };
    let ts_raw = msg.origin.ts.0.clone();
    let content: Option<&SlackMsgContent> = msg.content.as_ref();
    let segments = segments_for(
        content.and_then(|c| c.text.as_deref()),
        content.and_then(|c| c.files.as_ref()),
    );
    if segments.is_empty() {
        return Vec::new();
    }
    let thread_ts = msg.origin.thread_ts.as_ref().map(|t| t.0.as_str());
    let address = slack_address(
        &ctx.account_id,
        &channel_id,
        msg.origin.channel_type.as_ref().map(|t| t.0.as_str()),
        &ts_raw,
        thread_ts,
    );
    let is_thread_reply = address.thread_id.is_some();
    let display = msg
        .sender
        .user_profile
        .as_ref()
        .and_then(|p| {
            p.display_name
                .clone()
                .filter(|s| !s.is_empty())
                .or_else(|| p.real_name.clone())
        })
        .or_else(|| msg.sender.username.clone());
    let message = ChannelMessage {
        message_id: ts_raw.clone(),
        address,
        author: actor_for(sender_user, sender_bot, display),
        content: MessageContent(segments),
        ts: slack_ts_to_rfc3339(&ts_raw),
        edited_ts: None,
        // A thread reply's parent IS the message it answers
        // (thread-as-reply, the table's Degraded reply cell).
        reply_to: if is_thread_reply {
            thread_ts.map(|t| t.to_string())
        } else {
            None
        },
        raw: None,
    };
    vec![envelope_for(
        EventKind::MessageCreated,
        format!("slack:{ts_raw}"),
        ctx,
        message,
    )]
}

/// `message_changed`: the new message payload rides in
/// `event.message`; its `ts` is the ORIGINAL message ts (stable
/// id), the edit time rides in `edited.ts`.
fn envelope_from_message_changed(
    msg: &SlackMessageEvent,
    ctx: &MappingCtx,
) -> Option<EventEnvelope> {
    let edited = msg.message.as_ref()?;
    let sender_user = edited.sender.user.as_ref().map(|u| u.0.as_str());
    let sender_bot = edited.sender.bot_id.as_ref().map(|b| b.0.as_str());
    if ctx.is_self_user(sender_user) || ctx.is_self_bot(sender_bot) {
        return None;
    }
    let channel_id = msg.origin.channel.as_ref().map(|c| c.0.clone())?;
    let ts_raw = edited.ts.0.clone();
    let content: Option<&SlackMsgContent> = edited.content.as_ref();
    let segments = segments_for(
        content.and_then(|c| c.text.as_deref()),
        content.and_then(|c| c.files.as_ref()),
    );
    if segments.is_empty() {
        return None;
    }
    let address = slack_address(
        &ctx.account_id,
        &channel_id,
        msg.origin.channel_type.as_ref().map(|t| t.0.as_str()),
        &ts_raw,
        msg.origin.thread_ts.as_ref().map(|t| t.0.as_str()),
    );
    let display = edited
        .sender
        .user_profile
        .as_ref()
        .and_then(|p| p.display_name.clone().or_else(|| p.real_name.clone()))
        .or_else(|| edited.sender.username.clone());
    let message = ChannelMessage {
        message_id: ts_raw.clone(),
        address,
        author: actor_for(sender_user, sender_bot, display),
        content: MessageContent(segments),
        ts: slack_ts_to_rfc3339(&ts_raw),
        edited_ts: edited
            .edited
            .as_ref()
            .map(|e| slack_ts_to_rfc3339(&e.ts.0))
            .filter(|s| !s.is_empty()),
        reply_to: None,
        raw: None,
    };
    Some(envelope_for(
        EventKind::MessageEdited,
        format!("slack:{ts_raw}:edited"),
        ctx,
        message,
    ))
}

/// `message_deleted`: a tombstone (Discord/Zalo precedent) — an
/// empty-content message carrying the deleted ts and address, the
/// id mirrored in `envelope.data`.
fn envelope_from_message_deleted(
    msg: &SlackMessageEvent,
    ctx: &MappingCtx,
) -> Option<EventEnvelope> {
    let deleted_ts = msg.deleted_ts.as_ref().map(|t| t.0.clone())?;
    let channel_id = msg.origin.channel.as_ref().map(|c| c.0.clone())?;
    let address = slack_address(
        &ctx.account_id,
        &channel_id,
        msg.origin.channel_type.as_ref().map(|t| t.0.as_str()),
        &deleted_ts,
        msg.origin.thread_ts.as_ref().map(|t| t.0.as_str()),
    );
    let message = ChannelMessage {
        message_id: deleted_ts.clone(),
        address,
        author: actor_for(None, None, None),
        content: MessageContent(Vec::new()),
        ts: slack_ts_to_rfc3339(&msg.origin.ts.0),
        edited_ts: None,
        reply_to: None,
        raw: None,
    };
    let mut envelope = envelope_for(
        EventKind::MessageDeleted,
        format!("slack:{deleted_ts}:deleted"),
        ctx,
        message,
    );
    envelope.data = json!({ "message_id": deleted_ts });
    Some(envelope)
}

/// Reaction add/remove on a message → tombstone envelope with the
/// emoji (Slack's reaction NAME, e.g. `thumbsup`) and the target
/// message id in `data`. Reactions by the bot itself are skipped.
fn envelope_from_reaction(
    user: &str,
    reaction_name: &str,
    item_channel: Option<&str>,
    item_ts: &str,
    item_thread_ts: Option<&str>,
    added: bool,
    ctx: &MappingCtx,
) -> Option<EventEnvelope> {
    if ctx.is_self_user(Some(user)) {
        return None;
    }
    let channel_id = item_channel?;
    let address = slack_address(
        &ctx.account_id,
        channel_id,
        None,
        item_ts,
        item_thread_ts,
    );
    let actor = Actor {
        platform_user_id: user.to_string(),
        display_name: None,
        avatar_url: None,
        is_bot: false,
    };
    let message = ChannelMessage {
        message_id: item_ts.to_string(),
        address: address.clone(),
        author: actor.clone(),
        content: MessageContent(Vec::new()),
        ts: now_iso(),
        edited_ts: None,
        reply_to: None,
        raw: None,
    };
    let kind = if added {
        EventKind::ReactionAdded
    } else {
        EventKind::ReactionRemoved
    };
    let mut envelope = envelope_for(
        kind,
        format!(
            "slack:{item_ts}:reaction:{reaction_name}:{user}:{}",
            if added { "added" } else { "removed" }
        ),
        ctx,
        message,
    );
    envelope.actor = Some(actor);
    envelope.data = json!({ "emoji": reaction_name, "message_id": item_ts });
    Some(envelope)
}

/// The mapping entry point for one Socket Mode push-events
/// payload. Only `message` and reaction bodies produce envelopes;
/// `app_mention` is explicitly dropped (it duplicates the
/// `message` event, same ts — see the module docs) and every
/// other body kind is not v1 surface.
pub fn envelopes_from_push_event(
    ev: &SlackPushEventCallback,
    ctx: &MappingCtx,
) -> Vec<EventEnvelope> {
    match &ev.event {
        SlackEventCallbackBody::Message(msg) => envelopes_from_message_event(msg, ctx),
        SlackEventCallbackBody::ReactionAdded(r) => {
            reaction_envelope_added(r, ctx).into_iter().collect()
        }
        SlackEventCallbackBody::ReactionRemoved(r) => {
            reaction_envelope_removed(r, ctx).into_iter().collect()
        }
        SlackEventCallbackBody::AppMention(_) => Vec::new(),
        _ => Vec::new(),
    }
}

fn reaction_envelope_added(r: &SlackReactionAddedEvent, ctx: &MappingCtx) -> Option<EventEnvelope> {
    let (channel, ts, thread) = match &r.item {
        slack_morphism::SlackReactionsItem::Message(m) => (
            m.origin.channel.as_ref().map(|c| c.0.as_str()),
            m.origin.ts.0.as_str(),
            m.origin.thread_ts.as_ref().map(|t| t.0.as_str()),
        ),
        _ => return None,
    };
    envelope_from_reaction(
        &r.user.0,
        &r.reaction.0,
        channel,
        ts,
        thread,
        true,
        ctx,
    )
}

fn reaction_envelope_removed(
    r: &SlackReactionRemovedEvent,
    ctx: &MappingCtx,
) -> Option<EventEnvelope> {
    let (channel, ts, thread) = match &r.item {
        slack_morphism::SlackReactionsItem::Message(m) => (
            m.origin.channel.as_ref().map(|c| c.0.as_str()),
            m.origin.ts.0.as_str(),
            m.origin.thread_ts.as_ref().map(|t| t.0.as_str()),
        ),
        _ => return None,
    };
    envelope_from_reaction(
        &r.user.0,
        &r.reaction.0,
        channel,
        ts,
        thread,
        false,
        ctx,
    )
}

// ---------------------------------------------------------------------------
// File download (url_private + bot token)
// ---------------------------------------------------------------------------

/// Download one Slack file from its `url_private` with the bot
/// token as bearer (Slack file URLs are NOT pre-signed, unlike
/// Discord CDN URLs). Enforces [`MAX_FILE_BYTES`] via the
/// declared length when present and via the actual byte count
/// always. Error strings are generic — the token travels only in
/// the `Authorization` header and is never formatted into them.
pub async fn download_file(url: &str, token: &str) -> Result<(Vec<u8>, Option<String>), String> {
    let client = reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|_| "failed to build HTTP client".to_string())?;
    let resp = client
        .get(url)
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .map_err(|_| "Slack file download failed".to_string())?;
    if !resp.status().is_success() {
        return Err(format!(
            "Slack file download returned HTTP {}",
            resp.status().as_u16()
        ));
    }
    if let Some(len) = resp.content_length() {
        if len > MAX_FILE_BYTES as u64 {
            return Err("Slack file exceeds the 8MB limit".to_string());
        }
    }
    let mime = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or(s).trim().to_string())
        .filter(|s| !s.is_empty());
    let bytes = resp
        .bytes()
        .await
        .map_err(|_| "Slack file download failed".to_string())?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err("Slack file exceeds the 8MB limit".to_string());
    }
    Ok((bytes.to_vec(), mime))
}

/// Resolve every `Url`-sourced media segment of a message into
/// inline bytes (so `to_inbound` can project images and the model
/// keeps the file content, not just an expiring private URL).
/// A failed download degrades HONESTLY: the segment keeps its
/// remote `Url` reference — the message is never dropped and
/// this function never fails.
pub async fn resolve_files(message: &mut ChannelMessage, token: &str) {
    for segment in message.content.0.iter_mut() {
        let media = match segment {
            MessageSegment::Image { media, .. }
            | MessageSegment::Video { media, .. }
            | MessageSegment::Voice { media, .. }
            | MessageSegment::File { media } => media,
            _ => continue,
        };
        let MediaSource::Url { url } = &media.source else {
            continue;
        };
        let url = url.clone();
        if let Ok((bytes, mime)) = download_file(&url, token).await {
            if media.mime.is_none() {
                media.mime = mime;
            }
            media.size = Some(bytes.len() as u64);
            media.source = MediaSource::Inline {
                data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
            };
        }
    }
}

// ---------------------------------------------------------------------------
// Outbound (pure payload builders + thin Web API calls)
// ---------------------------------------------------------------------------

/// The `chat.postMessage` payload for one send (pure, so tests
/// can pin the threaded/bare shapes exactly): `thread_ts` is
/// present if and only if the target conversation is a thread
/// composite.
pub fn post_message_payload(channel: &str, text: &str, thread_ts: Option<&str>) -> Value {
    let mut payload = json!({ "channel": channel, "text": text });
    if let Some(ts) = thread_ts {
        payload["thread_ts"] = json!(ts);
    }
    payload
}

/// The `conversations.history` payload for one `history.list`
/// action (pure, P7): the channel is the conversation id with a
/// thread composite split back to its parent channel
/// ([`split_thread_composite`] — history is a channel-level call;
/// thread replies are not separately backfilled in v1), `latest`
/// is the `before` cursor when one was given (omitted otherwise),
/// `limit` defaults to 50 and clamps to the BBP bound of 100,
/// and `inclusive` is false (the `before` message itself is the
/// cursor, not part of the page).
pub fn history_payload(
    conversation_id: &str,
    before: Option<&str>,
    limit: Option<u32>,
) -> Value {
    let (channel, _thread_ts) = split_thread_composite(conversation_id);
    let mut payload = json!({
        "channel": channel,
        "limit": limit.unwrap_or(50).min(100),
        "inclusive": false,
    });
    if let Some(before) = before {
        payload["latest"] = json!(before);
    }
    payload
}

/// Map a `conversations.history` response body to BBP messages
/// (pure, P7). Slack returns messages newest-first and this
/// mapping preserves that order exactly.
///
/// Each `messages[]` item has the same JSON shape as a message
/// event, so items are parsed through the same slack-morphism
/// model and converted with the same helpers the live path uses
/// ([`segments_for`], [`actor_for`], [`slack_address`]). Unlike
/// the live path, history includes ALL authors — the bot's own
/// messages included (Discord history precedent): self-authored
/// items are marked instead of dropped, with `raw = {"self":
/// true}` when the author matches `ctx`'s self ids. Items that
/// fail to parse, carry a non-message subtype, or have no
/// mappable segments are skipped (the module's log-and-skip
/// discipline, minus the log — this fn is pure).
///
/// Returns the messages plus `next_before`: the oldest returned
/// message's raw Slack ts when the body says `has_more`, else
/// `None` — pass it as the next call's `before`.
pub fn history_messages_from_response(
    body: &Value,
    channel_id: &str,
    ctx: &MappingCtx,
) -> (Vec<ChannelMessage>, Option<String>) {
    let empty: Vec<Value> = Vec::new();
    let items = body
        .get("messages")
        .and_then(|m| m.as_array())
        .unwrap_or(&empty);
    let mut out: Vec<ChannelMessage> = Vec::new();
    let mut oldest_ts: Option<String> = None;
    for item in items {
        // The history item shape omits the channel (it is the
        // request's channel); inject it so the item parses as a
        // message event.
        let mut patched = item.clone();
        if let Some(obj) = patched.as_object_mut() {
            obj.entry("channel".to_string())
                .or_insert_with(|| json!(channel_id));
        }
        let Ok(event) = serde_json::from_value::<SlackMessageEvent>(patched) else {
            continue;
        };
        match &event.subtype {
            None
            | Some(SlackMessageEventType::FileShare)
            | Some(SlackMessageEventType::MeMessage)
            | Some(SlackMessageEventType::ThreadBroadcast)
            | Some(SlackMessageEventType::BotMessage) => {}
            Some(_) => continue,
        }
        let sender_user = event.sender.user.as_ref().map(|u| u.0.as_str());
        let sender_bot = event.sender.bot_id.as_ref().map(|b| b.0.as_str());
        let is_self = ctx.is_self_user(sender_user) || ctx.is_self_bot(sender_bot);
        let ts_raw = event.origin.ts.0.clone();
        let content: Option<&SlackMsgContent> = event.content.as_ref();
        let segments = segments_for(
            content.and_then(|c| c.text.as_deref()),
            content.and_then(|c| c.files.as_ref()),
        );
        if segments.is_empty() {
            continue;
        }
        let thread_ts = event.origin.thread_ts.as_ref().map(|t| t.0.as_str());
        let address = slack_address(
            &ctx.account_id,
            channel_id,
            event.origin.channel_type.as_ref().map(|t| t.0.as_str()),
            &ts_raw,
            thread_ts,
        );
        let is_thread_reply = address.thread_id.is_some();
        let display = event
            .sender
            .user_profile
            .as_ref()
            .and_then(|p| {
                p.display_name
                    .clone()
                    .filter(|s| !s.is_empty())
                    .or_else(|| p.real_name.clone())
            })
            .or_else(|| event.sender.username.clone());
        oldest_ts = Some(ts_raw.clone());
        out.push(ChannelMessage {
            message_id: ts_raw.clone(),
            address,
            author: actor_for(sender_user, sender_bot, display),
            content: MessageContent(segments),
            ts: slack_ts_to_rfc3339(&ts_raw),
            edited_ts: None,
            reply_to: if is_thread_reply {
                thread_ts.map(|t| t.to_string())
            } else {
                None
            },
            // Self-marking (see the fn docs): history includes
            // the account's own messages; `raw` records which.
            raw: if is_self {
                Some(json!({ "self": true }))
            } else {
                None
            },
        });
    }
    let has_more = body
        .get("has_more")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let next_before = if has_more { oldest_ts } else { None };
    (out, next_before)
}

/// POST one JSON Web API method with the bot token as bearer and
/// parse the body. Used for the calls legacy `slack.rs` has no
/// variant for (threaded postMessage, reactions). Transport
/// failures collapse to generic strings; the token is header-only
/// and never appears in them.
async fn post_json(
    api_base: &str,
    token: &str,
    method: &str,
    payload: &Value,
) -> Result<Value, String> {
    let url = format!("{}/{}", api_base.trim_end_matches('/'), method);
    let client = reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|_| "failed to build HTTP client".to_string())?;
    let resp = client
        .post(&url)
        .header("Authorization", format!("Bearer {token}"))
        .json(payload)
        .send()
        .await
        .map_err(|_| "request to Slack failed".to_string())?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|_| "request to Slack failed".to_string())?;
    let text = text.trim();
    if text.is_empty() {
        return Err(format!(
            "Slack returned HTTP {} with an empty body",
            status.as_u16()
        ));
    }
    serde_json::from_str::<Value>(text).map_err(|_| {
        format!(
            "Slack returned HTTP {} with a non-JSON body",
            status.as_u16()
        )
    })
}

/// Send with an explicit thread: `chat.postMessage` including
/// `thread_ts`. (The bare case goes through legacy
/// `slack::send_text`; legacy has no `thread_ts` parameter and
/// `slack.rs` is not edited — Amendment A.)
pub async fn send_text_threaded(
    api_base: &str,
    token: &str,
    channel: &str,
    text: &str,
    thread_ts: &str,
) -> Result<String, String> {
    let body = post_json(
        api_base,
        token,
        "chat.postMessage",
        &post_message_payload(channel, text, Some(thread_ts)),
    )
    .await?;
    slack::parse_send(&body)
}

/// `reactions.add` / `reactions.remove`: Slack names reactions by
/// their emoji NAME (no colons), which is what callers pass here
/// (a unicode emoji character is refused by Slack itself and
/// surfaces as a platform failure, honestly).
async fn react(
    api_base: &str,
    token: &str,
    add: bool,
    channel: &str,
    message_ts: &str,
    emoji: &str,
) -> Result<(), String> {
    let name = emoji.trim().trim_matches(':');
    if name.is_empty() {
        return Err("reaction emoji name is empty".to_string());
    }
    let body = post_json(
        api_base,
        token,
        if add { "reactions.add" } else { "reactions.remove" },
        &json!({ "channel": channel, "timestamp": message_ts, "name": name }),
    )
    .await?;
    // The response shape is `{ok: bool, error?: str}` — the same
    // shape legacy `parse_delete` validates.
    slack::parse_delete(&body)
}

// ---------------------------------------------------------------------------
// The adapter
// ---------------------------------------------------------------------------

/// In-core Slack adapter: Socket Mode ingress via slack-morphism
/// + Web API actions over the SAME `StoredChannel` credential the
/// legacy registry reads.
///
/// Credential resolution mirrors [`super::discord_gateway::DiscordAdapter`]
/// exactly: constructed with the Dias home dir and the Slack API
/// base (`slack::API_BASE`), and both tokens are re-read at CALL
/// time via [`load_stored_channel_from`] — never cached, never
/// logged. The only cached state is the bot's own user/bot id
/// (see the module docs).
pub struct SlackAdapter {
    base_dir: PathBuf,
    api_base: String,
    manifest: ChannelManifest,
    self_ids: Arc<Mutex<Option<(String, Option<String>)>>>,
}

impl SlackAdapter {
    pub fn new(base_dir: PathBuf, api_base: String) -> Self {
        Self {
            base_dir,
            api_base,
            manifest: slack_manifest(),
            self_ids: Arc::new(Mutex::new(None)),
        }
    }

    /// Load the stored Slack credential at call time. Same error
    /// shape as the Discord/Telegram adapters' `stored`.
    fn stored(&self) -> Result<StoredChannel, ChannelError> {
        load_stored_channel_from(&self.base_dir, "slack").ok_or_else(|| {
            ChannelError::bad_request("Slack chưa được kết nối — hãy connect trước")
        })
    }

    /// The bot token (xoxb) from the stored file, at call time.
    fn bot_token(&self) -> Result<String, ChannelError> {
        Ok(self.stored()?.token)
    }

    /// The app token (xapp) from the stored file's `secrets`, at
    /// call time. Missing/blank is a configuration error with its
    /// own message so the two-token gotcha is diagnosable.
    fn app_token(&self) -> Result<String, ChannelError> {
        let stored = self.stored()?;
        stored
            .secret(APP_TOKEN_SECRET_KEY)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                ChannelError::bad_request(
                    "Slack app token (xapp-...) chưa được cấu hình — Socket Mode cần cả bot token (xoxb) và app token (xapp, scope connections:write)",
                )
            })
    }

    fn cache_identity(&self, identity: &slack::SlackIdentity) {
        if let Ok(mut slot) = self.self_ids.lock() {
            *slot = Some((identity.user_id.clone(), identity.bot_name.clone()));
        }
    }

    fn mapping_ctx(&self) -> MappingCtx {
        let cached = self
            .self_ids
            .lock()
            .ok()
            .and_then(|slot| slot.clone());
        match cached {
            Some((user, bot)) => MappingCtx::new(Some(user), bot),
            None => MappingCtx::default(),
        }
    }
}

#[async_trait]
impl ChannelAdapter for SlackAdapter {
    fn manifest(&self) -> &ChannelManifest {
        &self.manifest
    }

    /// Verify the stored bot token live (`auth.test` via the
    /// legacy free function — the same call the legacy connect
    /// makes) and cache the bot's own ids for echo filtering.
    /// Persistence stays the legacy registry's job.
    async fn connect(&self, _account_id: &str) -> Result<(), ChannelError> {
        let token = self.bot_token()?;
        let identity = slack::verify_token(&self.api_base, &token)
            .await
            .map_err(ChannelError::upstream)?;
        self.cache_identity(&identity);
        Ok(())
    }

    /// No-op: the adapter holds no per-account connection state;
    /// the socket lifecycle lives entirely inside `subscribe`,
    /// and credential removal stays the legacy registry's job
    /// (Telegram/Discord precedent).
    async fn disconnect(&self, _account_id: &str) -> Result<(), ChannelError> {
        Ok(())
    }

    async fn test(&self, _account_id: &str) -> Result<AccountInfo, ChannelError> {
        let token = self.bot_token()?;
        let identity = slack::verify_token(&self.api_base, &token)
            .await
            .map_err(ChannelError::upstream)?;
        self.cache_identity(&identity);
        Ok(AccountInfo {
            platform_user_id: identity.user_id.clone(),
            display_name: if identity.team.is_empty() {
                None
            } else {
                Some(identity.team.clone())
            },
        })
    }

    /// The Socket Mode subscription. Contract with the runner:
    ///
    /// - NO stored bot token OR NO stored app token → `Err`
    ///   IMMEDIATELY (the runner reads an exited subscription as
    ///   "fall back to the legacy poll", which 501s and disables
    ///   quietly — exactly the pre-P4 behavior).
    /// - A bot token Slack rejects (`auth.test`) → `Err`.
    /// - Sink closed → the socket is shut down cleanly, `Ok(())`.
    /// - Anything else → the slack-morphism clients manager keeps
    ///   reconnecting inside the subscription (its wss clients
    ///   retry `apps.connections.open` + connect every
    ///   `reconnect_timeout_in_seconds`, 30 s by default); if its
    ///   `start()` ever returns anyway, this loop rebuilds the
    ///   listener and retries with capped exponential backoff
    ///   (5 s → 60 s, sink-close interruptible). Never panics.
    async fn subscribe(&self, account_id: &str, sink: EventSink) -> Result<(), ChannelError> {
        // Fast-fail 1+2: BOTH tokens must be present (see above).
        let bot_token = self.bot_token()?;
        let app_token = self.app_token()?;
        // Fast-fail 3: a rejected bot token is a config error.
        let identity = slack::verify_token(&self.api_base, &bot_token)
            .await
            .map_err(ChannelError::upstream)?;
        self.cache_identity(&identity);

        let callback_state = SocketCallbackState {
            sink: sink.clone(),
            ctx: self.mapping_ctx(),
            base_dir: self.base_dir.clone(),
            account_id: account_id.to_string(),
        };
        // The app token is fixed for this subscription (it was
        // re-read at subscribe entry, like Discord's token); a
        // rotated token is picked up by the next subscription.
        let mut backoff_secs: u64 = 5;
        loop {
            if sink.is_closed() {
                return Ok(());
            }
            match run_socket_once(&self.api_base, &app_token, &callback_state).await {
                SocketRun::SinkClosed => return Ok(()),
                SocketRun::Ended(reason) => {
                    eprintln!(
                        "[dias-core] slack socket: listener ended ({reason}); \
                         retrying in {backoff_secs}s"
                    );
                    let total_ticks = backoff_secs * 2;
                    for _ in 0..total_ticks {
                        if sink.is_closed() {
                            return Ok(());
                        }
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                    backoff_secs = (backoff_secs * 2).min(60);
                }
            }
        }
    }

    async fn act(
        &self,
        address: Option<ChannelAddress>,
        action: ChannelAction,
    ) -> ActionResponse {
        let echo = uuid::Uuid::new_v4().to_string();
        // Actions that need no conversation address first.
        match &action {
            ChannelAction::UserGet { platform_user_id } => {
                let token = match self.bot_token() {
                    Ok(t) => t,
                    Err(e) => return ActionResponse::failed(echo, 5001, e.message),
                };
                return match slack::get_user_info(&self.api_base, &token, platform_user_id)
                    .await
                {
                    Ok(user) => ActionResponse::ok(
                        echo,
                        json!({
                            "platform_user_id": user.id,
                            "display_name": user.real_name.clone().unwrap_or_else(|| user.name.clone()),
                            "username": user.name,
                        }),
                    ),
                    Err(e) => ActionResponse::failed(echo, 2001, e),
                };
            }
            ChannelAction::AccountStatus => {
                return match self.test("default").await {
                    Ok(info) => ActionResponse::ok(
                        echo,
                        json!({
                            "login_state": "connected",
                            "account": {
                                "platform_user_id": info.platform_user_id,
                                "display_name": info.display_name,
                            },
                        }),
                    ),
                    Err(e) => ActionResponse::failed(echo, 5001, e.message),
                };
            }
            ChannelAction::AccountLogout => {
                // Credential removal is the legacy registry's job.
                return ActionResponse::unsupported(echo);
            }
            _ => {}
        }
        let Some(address) = address else {
            return ActionResponse::failed(echo, 4004, "missing address for slack action");
        };
        let token = match self.bot_token() {
            Ok(t) => t,
            Err(e) => return ActionResponse::failed(echo, 5001, e.message),
        };
        // Thread composites split back to (channel, thread_ts);
        // edit/delete/react address the bare channel (the message
        // ts identifies the message inside it).
        let (channel, thread_ts) = split_thread_composite(&address.conversation_id);
        match action {
            ChannelAction::MessageSend { content } => {
                let text = escape_slack_text(&content.plain_text());
                let result = match &thread_ts {
                    Some(ts) => {
                        send_text_threaded(&self.api_base, &token, &channel, &text, ts).await
                    }
                    None => slack::send_text(&self.api_base, &token, &channel, &text).await,
                };
                match result {
                    Ok(ts) => ActionResponse::ok(echo, json!({ "message_id": ts })),
                    Err(e) => ActionResponse::failed(echo, 2001, e),
                }
            }
            ChannelAction::MessageEdit {
                message_id,
                content,
            } => {
                let text = escape_slack_text(&content.plain_text());
                match slack::update_message(&self.api_base, &token, &channel, &message_id, &text)
                    .await
                {
                    Ok(ts) => ActionResponse::ok(echo, json!({ "message_id": ts })),
                    Err(e) => ActionResponse::failed(echo, 2001, e),
                }
            }
            ChannelAction::MessageDelete { message_id, .. } => {
                match slack::delete_message(&self.api_base, &token, &channel, &message_id).await {
                    Ok(()) => ActionResponse::ok(echo, json!({})),
                    Err(e) => ActionResponse::failed(echo, 2001, e),
                }
            }
            ChannelAction::MessageReact { message_id, emoji } => {
                match react(&self.api_base, &token, true, &channel, &message_id, &emoji).await {
                    Ok(()) => ActionResponse::ok(echo, json!({})),
                    Err(e) => ActionResponse::failed(echo, 2001, e),
                }
            }
            ChannelAction::MessageUnreact { message_id, emoji } => {
                match react(&self.api_base, &token, false, &channel, &message_id, &emoji).await {
                    Ok(()) => ActionResponse::ok(echo, json!({})),
                    Err(e) => ActionResponse::failed(echo, 2001, e),
                }
            }
            ChannelAction::HistoryList { before, limit } => {
                // P7: `conversations.history` (see the module docs
                // for why backfill nonetheless stays Degraded).
                // The payload builder splits a thread composite
                // back to the parent channel.
                let payload = history_payload(
                    &address.conversation_id,
                    before.as_deref(),
                    limit,
                );
                match post_json(&self.api_base, &token, "conversations.history", &payload).await {
                    Ok(body) => {
                        if body.get("ok").and_then(|v| v.as_bool()) == Some(false) {
                            // Slack's error string is a stable
                            // code (e.g. "missing_scope"), never a
                            // credential — safe to surface, and it
                            // makes the scope gate diagnosable.
                            let message = body
                                .get("error")
                                .and_then(|v| v.as_str())
                                .map(|e| format!("Slack conversations.history failed: {e}"))
                                .unwrap_or_else(|| {
                                    "Slack conversations.history failed".to_string()
                                });
                            return ActionResponse::failed(echo, 2001, message);
                        }
                        let ctx = self.mapping_ctx();
                        let (messages, next_before) =
                            history_messages_from_response(&body, &channel, &ctx);
                        match serde_json::to_value(&messages) {
                            Ok(value) => ActionResponse::ok(
                                echo,
                                json!({ "messages": value, "next_before": next_before }),
                            ),
                            Err(_) => ActionResponse::failed(
                                echo,
                                2001,
                                "failed to serialize history messages",
                            ),
                        }
                    }
                    Err(e) => ActionResponse::failed(echo, 2001, e),
                }
            }
            // TypingStart/Stop included: Slack exposes no bot
            // typing API (capability table: typing false) —
            // `unsupported` (4001) is the spec-honest answer.
            _ => ActionResponse::unsupported(echo),
        }
    }
}

// ---------------------------------------------------------------------------
// Socket Mode plumbing
// ---------------------------------------------------------------------------

/// State the (fn-pointer) push-events callback needs, carried in
/// the listener environment's user state (slack-morphism's
/// intended channel for callback state). Holds NO token: file
/// downloads re-read the stored credential from `base_dir` at
/// event time.
#[derive(Clone)]
struct SocketCallbackState {
    sink: EventSink,
    ctx: MappingCtx,
    base_dir: PathBuf,
    account_id: String,
}

/// The slack-morphism connector type for the default HTTPS stack.
type SlackConnector = SlackClientHyperHttpsConnector;

/// The push-events callback. Signature is a plain `fn` (the
/// library's `UserCallbackFunction` type): all state arrives via
/// the environment's user state.
///
/// ACK ORDERING (see the module docs): every envelope produced
/// is awaited into the sink BEFORE this future returns — the
/// library builds the envelope ack only after an `Ok` return,
/// and sends NO ack on `Err` (default error handler) — so a push
/// failure returns `Err` here and Slack redelivers.
async fn slack_push_events_callback(
    ev: SlackPushEventCallback,
    _client: Arc<SlackClient<SlackConnector>>,
    states: slack_morphism::listener::SlackClientEventsUserState,
) -> slack_morphism::UserCallbackResult<()> {
    let state = {
        let storage = states.read().await;
        storage.get_user_state::<SocketCallbackState>().cloned()
    };
    let Some(state) = state else {
        // No state means subscribe was torn down mid-flight; ack
        // and drop rather than wedge the socket.
        return Ok(());
    };
    let mut ctx = state.ctx.clone();
    ctx.account_id = state.account_id.clone();
    let envelopes = envelopes_from_push_event(&ev, &ctx);
    // Resolve file downloads BEFORE enqueueing (the token is
    // re-read here, at event time — never stored in this state).
    let bot_token = load_stored_channel_from(&state.base_dir, "slack").map(|s| s.token);
    for mut envelope in envelopes {
        if let (Some(message), Some(token)) = (&mut envelope.message, &bot_token) {
            if matches!(
                envelope.kind,
                EventKind::MessageCreated | EventKind::MessageEdited
            ) {
                resolve_files(message, token).await;
            }
        }
        if state.sink.push(envelope).await.is_err() {
            // Not enqueued → no ack (see above): Slack redelivers
            // and the runner's ts-based seen-id dedupes.
            return Err(Box::new(std::io::Error::other(
                "dias event sink closed before the event could be enqueued",
            )));
        }
    }
    Ok(())
}

/// How one socket listener run ended.
enum SocketRun {
    /// The consumer went away; the listener was shut down.
    SinkClosed,
    /// The listener's `start()` returned (or could not start) —
    /// the caller retries with backoff. The reason is a generic
    /// label only (no token, no payload data).
    Ended(&'static str),
}

/// Run one slack-morphism Socket Mode listener until it exits or
/// the sink closes. The library's clients manager reconnects
/// internally (see `SlackAdapter::subscribe`); this wrapper adds
/// the sink-close shutdown the runner's lifecycle needs.
async fn run_socket_once(
    api_base: &str,
    app_token: &str,
    callback_state: &SocketCallbackState,
) -> SocketRun {
    let connector = match SlackConnector::new() {
        Ok(c) => c,
        Err(_) => return SocketRun::Ended("connector build failed"),
    };
    let connector = if api_base == slack::API_BASE {
        connector
    } else {
        connector.with_slack_api_url(api_base)
    };
    let client = SlackClient::new(connector);
    let environment = SlackClientEventsListenerEnvironment::new(Arc::new(client))
        .with_user_state(callback_state.clone());
    let callbacks =
        SlackSocketModeListenerCallbacks::new().with_push_events(slack_push_events_callback);
    let config = SlackClientSocketModeConfig::new();
    let listener = SlackClientSocketModeListener::new(&config, Arc::new(environment), callbacks);
    let token = SlackApiToken::new(SlackApiTokenValue(app_token.to_string()));
    if listener.listen_for(&token).await.is_err() {
        return SocketRun::Ended("apps.connections.open registration failed");
    }
    let sink = callback_state.sink.clone();
    let start = listener.start();
    tokio::pin!(start);
    loop {
        tokio::select! {
            _ = &mut start => return SocketRun::Ended("listener start returned"),
            _ = tokio::time::sleep(Duration::from_millis(250)) => {
                if sink.is_closed() {
                    listener.shutdown().await;
                    return SocketRun::SinkClosed;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::channels::mock::{mock_server, mock_server_n};
    use crate::server::channels::model::ActionStatus;
    use std::path::Path;

    // -- Fixtures ----------------------------------------------------
    //
    // Raw Socket Mode payloads parsed into slack-morphism's model
    // types (the same shapes the socket callback receives).

    fn push_event(event: Value) -> SlackPushEventCallback {
        serde_json::from_value(json!({
            "team_id": "T1",
            "api_app_id": "A1",
            "event_id": "Ev1",
            "event_time": 1700000000,
            "event": event,
        }))
        .expect("push event fixture parses")
    }

    fn ctx() -> MappingCtx {
        MappingCtx::new(Some("UBOT".to_string()), Some("BBOT".to_string()))
    }

    fn message_event(extra: Value) -> Value {
        let mut base = json!({
            "type": "message",
            "channel": "C123",
            "channel_type": "channel",
            "user": "U111",
            "text": "hello",
            "ts": "1700000000.000100",
        });
        base.as_object_mut()
            .expect("obj")
            .extend(extra.as_object().expect("extra obj").clone());
        base
    }

    fn seed_slack(base: &Path, secrets: Option<&str>) {
        let dir = base.join("channels");
        std::fs::create_dir_all(&dir).expect("channels dir");
        let secrets_part = secrets
            .map(|s| format!(r#","secrets":{{"app_token":"{s}"}}"#))
            .unwrap_or_default();
        std::fs::write(
            dir.join("slack.json"),
            format!(
                r#"{{"token":"xoxb-TESTTOKEN","bot_username":"UBOT","connected_at":"2026-10-28T00:00:00"{secrets_part}}}"#
            ),
        )
        .expect("write slack.json");
    }

    // -- Inbound mapping ----------------------------------------------

    #[test]
    fn channel_message_maps_with_ts_id_and_rfc3339() {
        let ev = push_event(message_event(json!({})));
        let envelopes = envelopes_from_push_event(&ev, &ctx());
        assert_eq!(envelopes.len(), 1);
        let env = &envelopes[0];
        assert_eq!(env.kind, EventKind::MessageCreated);
        assert_eq!(env.event_id, "slack:1700000000.000100");
        let msg = env.message.as_ref().expect("message");
        assert_eq!(msg.message_id, "1700000000.000100");
        assert_eq!(msg.address.conversation_id, "C123");
        assert_eq!(msg.address.conversation_kind, ConversationKind::Channel);
        assert_eq!(msg.address.thread_id, None);
        assert_eq!(msg.author.platform_user_id, "U111");
        assert_eq!(msg.content.plain_text(), "hello");
        assert_eq!(msg.ts, "2023-11-14T22:13:20.000100+00:00");
    }

    #[test]
    fn dm_message_is_direct() {
        let ev = push_event(message_event(
            json!({ "channel": "D999", "channel_type": "im" }),
        ));
        let envelopes = envelopes_from_push_event(&ev, &ctx());
        let msg = envelopes[0].message.as_ref().expect("message");
        assert_eq!(msg.address.conversation_kind, ConversationKind::Direct);
        assert_eq!(msg.address.conversation_id, "D999");
    }

    #[test]
    fn mention_and_link_carve_and_entities_unescape() {
        let ev = push_event(message_event(json!({
            "text": "hi <@U999|bob> see <https://example.com|Example> &amp; go",
        })));
        let envelopes = envelopes_from_push_event(&ev, &ctx());
        let msg = envelopes[0].message.as_ref().expect("message");
        assert_eq!(
            msg.content.0,
            vec![
                MessageSegment::Text { text: "hi ".to_string() },
                MessageSegment::Mention {
                    user_id: "U999".to_string(),
                    display_name: Some("bob".to_string()),
                },
                MessageSegment::Text { text: " see ".to_string() },
                MessageSegment::Link {
                    url: "https://example.com".to_string(),
                    title: Some("Example".to_string()),
                    media: None,
                },
                MessageSegment::Text { text: " & go".to_string() },
            ]
        );
        // The mention of the bot itself is how mention-ness is
        // known (no separate app_mention ingestion).
        let ev = push_event(message_event(json!({ "text": "<@UBOT> ping" })));
        let envelopes = envelopes_from_push_event(&ev, &ctx());
        let msg = envelopes[0].message.as_ref().expect("message");
        assert!(matches!(
            msg.content.0[0],
            MessageSegment::Mention { ref user_id, .. } if user_id == "UBOT"
        ));
    }

    #[test]
    fn thread_reply_mints_composite_conversation_id() {
        let ev = push_event(message_event(
            json!({ "thread_ts": "1699999999.000200" }),
        ));
        let envelopes = envelopes_from_push_event(&ev, &ctx());
        let msg = envelopes[0].message.as_ref().expect("message");
        assert_eq!(msg.address.conversation_kind, ConversationKind::Thread);
        assert_eq!(msg.address.conversation_id, "C123:1699999999.000200");
        assert_eq!(msg.address.thread_id.as_deref(), Some("1699999999.000200"));
        assert_eq!(msg.reply_to.as_deref(), Some("1699999999.000200"));
        // The composite survives the routing-string round trip
        // (parse_routing_string blesses ':' in conversation ids).
        let parsed =
            ChannelAddress::parse_routing_string(&msg.address.routing_string()).expect("parse");
        assert_eq!(parsed.conversation_id, "C123:1699999999.000200");
        // A thread_ts equal to the message's own ts is a thread
        // PARENT, not a reply: bare conversation id.
        let ev = push_event(message_event(
            json!({ "thread_ts": "1700000000.000100" }),
        ));
        let envelopes = envelopes_from_push_event(&ev, &ctx());
        let msg = envelopes[0].message.as_ref().expect("message");
        assert_eq!(msg.address.conversation_id, "C123");
        assert_eq!(msg.address.thread_id, None);
    }

    #[test]
    fn file_share_maps_files_by_mime() {
        let ev = push_event(message_event(json!({
            "subtype": "file_share",
            "text": "look",
            "files": [
                { "id": "F1", "name": "cat.png", "mimetype": "image/png",
                  "url_private": "https://files.example/cat.png" },
                { "id": "F2", "name": "report.pdf", "mimetype": "application/pdf",
                  "url_private": "https://files.example/report.pdf" }
            ],
        })));
        let envelopes = envelopes_from_push_event(&ev, &ctx());
        let msg = envelopes[0].message.as_ref().expect("message");
        assert_eq!(msg.content.0.len(), 3);
        match &msg.content.0[1] {
            MessageSegment::Image { media, .. } => {
                assert_eq!(media.name.as_deref(), Some("cat.png"));
                assert_eq!(
                    media.source,
                    MediaSource::Url { url: "https://files.example/cat.png".to_string() }
                );
            }
            other => panic!("expected Image, got {other:?}"),
        }
        assert!(matches!(msg.content.0[2], MessageSegment::File { .. }));
    }

    #[tokio::test]
    async fn resolved_image_projects_to_inbound() {
        // url_private downloads need the bot token; after
        // resolution the image is Inline and to_inbound (which
        // only projects Inline images) carries it — parity with
        // the Discord gateway's first-image rule.
        let (base, _handle) = mock_server(200, "fake-png-bytes").await;
        let url = format!("{base}/cat.png");
        let ev = push_event(message_event(json!({
            "subtype": "file_share",
            "text": "",
            "files": [{ "id": "F1", "name": "cat.png", "mimetype": "image/png",
                         "url_private": url }],
        })));
        let envelopes = envelopes_from_push_event(&ev, &ctx());
        let mut msg = envelopes[0].message.clone().expect("message");
        assert!(msg.to_inbound().images.is_empty());
        resolve_files(&mut msg, "xoxb-TESTTOKEN").await;
        let inbound = msg.to_inbound();
        assert_eq!(inbound.images.len(), 1);
        assert_eq!(inbound.images[0].mime, "image/png");
    }

    #[test]
    fn edited_and_deleted_map_to_their_envelopes() {
        let ev = push_event(json!({
            "type": "message",
            "subtype": "message_changed",
            "channel": "C123",
            "channel_type": "channel",
            "ts": "1700000100.000000",
            "message": {
                "type": "message",
                "user": "U111",
                "text": "edited text",
                "ts": "1700000000.000100",
                "edited": { "user": "U111", "ts": "1700000100.000000" },
            },
            "previous_message": {
                "type": "message", "user": "U111", "text": "old",
                "ts": "1700000000.000100",
            },
        }));
        let envelopes = envelopes_from_push_event(&ev, &ctx());
        assert_eq!(envelopes.len(), 1);
        assert_eq!(envelopes[0].kind, EventKind::MessageEdited);
        assert_eq!(envelopes[0].event_id, "slack:1700000000.000100:edited");
        let msg = envelopes[0].message.as_ref().expect("message");
        assert_eq!(msg.message_id, "1700000000.000100");
        assert_eq!(msg.content.plain_text(), "edited text");
        assert!(msg.edited_ts.is_some());

        let ev = push_event(json!({
            "type": "message",
            "subtype": "message_deleted",
            "channel": "C123",
            "channel_type": "channel",
            "ts": "1700000200.000000",
            "deleted_ts": "1700000000.000100",
        }));
        let envelopes = envelopes_from_push_event(&ev, &ctx());
        assert_eq!(envelopes.len(), 1);
        assert_eq!(envelopes[0].kind, EventKind::MessageDeleted);
        assert_eq!(envelopes[0].data["message_id"], "1700000000.000100");
        let msg = envelopes[0].message.as_ref().expect("message");
        assert_eq!(msg.message_id, "1700000000.000100");
        assert!(msg.content.is_empty());
    }

    #[test]
    fn own_messages_are_filtered() {
        // By user id (the bot's own user).
        let ev = push_event(message_event(json!({ "user": "UBOT" })));
        assert!(envelopes_from_push_event(&ev, &ctx()).is_empty());
        // By bot id on a bot_message.
        let ev = push_event(message_event(json!({
            "subtype": "bot_message",
            "user": null,
            "bot_id": "BBOT",
            "username": "diasi",
        })));
        assert!(envelopes_from_push_event(&ev, &ctx()).is_empty());
        // Another bot's message is NOT filtered.
        let ev = push_event(message_event(json!({
            "subtype": "bot_message",
            "user": null,
            "bot_id": "BOTHER",
            "username": "otherbot",
        })));
        assert_eq!(envelopes_from_push_event(&ev, &ctx()).len(), 1);
    }

    #[test]
    fn third_party_bot_senders_carry_is_bot_into_inbound() {
        // Auth-tighten (IDEA 2 F3 Slack residual): a bot_message from
        // ANOTHER bot must surface as a bot sender all the way to
        // InboundMessage.sender_is_bot, which is what admission
        // reads. Before this wiring the parsed bot_id was used only
        // for the self-echo filter and then dropped.
        let ev = push_event(message_event(json!({
            "subtype": "bot_message",
            "user": null,
            "bot_id": "BOTHER",
            "username": "otherbot",
            "text": "deploy finished",
        })));
        let envelopes = envelopes_from_push_event(&ev, &ctx());
        assert_eq!(envelopes.len(), 1);
        let msg = envelopes[0].message.as_ref().expect("message");
        assert!(msg.author.is_bot, "bot_id presence must set Actor.is_bot");
        assert!(
            msg.to_inbound().sender_is_bot,
            "to_inbound must project the flag admission reads"
        );

        // A bot_id riding a non-bot_message event (apps can post
        // with a user-less payload too) classifies the same way.
        let ev = push_event(message_event(json!({
            "user": null,
            "bot_id": "BAPP",
            "text": "app posted this",
        })));
        let envelopes = envelopes_from_push_event(&ev, &ctx());
        assert_eq!(envelopes.len(), 1);
        let msg = envelopes[0].message.as_ref().expect("message");
        assert!(msg.author.is_bot);
        assert!(msg.to_inbound().sender_is_bot);

        // Edited bot messages take the same actor path.
        let ev = push_event(message_event(json!({
            "subtype": "message_changed",
            "message": {
                "type": "message",
                "user": null,
                "bot_id": "BOTHER",
                "text": "edited by a bot",
                "ts": "1700000000.000100",
                "edited": { "user": "BOTHER", "ts": "1700000500.000000" }
            },
            "previous_message": {
                "type": "message",
                "text": "before",
                "ts": "1700000000.000100"
            },
        })));
        let envelopes = envelopes_from_push_event(&ev, &ctx());
        assert_eq!(envelopes.len(), 1);
        let msg = envelopes[0].message.as_ref().expect("message");
        assert!(msg.author.is_bot, "message_changed bot author must be flagged");

        // A plain human message (user, no bot_id) stays human.
        let ev = push_event(message_event(json!({ "text": "hello from a human" })));
        let envelopes = envelopes_from_push_event(&ev, &ctx());
        assert_eq!(envelopes.len(), 1);
        let msg = envelopes[0].message.as_ref().expect("message");
        assert!(!msg.author.is_bot);
        assert!(!msg.to_inbound().sender_is_bot);
    }

    #[test]
    fn app_mention_is_not_double_ingested() {
        let ev = push_event(json!({
            "type": "app_mention",
            "user": "U111",
            "text": "<@UBOT> hello",
            "ts": "1700000000.000100",
            "channel": "C123",
            "event_ts": "1700000000.000100",
        }));
        assert!(envelopes_from_push_event(&ev, &ctx()).is_empty());
        // The same ts as a plain message event ingests exactly once.
        let ev = push_event(message_event(json!({ "text": "<@UBOT> hello" })));
        assert_eq!(envelopes_from_push_event(&ev, &ctx()).len(), 1);
    }

    #[test]
    fn reaction_envelope_carries_name_and_target() {
        let ev = push_event(json!({
            "type": "reaction_added",
            "user": "U111",
            "reaction": "thumbsup",
            "item_user": "U222",
            "item": { "type": "message", "channel": "C123", "ts": "1700000000.000100" },
            "event_ts": "1700000300.000000",
        }));
        let envelopes = envelopes_from_push_event(&ev, &ctx());
        assert_eq!(envelopes.len(), 1);
        assert_eq!(envelopes[0].kind, EventKind::ReactionAdded);
        assert_eq!(envelopes[0].data["emoji"], "thumbsup");
        assert_eq!(envelopes[0].data["message_id"], "1700000000.000100");
    }

    #[test]
    fn non_message_subtypes_and_empty_messages_are_skipped() {
        let ev = push_event(message_event(json!({ "subtype": "channel_join" })));
        assert!(envelopes_from_push_event(&ev, &ctx()).is_empty());
        let ev = push_event(message_event(json!({ "text": "" })));
        assert!(envelopes_from_push_event(&ev, &ctx()).is_empty());
    }

    // -- Outbound ------------------------------------------------------

    #[test]
    fn ts_conversion_and_composite_split() {
        assert_eq!(
            slack_ts_to_rfc3339("1700000000.000100"),
            "2023-11-14T22:13:20.000100+00:00"
        );
        assert_eq!(slack_ts_to_rfc3339("not-a-ts"), "");
        assert_eq!(
            split_thread_composite("C123:1699999999.000200"),
            ("C123".to_string(), Some("1699999999.000200".to_string()))
        );
        assert_eq!(
            split_thread_composite("C123"),
            ("C123".to_string(), None)
        );
        assert_eq!(escape_slack_text("a & <b>"), "a &amp; &lt;b&gt;");
    }

    #[test]
    fn post_message_payload_thread_ts_exactly_when_threaded() {
        let bare = post_message_payload("C123", "hi", None);
        assert_eq!(bare["channel"], "C123");
        assert_eq!(bare["text"], "hi");
        assert!(bare.get("thread_ts").is_none(), "bare: {bare}");
        let threaded = post_message_payload("C123", "hi", Some("1699999999.000200"));
        assert_eq!(threaded["thread_ts"], "1699999999.000200");
    }

    // -- History (P7) ---------------------------------------------------

    #[test]
    fn history_payload_splits_thread_clamps_limit_and_passes_before() {
        // Thread composite → the parent channel is queried.
        let payload = history_payload("C123:1699999999.000200", Some("1700000100.000000"), Some(250));
        assert_eq!(payload["channel"], "C123");
        assert_eq!(payload["latest"], "1700000100.000000");
        assert_eq!(payload["limit"], 100, "limit clamps to the BBP bound");
        assert_eq!(payload["inclusive"], false);
        assert!(payload.get("thread_ts").is_none());
        // Bare channel, no cursor: limit defaults to 50 and
        // `latest` is omitted entirely.
        let payload = history_payload("C123", None, None);
        assert_eq!(payload["channel"], "C123");
        assert_eq!(payload["limit"], 50);
        assert!(payload.get("latest").is_none());
        // An explicit in-range limit passes through untouched.
        let payload = history_payload("C123", None, Some(7));
        assert_eq!(payload["limit"], 7);
    }

    #[test]
    fn history_response_maps_text_mention_and_file_and_marks_self() {
        // Fixture in the `conversations.history` shape: newest
        // first, as Slack returns.
        let body = json!({
            "ok": true,
            "has_more": true,
            "messages": [
                {
                    "type": "message",
                    "user": "UBOT",
                    "text": "my own earlier reply",
                    "ts": "1700000300.000000",
                },
                {
                    "type": "message",
                    "user": "U111",
                    "text": "hi <@U999|bob>",
                    "ts": "1700000200.000000",
                },
                {
                    "type": "message",
                    "subtype": "file_share",
                    "user": "U222",
                    "text": "the report",
                    "ts": "1700000100.000000",
                    "files": [
                        { "id": "F1", "name": "report.pdf",
                          "mimetype": "application/pdf",
                          "url_private": "https://files.example/report.pdf" }
                    ],
                },
            ],
        });
        let (messages, next_before) = history_messages_from_response(&body, "C123", &ctx());
        assert_eq!(messages.len(), 3);
        // Newest-first order preserved.
        assert_eq!(messages[0].message_id, "1700000300.000000");
        assert_eq!(messages[1].message_id, "1700000200.000000");
        assert_eq!(messages[2].message_id, "1700000100.000000");
        assert_eq!(messages[0].address.conversation_id, "C123");
        assert_eq!(messages[0].address.conversation_kind, ConversationKind::Channel);
        assert_eq!(messages[0].ts, "2023-11-14T22:18:20+00:00");
        // History includes ALL authors: the bot's own message is
        // present and MARKED self via the ctx self ids.
        assert_eq!(messages[0].author.platform_user_id, "UBOT");
        assert_eq!(messages[0].raw, Some(json!({ "self": true })));
        assert_eq!(messages[1].raw, None);
        // Mention carving reuses the live-path conversion.
        assert!(matches!(
            messages[1].content.0[1],
            MessageSegment::Mention { ref user_id, .. } if user_id == "U999"
        ));
        assert_eq!(messages[1].author.platform_user_id, "U111");
        // File share maps to a File segment.
        match messages[2].content.0.last() {
            Some(MessageSegment::File { media }) => {
                assert_eq!(media.name.as_deref(), Some("report.pdf"));
            }
            other => panic!("expected trailing File segment, got {other:?}"),
        }
        // has_more → next_before is the OLDEST returned ts.
        assert_eq!(next_before.as_deref(), Some("1700000100.000000"));

        // No has_more → no cursor.
        let body = json!({
            "ok": true,
            "has_more": false,
            "messages": [
                { "type": "message", "user": "U111", "text": "only", "ts": "1700000100.000000" },
            ],
        });
        let (messages, next_before) = history_messages_from_response(&body, "C123", &ctx());
        assert_eq!(messages.len(), 1);
        assert_eq!(next_before, None);
    }

    #[tokio::test]
    async fn act_history_list_posts_conversations_history() {
        let (base, handle) = mock_server(
            200,
            r#"{"ok":true,"has_more":false,"messages":[{"type":"message","user":"U111","text":"from history","ts":"1700000100.000000"}]}"#,
        )
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        seed_slack(dir.path(), Some("xapp-TESTTOKEN"));
        let adapter = SlackAdapter::new(dir.path().to_path_buf(), base);
        let resp = adapter
            .act(
                Some(ChannelAddress::new(
                    "slack",
                    "default",
                    "C123:1699999999.000200",
                    ConversationKind::Thread,
                )),
                ChannelAction::HistoryList {
                    before: Some("1700000200.000000".to_string()),
                    limit: Some(500),
                },
            )
            .await;
        assert_eq!(resp.status, ActionStatus::Ok);
        let messages = resp.data["messages"].as_array().expect("messages array");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["message_id"], "1700000100.000000");
        assert_eq!(resp.data["next_before"], Value::Null);
        let reqs = handle.await.expect("server task");
        assert_eq!(reqs.len(), 1);
        assert!(
            reqs[0].starts_with("POST /conversations.history "),
            "req: {}",
            reqs[0]
        );
        // Thread composite split to the parent channel, clamped
        // limit, cursor as `latest`.
        assert!(reqs[0].contains(r#""channel":"C123""#), "req: {}", reqs[0]);
        assert!(reqs[0].contains(r#""limit":100"#), "req: {}", reqs[0]);
        assert!(
            reqs[0].contains(r#""latest":"1700000200.000000""#),
            "req: {}",
            reqs[0]
        );
        let body = reqs[0].split("\r\n\r\n").nth(1).unwrap_or("");
        assert!(!body.contains("TESTTOKEN"), "token must not leak into the body: {body}");
    }

    #[tokio::test]
    async fn act_history_list_without_token_fails_locally() {
        // No stored channel at all: the act call answers 5001
        // from the local token lookup — the (unreachable) API base
        // is never contacted. Same pattern as the no-token send
        // assertion in the contract tests below.
        let dir = tempfile::tempdir().expect("tempdir");
        let adapter = SlackAdapter::new(
            dir.path().to_path_buf(),
            "http://127.0.0.1:1".to_string(),
        );
        let resp = adapter
            .act(
                Some(ChannelAddress::new(
                    "slack",
                    "default",
                    "C123",
                    ConversationKind::Channel,
                )),
                ChannelAction::HistoryList { before: None, limit: None },
            )
            .await;
        assert_eq!(resp.status, ActionStatus::Failed);
        assert_eq!(resp.retcode, 5001);
    }

    #[tokio::test]
    async fn act_send_threaded_posts_thread_ts_to_bare_channel() {
        let (base, handle) = mock_server(200, r#"{"ok":true,"channel":"C123","ts":"2.3"}"#).await;
        let dir = tempfile::tempdir().expect("tempdir");
        seed_slack(dir.path(), Some("xapp-TESTTOKEN"));
        let adapter = SlackAdapter::new(dir.path().to_path_buf(), base);
        let mut address = ChannelAddress::new(
            "slack",
            "default",
            "C123:1699999999.000200",
            ConversationKind::Thread,
        );
        address.thread_id = Some("1699999999.000200".to_string());
        let resp = adapter
            .act(
                Some(address),
                ChannelAction::MessageSend {
                    content: MessageContent::text("in thread"),
                },
            )
            .await;
        assert_eq!(resp.status, ActionStatus::Ok);
        assert_eq!(resp.data["message_id"], "2.3");
        let reqs = handle.await.expect("server task");
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].contains(r#""channel":"C123""#), "req: {}", reqs[0]);
        assert!(
            reqs[0].contains(r#""thread_ts":"1699999999.000200""#),
            "req: {}",
            reqs[0]
        );
        // The token travels ONLY in the Authorization header —
        // never in the request body.
        let body = reqs[0].split("\r\n\r\n").nth(1).unwrap_or("");
        assert!(!body.contains("TESTTOKEN"), "token must not leak into the body: {body}");
        assert!(
            reqs[0].to_lowercase().contains("authorization: bearer "),
            "req: {}",
            reqs[0]
        );
    }

    #[tokio::test]
    async fn act_send_bare_uses_legacy_shape_without_thread_ts() {
        let (base, handle) = mock_server(200, r#"{"ok":true,"channel":"C123","ts":"2.4"}"#).await;
        let dir = tempfile::tempdir().expect("tempdir");
        seed_slack(dir.path(), Some("xapp-TESTTOKEN"));
        let adapter = SlackAdapter::new(dir.path().to_path_buf(), base);
        let resp = adapter
            .act(
                Some(ChannelAddress::new(
                    "slack",
                    "default",
                    "C123",
                    ConversationKind::Channel,
                )),
                ChannelAction::MessageSend {
                    content: MessageContent::text("a & b"),
                },
            )
            .await;
        assert_eq!(resp.status, ActionStatus::Ok);
        let reqs = handle.await.expect("server task");
        assert!(!reqs[0].contains("thread_ts"), "req: {}", reqs[0]);
        // Outbound text is Slack-escaped.
        assert!(reqs[0].contains("a &amp; b"), "req: {}", reqs[0]);
    }

    #[tokio::test]
    async fn act_react_posts_reactions_add() {
        let (base, handle) = mock_server(200, r#"{"ok":true}"#).await;
        let dir = tempfile::tempdir().expect("tempdir");
        seed_slack(dir.path(), Some("xapp-TESTTOKEN"));
        let adapter = SlackAdapter::new(dir.path().to_path_buf(), base);
        let resp = adapter
            .act(
                Some(ChannelAddress::new(
                    "slack",
                    "default",
                    "C123",
                    ConversationKind::Channel,
                )),
                ChannelAction::MessageReact {
                    message_id: "1700000000.000100".to_string(),
                    emoji: "thumbsup".to_string(),
                },
            )
            .await;
        assert_eq!(resp.status, ActionStatus::Ok);
        let reqs = handle.await.expect("server task");
        assert!(reqs[0].starts_with("POST /reactions.add "), "req: {}", reqs[0]);
        assert!(reqs[0].contains(r#""name":"thumbsup""#), "req: {}", reqs[0]);
    }

    // -- Manifest / capability drift guard ------------------------------

    #[test]
    fn manifest_capabilities_match_builtin_table() {
        let adapter = SlackAdapter::new(
            PathBuf::from("/nonexistent"),
            "http://127.0.0.1:1".to_string(),
        );
        let manifest = adapter.manifest();
        assert_eq!(manifest.id, "slack");
        assert_eq!(manifest.kind, ManifestKind::Builtin);
        assert_eq!(manifest.world, ChannelWorld::Business);
        assert_eq!(
            manifest.capabilities,
            builtin_capabilities("slack").expect("builtin table")
        );
        // The §5.2 Slack row, pinned cell by cell.
        let caps = &manifest.capabilities;
        assert_eq!(caps.max_text_len, Some(4000));
        assert_eq!(caps.segments.mention, super::super::model::Support::Degraded);
        assert_eq!(caps.segments.reply, super::super::model::Support::Degraded);
        assert_eq!(caps.segments.sticker, super::super::model::Support::Unsupported);
        assert!(!caps.typing);
        assert_eq!(caps.edit, super::super::model::Support::Native);
        assert_eq!(caps.delete_for_everyone, super::super::model::Support::Native);
        assert_eq!(
            caps.reactions,
            super::super::model::ReactionSupport::Any
        );
        assert_eq!(
            caps.history_backfill,
            super::super::model::Support::Degraded
        );
    }

    #[test]
    fn manifest_actions_events_and_login_flow_are_exact() {
        let manifest = slack_manifest();
        assert_eq!(
            manifest.actions,
            vec![
                "message.send", "message.edit", "message.delete", "message.react",
                "message.unreact", "user.get", "account.status", "history.list",
            ]
        );
        assert_eq!(
            manifest.events,
            vec![
                "message.created", "message.edited", "message.deleted",
                "reaction.added", "reaction.removed",
            ]
        );
        assert_eq!(manifest.login_flows.len(), 1);
        assert_eq!(manifest.login_flows[0].id, "token");
        assert_eq!(manifest.login_flows[0].label_i18n, "loginFlow.tokenTitle");
        assert_eq!(
            manifest.login_flows[0].steps,
            vec![
                "external_instructions:create-app",
                "user_input:bot_token",
                "user_input:app_token",
                "display_and_wait:verify-and-socket",
            ]
        );
    }

    // -- No-token contract ----------------------------------------------

    #[tokio::test]
    async fn no_stored_tokens_connect_test_and_subscribe_fail_fast() {
        let dir = tempfile::tempdir().expect("tempdir");
        let adapter = SlackAdapter::new(
            dir.path().to_path_buf(),
            "http://127.0.0.1:1".to_string(),
        );
        assert!(adapter.connect("default").await.is_err());
        assert!(adapter.test("default").await.is_err());
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            adapter.subscribe("default", EventSink::new(tx)),
        )
        .await
        .expect("subscribe returns in time");
        assert!(result.is_err());
        // act without a token fails honestly (5001), never panics.
        let resp = adapter
            .act(
                Some(ChannelAddress::new(
                    "slack",
                    "default",
                    "C123",
                    ConversationKind::Channel,
                )),
                ChannelAction::MessageSend {
                    content: MessageContent::text("hi"),
                },
            )
            .await;
        assert_eq!(resp.status, ActionStatus::Failed);
        assert_eq!(resp.retcode, 5001);
        // Logout is unsupported (4001), token or not.
        let resp = adapter.act(None, ChannelAction::AccountLogout).await;
        assert_eq!(resp.status, ActionStatus::Unsupported);
        assert_eq!(resp.retcode, 4001);
    }

    #[tokio::test]
    async fn subscribe_without_app_token_fails_fast() {
        // Bot token present, app token missing: subscribe must Err
        // immediately (the runner's not-live → legacy fallback
        // signal), without any network call.
        let dir = tempfile::tempdir().expect("tempdir");
        seed_slack(dir.path(), None);
        let adapter = SlackAdapter::new(
            dir.path().to_path_buf(),
            "http://127.0.0.1:1".to_string(),
        );
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            adapter.subscribe("default", EventSink::new(tx)),
        )
        .await
        .expect("subscribe returns in time");
        let err = result.expect_err("missing app token must fail");
        assert!(
            err.message.contains("app token"),
            "err should name the missing token kind: {}",
            err.message
        );
        assert!(!err.message.contains("TESTTOKEN"));
    }

    #[tokio::test]
    async fn subscribe_without_bot_token_fails_fast_even_with_app_token() {
        // A stored file whose token is empty does not resolve via
        // the shared loader (non-empty-token rule) → stored() Err.
        let dir = tempfile::tempdir().expect("tempdir");
        let channels = dir.path().join("channels");
        std::fs::create_dir_all(&channels).expect("channels dir");
        std::fs::write(
            channels.join("slack.json"),
            r#"{"token":"","connected_at":"2026-10-28T00:00:00","secrets":{"app_token":"xapp-TESTTOKEN"}}"#,
        )
        .expect("write slack.json");
        let adapter = SlackAdapter::new(
            dir.path().to_path_buf(),
            "http://127.0.0.1:1".to_string(),
        );
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            adapter.subscribe("default", EventSink::new(tx)),
        )
        .await
        .expect("subscribe returns in time");
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn connect_and_test_against_mock_verify() {
        // connect() and test() each verify once = two requests.
        let (base, _handle) = mock_server_n(
            200,
            r#"{"ok":true,"user_id":"UBOT","team":"Team","bot_id":"BBOT"}"#,
            2,
        )
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        seed_slack(dir.path(), Some("xapp-TESTTOKEN"));
        let adapter = SlackAdapter::new(dir.path().to_path_buf(), base);
        adapter.connect("default").await.expect("connect");
        let info = adapter.test("default").await.expect("test");
        assert_eq!(info.platform_user_id, "UBOT");
        assert_eq!(info.display_name.as_deref(), Some("Team"));
        // Typing is unsupported locally once a token exists.
        let resp = adapter
            .act(
                Some(ChannelAddress::new(
                    "slack",
                    "default",
                    "C123",
                    ConversationKind::Channel,
                )),
                ChannelAction::TypingStart,
            )
            .await;
        assert_eq!(resp.status, ActionStatus::Unsupported);
        assert_eq!(resp.retcode, 4001);
    }
}
