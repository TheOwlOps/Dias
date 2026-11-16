//! Discord gateway adapter (BBP P3): an IN-CORE [`ChannelAdapter`]
//! over a serenity gateway connection, added beside — never instead
//! of — the legacy REST-poll path in [`super::discord`].
//!
//! ## Dual-stack shape (Amendment A)
//!
//! The legacy Discord path (REST verify/send in `discord.rs` plus
//! the runner's per-channel REST poll) is untouched and remains the
//! fallback. This adapter is registered in registry v2 under
//! `"discord"` (see `server::defaults`), which makes it:
//!
//! - the PREFERRED SEND path: the runner's `send_reply` consults
//!   registry v2 first and falls back to the legacy send whenever
//!   this adapter is absent, fails, or reports `unsupported` — so
//!   every `act` failure below is an honest `Failed`/`Unsupported`,
//!   never a swallowed success;
//! - the PREFERRED INGRESS path: the runner spawns `subscribe`
//!   (serenity gateway) and, while the subscription is live, skips
//!   the legacy poll for that cycle (poll cursors untouched). When
//!   `subscribe` has exited — the no-token fast-fail is the designed
//!   case — the runner falls through to the legacy poll verbatim.
//!
//! ## Setup (bot token + privileged intent)
//!
//! 1. Create an application + bot in the Discord developer portal
//!    and copy the BOT TOKEN. Connect it in Boom exactly like the
//!    legacy path (the token lands in
//!    `$BOOM_HOME/channels/discord.json`); this adapter re-reads
//!    that same `StoredChannel` file at call time and never caches
//!    or logs the token.
//! 2. Under the bot's "Privileged Gateway Intents", enable
//!    **Message Content**. Without it Discord delivers guild
//!    messages with EMPTY content (no text, and mentions/attachments
//!    metadata stripped in the same way) — the bot then appears to
//!    ignore every guild message while DMs and direct mentions
//!    still work. The adapter detects that exact signature (a guild
//!    message with empty content and no attachments/embeds/
//!    stickers), counts occurrences, and logs the fix once per
//!    subscription session. DMs are exempt: DM content is not gated
//!    by the intent.
//! 3. Invite the bot to a guild with the usual bot invite URL
//!    (scopes `bot`, message permissions) — the manifest's login
//!    flow ends in a `display_and_wait:invite` step for this.
//!
//! ## v1 scope
//!
//! Guild text channels + DMs; threads are conversations OF THEIR
//! PARENT channel (`conversation_id` = parent channel id,
//! `thread_id` = the thread's own channel id — a Discord thread id
//! IS a channel id, so REST actions address threads directly).
//! No voice. Typing/presence envelopes are NOT emitted (no consumer
//! exists yet); the capability row's `presence` is therefore
//! `false` — it records what this adapter delivers, not the
//! gateway platform's theoretical support (P7 correction).
//!
//! ## Deliberate non-goals / parity notes
//!
//! - Message LENGTH: the adapter neither chunks nor truncates.
//!   Chunking at the declared `max_text_len` (2000) is the runner's
//!   job (a later phase); the legacy `send_text` also passes text
//!   through and surfaces Discord's error, so an over-long send
//!   fails identically on both stacks.
//! - Embeds are ignored inbound in v1 (they carry no user text the
//!   harness can act on beyond what plain-text rendering would
//!   invent).
//! - Role/channel mention markup (`<@&…>`, `<#…>`) stays literal
//!   text inbound; only USER mentions are carved into `Mention`
//!   segments (the model's mention segment is user-shaped).
//! - DM addressing: for DMs `conversation_id` is the DM CHANNEL id
//!   (the legacy poll path's `chat_id` semantics), NOT the peer's
//!   user id as design §3.2 phrases it generically. This supersedes
//!   §3.2 for Discord on purpose: it keeps gateway-ingested
//!   conversations resolving to the same session keys the legacy
//!   poll already produced (Amendment A dual-read continuity), and
//!   a DM channel id is directly addressable by the REST API.
//! - Thread cache miss: when serenity's cache cannot resolve a
//!   channel's parent (e.g. the guild was not cached yet), a thread
//!   message falls back to `Channel` kind with the thread's own id
//!   as the conversation — the message is delivered, addressed at
//!   the thread itself, rather than dropped.
//! - Logging: boom-core has no `tracing`/`log` dependency and
//!   adapters hold no `AppState` (so no `api_log` sink is reachable
//!   from here); state transitions are logged with `eprintln!`
//!   under a `[boom-core]` prefix, the same sink `defaults.rs`
//!   uses, and only on transitions — never per retry.

use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use async_trait::async_trait;
use base64::Engine;
use serde_json::json;
use serenity::{
    builder::{CreateAttachment, CreateMessage, EditMessage},
    client::{Context, EventHandler},
    gateway::GatewayError,
    http::HttpError,
    model::{
        channel::{Channel, ChannelType, Message, MessageType, Reaction, ReactionType},
        event::MessageUpdateEvent,
        gateway::{GatewayIntents, Ready},
        id::{ChannelId, EmojiId, GuildId, MessageId, StickerId, UserId},
    },
};

use crate::server::state::{now_iso, ChannelError};

use super::{
    discord,
    load_stored_channel_from,
    model::{
        builtin_capabilities, ActionResponse, Actor, ChannelAction, ChannelAddress,
        ChannelManifest, ChannelMessage, ChannelWorld, ConversationKind, EventEnvelope,
        EventKind, LoginFlow, ManifestKind, ManifestRuntime, ManifestTransport, MediaRef,
        MediaSource, MessageContent, MessageSegment,
    },
    StoredChannel,
};
use crate::server::channels::adapter::{AccountInfo, ChannelAdapter, EventSink};

// ---------------------------------------------------------------------------
// Intents (Deliverable 3)
// ---------------------------------------------------------------------------

/// The gateway intents this adapter requests — and no more:
///
/// - `GUILD_MESSAGES` / `DIRECT_MESSAGES`: message create/update/
///   delete in guilds and DMs (the v1 ingress surface).
/// - `GUILD_MESSAGE_REACTIONS` / `DIRECT_MESSAGE_REACTIONS`:
///   reaction add/remove envelopes.
/// - `MESSAGE_CONTENT` (PRIVILEGED): without it, guild message
///   content arrives empty — see the module docs. The owner must
///   enable it in the developer portal.
/// - `GUILDS` (non-privileged): serenity needs it to receive guild/
///   channel create payloads that populate the CACHE, and thread-
///   parent resolution reads the parent channel from that cache
///   (`Guild::channels`). Without it every thread would take the
///   documented cache-miss fallback.
///
/// Deliberately NOT requested: `GUILD_MEMBERS` and
/// `GUILD_PRESENCES` are privileged and v1 needs neither. The
/// capability row's `presence` is `false` (P7 correction): the
/// Discord gateway platform exposes presence, but this adapter
/// emits no Presence envelopes and no consumer exists — the row
/// records what the adapter delivers, so it stays false until a
/// presence pipeline actually lands.
pub fn discord_intents() -> GatewayIntents {
    GatewayIntents::GUILD_MESSAGES
        | GatewayIntents::DIRECT_MESSAGES
        | GatewayIntents::GUILD_MESSAGE_REACTIONS
        | GatewayIntents::DIRECT_MESSAGE_REACTIONS
        | GatewayIntents::MESSAGE_CONTENT
        | GatewayIntents::GUILDS
}

// ---------------------------------------------------------------------------
// Manifest
// ---------------------------------------------------------------------------

/// The builtin manifest for the Discord gateway adapter (§8),
/// capabilities from the §5.2 table via [`builtin_capabilities`] —
/// the table is the contract; a drift-guard test pins the two
/// equal.
///
/// Login flow: Discord's connect is a token paste like Telegram's,
/// preceded by an external step (enabling the privileged
/// MESSAGE_CONTENT intent in the developer portal — it cannot be
/// done from inside Boom) and followed by inviting the bot to a
/// guild. `label_i18n` reuses `loginFlow.tokenTitle`: it is the
/// only token-flow key that exists (Telegram's manifest uses it
/// for the same paste-a-token flow); the other existing keys
/// (`loginFlow.qrTitle`, `loginFlow.pairingTitle`) describe the
/// Zalo/WhatsApp QR flows and would be wrong here.
fn discord_manifest() -> ChannelManifest {
    ChannelManifest {
        manifest_version: 1,
        id: "discord".to_string(),
        display_name: "Discord".to_string(),
        kind: ManifestKind::Builtin,
        version: env!("CARGO_PKG_VERSION").to_string(),
        protocol_versions: vec![1],
        // An official Discord bot application (Bot API + gateway),
        // not a personal-account route.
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
        capabilities: builtin_capabilities("discord")
            .expect("discord has a builtin capability table"),
        login_flows: vec![LoginFlow {
            id: "token".to_string(),
            label_i18n: "loginFlow.tokenTitle".to_string(),
            steps: vec![
                "external_instructions:message-content-intent".to_string(),
                "user_input:token".to_string(),
                "display_and_wait:invite".to_string(),
            ],
        }],
        // Exactly the actions `act` implements (account.logout is
        // answered `unsupported` by the catch-all arm, like
        // Telegram's typing actions, and is therefore not listed).
        actions: [
            "message.send",
            "message.edit",
            "message.delete",
            "message.react",
            "message.unreact",
            "typing.start",
            "typing.stop",
            "conversation.get",
            "conversation.members",
            "user.get",
            "history.list",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
        // Exactly the event kinds the gateway handler emits.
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
// Shared gateway state + the MESSAGE_CONTENT intent hint
// ---------------------------------------------------------------------------

/// Counts guild messages that arrived with the empty-content
/// signature of a disabled MESSAGE_CONTENT intent (see module
/// docs). Shared between the (pure) inbound mapper — which notes
/// occurrences — and the gateway handler — which logs the fix
/// once, when the first occurrence is noted.
#[derive(Debug, Default)]
pub struct IntentHint {
    count: AtomicUsize,
}

impl IntentHint {
    /// Record one signature occurrence; returns the new total.
    pub fn note(&self) -> usize {
        self.count.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    pub fn flagged(&self) -> bool {
        self.count() > 0
    }
}

/// Per-subscription shared state: the bot's own user id (learned
/// at `Ready`, used to self-filter), whether a `Ready` was ever
/// seen (a connection that reached Ready resets the retry
/// backoff), and the intent hint counter.
#[derive(Default)]
struct GatewayState {
    bot_user_id: Mutex<Option<UserId>>,
    ready_seen: AtomicBool,
    hint: Arc<IntentHint>,
    hint_logged: AtomicBool,
}

impl GatewayState {
    fn bot_user_id(&self) -> Option<UserId> {
        self.bot_user_id.lock().ok().and_then(|g| *g)
    }

    fn set_bot_user_id(&self, id: UserId) {
        if let Ok(mut g) = self.bot_user_id.lock() {
            *g = Some(id);
        }
    }

    /// Build the mapping context for one message from cache state.
    fn mapping_ctx(&self, thread_parent: Option<ChannelId>) -> MappingCtx {
        MappingCtx {
            bot_user_id: self.bot_user_id(),
            thread_parent,
            account_id: "default".to_string(),
            intent_hint: Some(self.hint.clone()),
        }
    }
}

// ---------------------------------------------------------------------------
// Inbound mapping (pure): serenity Message -> ChannelMessage / envelope
// ---------------------------------------------------------------------------

/// Inputs the pure inbound mapper needs beyond the message itself.
///
/// - `bot_user_id`: the bot's own id (self-filter); `None` disables
///   the filter (history backfill maps the bot's own messages too).
/// - `thread_parent`: when the message's channel is a thread, its
///   parent channel id, resolved by the caller from serenity's
///   cache; `None` = not a thread, or cache miss (documented
///   fallback in the module docs).
/// - `intent_hint`: when `Some`, empty-content guild messages (the
///   MESSAGE_CONTENT-off signature) are counted. History mapping
///   passes `None`: REST history is not intent-gated, so an empty
///   history message is just an empty message.
#[derive(Clone, Default)]
pub struct MappingCtx {
    pub bot_user_id: Option<UserId>,
    pub thread_parent: Option<ChannelId>,
    pub account_id: String,
    pub intent_hint: Option<Arc<IntentHint>>,
}

impl MappingCtx {
    pub fn new(bot_user_id: Option<UserId>) -> Self {
        Self {
            bot_user_id,
            thread_parent: None,
            account_id: "default".to_string(),
            intent_hint: None,
        }
    }
}

/// The address for one Discord channel reference, shared by the
/// message mapper, the delete/reaction envelope builders, and the
/// history path. `guild_id` present → guild conversation (or a
/// thread of `thread_parent`); absent → DM, addressed by its DM
/// channel id (see the module docs for why).
fn discord_address(
    account_id: &str,
    channel_id: ChannelId,
    guild_id: Option<GuildId>,
    thread_parent: Option<ChannelId>,
) -> ChannelAddress {
    match guild_id {
        None => ChannelAddress::new(
            "discord",
            account_id,
            channel_id.to_string(),
            ConversationKind::Direct,
        ),
        Some(_) => match thread_parent {
            Some(parent) => {
                let mut addr = ChannelAddress::new(
                    "discord",
                    account_id,
                    parent.to_string(),
                    ConversationKind::Thread,
                );
                addr.thread_id = Some(channel_id.to_string());
                addr
            }
            None => ChannelAddress::new(
                "discord",
                account_id,
                channel_id.to_string(),
                ConversationKind::Channel,
            ),
        },
    }
}

/// Carve user mentions out of message content: `<@id>` / `<@!id>`
/// markup for users in `msg.mentions` becomes `Mention` segments,
/// the text between them stays `Text`. Role/channel markup is not
/// in `mentions` and stays literal (module docs).
fn carve_mentions(content: &str, mentions: &[serenity::model::user::User]) -> Vec<MessageSegment> {
    if content.is_empty() {
        return Vec::new();
    }
    // Every occurrence (start, end, user) of each mentioned user.
    let mut hits: Vec<(usize, usize, &serenity::model::user::User)> = Vec::new();
    for user in mentions {
        for pat in [format!("<@{}>", user.id), format!("<@!{}>", user.id)] {
            let mut from = 0;
            while let Some(pos) = content[from..].find(&pat) {
                let start = from + pos;
                hits.push((start, start + pat.len(), user));
                from = start + pat.len();
            }
        }
    }
    if hits.is_empty() {
        return vec![MessageSegment::Text {
            text: content.to_string(),
        }];
    }
    hits.sort_by_key(|(start, _, _)| *start);
    let mut segments = Vec::new();
    let mut cursor = 0;
    for (start, end, user) in hits {
        if start < cursor {
            continue; // overlapping duplicate pattern; first wins
        }
        if start > cursor {
            segments.push(MessageSegment::Text {
                text: content[cursor..start].to_string(),
            });
        }
        segments.push(MessageSegment::Mention {
            user_id: user.id.to_string(),
            display_name: Some(user_display_name(user)),
        });
        cursor = end;
    }
    if cursor < content.len() {
        segments.push(MessageSegment::Text {
            text: content[cursor..].to_string(),
        });
    }
    segments
}

/// The display label for a Discord user: global display name when
/// set, else the username.
fn user_display_name(user: &serenity::model::user::User) -> String {
    user.global_name.clone().unwrap_or_else(|| user.name.clone())
}

fn actor_from_user(user: &serenity::model::user::User) -> Actor {
    Actor {
        platform_user_id: user.id.to_string(),
        display_name: Some(user_display_name(user)),
        avatar_url: user.avatar_url(),
        // Serenity carries the platform bot flag on the same user
        // object (IDEA 2 review V1): wire it through so admission
        // classifies third-party bot authors on the gateway path
        // as bot-kind, exactly like the legacy poll path does via
        // `author.bot`. (The bot's OWN messages are filtered by id
        // in `channel_message_from` before this matters.)
        is_bot: user.bot,
    }
}

/// Map one serenity message into the BBP model. `None` = skip:
/// the bot's own message, a non-user message type (pins, joins,
/// boosts…), or a message with zero resulting segments (including
/// the MESSAGE_CONTENT-off signature, which is counted on
/// `ctx.intent_hint` instead).
///
/// Segment order: `Reply` first (when the message references
/// another), then the carved content, then attachments, then
/// stickers. Embeds are ignored in v1 (module docs).
pub fn channel_message_from(msg: &Message, ctx: &MappingCtx) -> Option<ChannelMessage> {
    if let Some(bot) = ctx.bot_user_id {
        if msg.author.id == bot {
            return None;
        }
    }
    if !matches!(msg.kind, MessageType::Regular | MessageType::InlineReply) {
        return None;
    }

    let mut segments: Vec<MessageSegment> = Vec::new();

    // (1) Reply: the reference leads, per the brief and §4.2's
    // quote-line rendering.
    let mut reply_to: Option<String> = None;
    let referenced_id = msg
        .message_reference
        .as_ref()
        .and_then(|r| r.message_id)
        .map(|id| id.to_string())
        .or_else(|| msg.referenced_message.as_ref().map(|m| m.id.to_string()));
    if let Some(ref_id) = referenced_id {
        let quote = msg.referenced_message.as_ref().and_then(|m| {
            if m.content.is_empty() {
                None
            } else {
                Some(Box::new(MessageContent::text(m.content.clone())))
            }
        });
        segments.push(MessageSegment::Reply {
            message_id: ref_id.clone(),
            quote,
        });
        reply_to = Some(ref_id);
    }

    // (2) Content with user mentions carved out.
    segments.extend(carve_mentions(&msg.content, &msg.mentions));

    // (3) Attachments by content type.
    for att in &msg.attachments {
        let media = MediaRef {
            name: Some(att.filename.clone()),
            mime: att.content_type.clone(),
            size: Some(u64::from(att.size)),
            sha256: None,
            source: MediaSource::Url {
                url: att.url.clone(),
            },
        };
        let mime = att.content_type.as_deref().unwrap_or("");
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

    // (4) Stickers.
    for sticker in &msg.sticker_items {
        segments.push(MessageSegment::Sticker {
            media: None,
            native_id: Some(sticker.id.to_string()),
            keyword: Some(sticker.name.clone()),
        });
    }

    if segments.is_empty() {
        // The privileged-intent signature: a GUILD message with
        // empty content and nothing else Discord would strip —
        // counted, never delivered (there is nothing to deliver).
        if msg.guild_id.is_some()
            && msg.content.is_empty()
            && msg.attachments.is_empty()
            && msg.embeds.is_empty()
            && msg.sticker_items.is_empty()
        {
            if let Some(hint) = &ctx.intent_hint {
                hint.note();
            }
        }
        return None;
    }

    let address = discord_address(
        &ctx.account_id,
        msg.channel_id,
        msg.guild_id,
        ctx.thread_parent,
    );
    Some(ChannelMessage {
        message_id: msg.id.to_string(),
        address,
        author: actor_from_user(&msg.author),
        content: MessageContent(segments),
        ts: msg.timestamp.to_rfc3339().unwrap_or_default(),
        edited_ts: msg
            .edited_timestamp
            .and_then(|t| t.to_rfc3339()),
        reply_to,
        raw: None,
    })
}

/// [`channel_message_from`] wrapped in an [`EventEnvelope`] of the
/// given kind (`MessageCreated` for gateway creates, `MessageEdited`
/// for updates). Event ids are `discord:<message_id>` for creates;
/// edits carry an `:edited` suffix so a create and its later edit
/// do not collide on the dedupe key.
pub fn envelope_from_message_kind(
    msg: &Message,
    ctx: &MappingCtx,
    kind: EventKind,
) -> Option<EventEnvelope> {
    let channel_msg = channel_message_from(msg, ctx)?;
    let event_id = match kind {
        EventKind::MessageEdited => format!("discord:{}:edited", msg.id),
        _ => format!("discord:{}", msg.id),
    };
    let mut envelope = EventEnvelope::new(
        event_id,
        if channel_msg.ts.is_empty() {
            now_iso()
        } else {
            channel_msg.ts.clone()
        },
        "discord",
        ctx.account_id.clone(),
        kind,
    );
    envelope.address = Some(channel_msg.address.clone());
    envelope.actor = Some(channel_msg.author.clone());
    envelope.message = Some(channel_msg);
    Some(envelope)
}

/// The gateway-create mapping: [`envelope_from_message_kind`] with
/// [`EventKind::MessageCreated`].
pub fn envelope_from_message(msg: &Message, ctx: &MappingCtx) -> Option<EventEnvelope> {
    envelope_from_message_kind(msg, ctx, EventKind::MessageCreated)
}

/// IMAGE PARITY with the legacy poll path: the legacy poller
/// resolves the first image attachment into inline bytes
/// (`InboundMessage.images`) because `ChannelMessage::to_inbound`
/// only projects `MediaSource::Inline` images — a Url-sourced
/// image would otherwise reach the harness as the literal text
/// `[image]` and the gateway path would regress image
/// understanding vs. the poll path. So the gateway/history paths
/// resolve the FIRST image segment's Url source into inline
/// base64 here, reusing the legacy `download_attachment` (same
/// 8 MB cap, no token — CDN urls are pre-signed). A failed
/// download degrades to the Url segment; it never fails the
/// message.
pub async fn resolve_first_image(message: &mut ChannelMessage) {
    // First pass (immutable): the first Url-sourced image's URL.
    let url = message.content.0.iter().find_map(|segment| match segment {
        MessageSegment::Image { media, .. } => match &media.source {
            MediaSource::Url { url } => Some(url.clone()),
            _ => None,
        },
        _ => None,
    });
    let Some(url) = url else {
        return;
    };
    let Ok(image) = discord::download_attachment(&url).await else {
        return; // degrade to the Url segment; never fail the message
    };
    // Second pass (mutable): swap that segment's source to Inline.
    for segment in message.content.0.iter_mut() {
        if let MessageSegment::Image { media, .. } = segment {
            if matches!(media.source, MediaSource::Url { .. }) {
                media.mime = Some(image.mime.clone());
                media.source = MediaSource::Inline {
                    data_base64: image.data_base64.clone(),
                };
                break;
            }
        }
    }
}

/// A tombstone message for events whose payload carries no full
/// message (deletes, reactions): the Zalo bridge's precedent —
/// an empty-content `ChannelMessage` with the target id and
/// address, the actor when known, ids also mirrored in
/// `envelope.data`.
fn tombstone(
    message_id: &str,
    address: ChannelAddress,
    actor: Option<Actor>,
    ts: &str,
) -> ChannelMessage {
    ChannelMessage {
        message_id: message_id.to_string(),
        address,
        author: actor.unwrap_or(Actor {
            platform_user_id: String::new(),
            display_name: None,
            avatar_url: None,
            is_bot: false,
        }),
        content: MessageContent(Vec::new()),
        ts: ts.to_string(),
        edited_ts: None,
        reply_to: None,
        raw: None,
    }
}

/// The wire string for a reaction emoji: the unicode char(s)
/// verbatim, or Discord's `<:name:id>` / `<a:name:id>` custom
/// markup (the same strings `act` parses back for react/unreact).
pub fn reaction_emoji_string(emoji: &ReactionType) -> String {
    match emoji {
        ReactionType::Unicode(s) => s.clone(),
        ReactionType::Custom {
            animated,
            id,
            name,
        } => {
            let name = name.as_deref().unwrap_or("");
            if *animated {
                format!("<a:{name}:{id}>")
            } else {
                format!("<:{name}:{id}>")
            }
        }
        // ReactionType is non-exhaustive upstream; any future
        // variant renders via its Display impl.
        other => other.to_string(),
    }
}

/// Map a gateway reaction (add or remove) into an envelope. The
/// actor is the reacting user when Discord provides the id; the
/// message payload is a tombstone (see [`tombstone`]).
pub fn envelope_from_reaction(
    reaction: &Reaction,
    added: bool,
    account_id: &str,
    thread_parent: Option<ChannelId>,
) -> EventEnvelope {
    let kind = if added {
        EventKind::ReactionAdded
    } else {
        EventKind::ReactionRemoved
    };
    let emoji = reaction_emoji_string(&reaction.emoji);
    let actor = reaction.user_id.map(|id| Actor {
        platform_user_id: id.to_string(),
        display_name: reaction
            .member
            .as_ref()
            .map(|m| user_display_name(&m.user)),
        avatar_url: None,
        // The member payload carries the reacting user when present.
        is_bot: reaction
            .member
            .as_ref()
            .map(|m| m.user.bot)
            .unwrap_or(false),
    });
    let address = discord_address(
        account_id,
        reaction.channel_id,
        reaction.guild_id,
        thread_parent,
    );
    let ts = now_iso();
    let user_part = actor
        .as_ref()
        .map(|a| a.platform_user_id.clone())
        .unwrap_or_else(|| "unknown".to_string());
    let mut envelope = EventEnvelope::new(
        format!(
            "discord:{}:reaction:{emoji}:{user_part}:{}",
            reaction.message_id,
            if added { "added" } else { "removed" }
        ),
        ts.clone(),
        "discord",
        account_id,
        kind,
    );
    envelope.address = Some(address.clone());
    envelope.actor = actor.clone();
    envelope.message = Some(tombstone(
        &reaction.message_id.to_string(),
        address,
        actor,
        &ts,
    ));
    envelope.data = json!({
        "emoji": emoji,
        "message_id": reaction.message_id.to_string(),
    });
    envelope
}

/// Map a gateway message-delete into an envelope (tombstone
/// payload, id mirrored in `data` — the Zalo precedent).
pub fn envelope_from_delete(
    channel_id: ChannelId,
    message_id: MessageId,
    guild_id: Option<GuildId>,
    account_id: &str,
    thread_parent: Option<ChannelId>,
) -> EventEnvelope {
    let address = discord_address(account_id, channel_id, guild_id, thread_parent);
    let ts = now_iso();
    let mut envelope = EventEnvelope::new(
        format!("discord:{message_id}:deleted"),
        ts.clone(),
        "discord",
        account_id,
        EventKind::MessageDeleted,
    );
    envelope.address = Some(address.clone());
    envelope.message = Some(tombstone(
        &message_id.to_string(),
        address,
        None,
        &ts,
    ));
    envelope.data = json!({ "message_id": message_id.to_string() });
    envelope
}

// ---------------------------------------------------------------------------
// Outbound mapping (pure): segments -> a send plan -> CreateMessage
// ---------------------------------------------------------------------------

/// One attachment in an outbound plan, before it is resolved
/// against a live `Http` (Url downloads) or the filesystem (Path).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutboundAttachment {
    Url(String),
    Inline { data_base64: String, name: Option<String> },
    Path(String),
    /// A platform-side handle. Only valid for stickers (handled as
    /// `sticker_ids` in the plan, never as an attachment); a media
    /// segment carrying one fails the send honestly so the
    /// dual-stack fallback can try the legacy text path.
    Native(String),
}

/// The pure result of mapping [`MessageContent`] for Discord:
/// everything [`build_create_message`] needs, nothing it doesn't.
/// Kept separate from the serenity builder so the mapping is
/// unit-testable without a network or a token.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutboundPlan {
    pub content: String,
    /// `(channel_id, message_id)` for the native message
    /// reference (a Discord reply). The referenced channel is the
    /// send target itself.
    pub reference: Option<(String, String)>,
    pub attachments: Vec<OutboundAttachment>,
    pub sticker_ids: Vec<String>,
}

/// Map message content to an [`OutboundPlan`] for the conversation
/// addressed by `address` (design §3.1: degrade, don't leak —
/// segments Discord cannot carry natively degrade to their
/// `plain_text()` rendering in the content instead of leaking
/// platform concepts upward):
///
/// - `Text` concatenates verbatim; `Mention` renders `<@user_id>`;
///   `Link` renders its URL.
/// - `Reply` sets the native message reference; the quoted text is
///   NOT inlined (the reference replaces it, clients render the
///   original). Body segments still send normally.
/// - `Image`/`Voice`/`Video`/`File` become attachments by source
///   (voice as a file attachment IS the capability table's
///   `Degraded` for voice). An image caption is appended to the
///   content (Discord attachments have no caption field).
/// - `Sticker` with a parseable native id sends by sticker id;
///   otherwise it degrades to its keyword/name as text.
/// - `Face` degrades to its name/text rendering (the table's
///   `Degraded`); `Location`/`Contact`/`Poke`/`Forward` degrade to
///   their `plain_text()` rendering.
pub fn build_outbound(content: &MessageContent, address: &ChannelAddress) -> OutboundPlan {
    let mut plan = OutboundPlan::default();
    // Degraded chunks are separated from preceding text with one
    // space so "hi" + sticker "wave" does not garble into
    // "hiwave"; native chunks (Text/Mention/Link) concatenate
    // exactly like the inbound carving produced them.
    let push_degraded = |plan: &mut OutboundPlan, chunk: &str| {
        if chunk.is_empty() {
            return;
        }
        if !plan.content.is_empty() && !plan.content.ends_with(char::is_whitespace) {
            plan.content.push(' ');
        }
        plan.content.push_str(chunk);
    };
    for segment in &content.0 {
        match segment {
            MessageSegment::Text { text } => plan.content.push_str(text),
            MessageSegment::Mention { user_id, .. } => {
                plan.content.push_str(&format!("<@{user_id}>"))
            }
            MessageSegment::Link { url, .. } => plan.content.push_str(url),
            MessageSegment::Reply { message_id, .. } => {
                if plan.reference.is_none() {
                    let channel = address
                        .thread_id
                        .clone()
                        .unwrap_or_else(|| address.conversation_id.clone());
                    plan.reference = Some((channel, message_id.clone()));
                }
            }
            MessageSegment::Image { media, caption } => {
                plan.attachments.push(attachment_from_media(media));
                if let Some(caption) = caption {
                    if !caption.is_empty() {
                        push_degraded(&mut plan, caption);
                    }
                }
            }
            MessageSegment::Voice { media, .. }
            | MessageSegment::Video { media, .. }
            | MessageSegment::File { media } => {
                plan.attachments.push(attachment_from_media(media));
            }
            MessageSegment::Sticker {
                native_id,
                keyword,
                media,
            } => {
                let sent_by_id = native_id
                    .as_deref()
                    .filter(|id| id.trim().parse::<u64>().is_ok_and(|n| n > 0))
                    .map(|id| plan.sticker_ids.push(id.trim().to_string()))
                    .is_some();
                if !sent_by_id {
                    let label = keyword
                        .clone()
                        .or_else(|| media.as_ref().and_then(|m| m.name.clone()));
                    if let Some(label) = label {
                        push_degraded(&mut plan, &label);
                    }
                }
            }
            MessageSegment::Face { .. }
            | MessageSegment::Location { .. }
            | MessageSegment::Contact { .. }
            | MessageSegment::Poke { .. }
            | MessageSegment::Forward { .. } => {
                let rendered =
                    MessageContent(vec![segment.clone()]).plain_text();
                push_degraded(&mut plan, &rendered);
            }
        }
    }
    plan
}

fn attachment_from_media(media: &MediaRef) -> OutboundAttachment {
    match &media.source {
        MediaSource::Url { url } => OutboundAttachment::Url(url.clone()),
        MediaSource::Inline { data_base64 } => OutboundAttachment::Inline {
            data_base64: data_base64.clone(),
            name: media.name.clone(),
        },
        MediaSource::Path { path } => OutboundAttachment::Path(path.clone()),
        MediaSource::Native { native_id } => OutboundAttachment::Native(native_id.clone()),
    }
}

/// Parse the snowflake in a string id (`"123"` → the typed id).
/// Zero and non-numeric input are rejected: snowflakes are
/// non-zero u64s and serenity's typed ids wrap `NonZeroU64`.
fn parse_id<T>(raw: &str, make: fn(u64) -> T) -> Option<T> {
    raw.trim().parse::<u64>().ok().filter(|n| *n > 0).map(make)
}

fn channel_id_of(raw: &str) -> Option<ChannelId> {
    parse_id(raw, ChannelId::new)
}

fn message_id_of(raw: &str) -> Option<MessageId> {
    parse_id(raw, MessageId::new)
}

fn user_id_of(raw: &str) -> Option<UserId> {
    parse_id(raw, UserId::new)
}

/// The channel a REST action addresses: the thread id when the
/// address carries one (a thread id IS a channel id), else the
/// conversation id (a guild channel id, or the DM channel id).
fn target_channel_id(address: &ChannelAddress) -> Option<ChannelId> {
    let raw = address
        .thread_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(address.conversation_id.as_str());
    channel_id_of(raw)
}

/// The `safePath` rule for `MediaSource::Path` attachments
/// (model §4.1): the path — absolute, or relative to the Boom
/// home — must canonicalize to a location UNDER the Boom home
/// (`base_dir` is the Boom home this adapter was constructed
/// with). Returns the canonical path when it is inside.
pub fn resolve_path_under_home(base_dir: &Path, raw: &str) -> Option<PathBuf> {
    let candidate = {
        let p = Path::new(raw);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            base_dir.join(p)
        }
    };
    let home = base_dir.canonicalize().ok()?;
    let resolved = candidate.canonicalize().ok()?;
    if resolved.starts_with(&home) {
        Some(resolved)
    } else {
        None
    }
}

/// Parse an emoji string for react/unreact: a plain unicode emoji
/// stays `Unicode`; Discord custom markup `<:name:id>` /
/// `<a:name:id>` becomes `Custom` (animated for the `a` form).
/// Anything that does not parse as custom markup is treated as a
/// unicode emoji verbatim — Discord validates it server-side.
pub fn parse_reaction_type(emoji: &str) -> ReactionType {
    let trimmed = emoji.trim();
    if let Some(inner) = trimmed.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
        let (animated, body) = if let Some(rest) = inner.strip_prefix("a:") {
            (true, rest)
        } else if let Some(rest) = inner.strip_prefix(':') {
            (false, rest)
        } else {
            (false, inner)
        };
        if let Some((name, id)) = body.rsplit_once(':') {
            if let Some(emoji_id) = parse_id(id, EmojiId::new) {
                return ReactionType::Custom {
                    animated,
                    id: emoji_id,
                    name: Some(name.to_string()),
                };
            }
        }
    }
    ReactionType::Unicode(trimmed.to_string())
}

/// Resolve an [`OutboundPlan`] into a serenity [`CreateMessage`]:
/// Url attachments are downloaded via serenity's own helper,
/// inline base64 is decoded, `Path` attachments must pass
/// [`resolve_path_under_home`]. `Err` strings never contain the
/// token (no request data is formatted into them).
pub async fn build_create_message(
    plan: &OutboundPlan,
    http: &serenity::http::Http,
    base_dir: &Path,
) -> Result<CreateMessage, String> {
    let mut builder = CreateMessage::new();
    if !plan.content.is_empty() {
        builder = builder.content(plan.content.clone());
    }
    if let Some((channel_raw, message_raw)) = &plan.reference {
        if let (Some(ch), Some(m)) = (channel_id_of(channel_raw), message_id_of(message_raw)) {
            builder = builder.reference_message((ch, m));
        }
    }
    for sticker_raw in &plan.sticker_ids {
        if let Some(id) = parse_id(sticker_raw, StickerId::new) {
            builder = builder.add_sticker_id(id);
        }
    }
    for attachment in &plan.attachments {
        let file = match attachment {
            OutboundAttachment::Url(url) => CreateAttachment::url(http, url)
                .await
                .map_err(|_| "failed to download attachment from its URL".to_string())?,
            OutboundAttachment::Inline { data_base64, name } => {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data_base64)
                    .map_err(|_| "attachment data is not valid base64".to_string())?;
                CreateAttachment::bytes(
                    bytes,
                    name.clone().unwrap_or_else(|| "file".to_string()),
                )
            }
            OutboundAttachment::Path(raw) => {
                let resolved = resolve_path_under_home(base_dir, raw).ok_or_else(|| {
                    "attachment path must resolve under the Boom home directory".to_string()
                })?;
                CreateAttachment::path(&resolved)
                    .await
                    .map_err(|_| "failed to read attachment file".to_string())?
            }
            OutboundAttachment::Native(_) => {
                return Err(
                    "native media handles can only be sent as stickers".to_string()
                );
            }
        };
        builder = builder.add_file(file);
    }
    Ok(builder)
}

// ---------------------------------------------------------------------------
// The adapter
// ---------------------------------------------------------------------------

/// In-core Discord adapter: gateway ingress via serenity +
/// REST actions via serenity's `Http`, over the SAME
/// `StoredChannel` credential the legacy registry reads.
///
/// Credential resolution mirrors [`super::adapter::TelegramAdapter`]
/// exactly: constructed with the Boom home dir and the Discord API
/// base (`discord::API_BASE`), and the stored token is re-read at
/// CALL time via [`load_stored_channel_from`] — never cached,
/// never logged (the token only ever travels in the
/// `Authorization: Bot …` header / serenity's client internals;
/// error strings in this module are built without it).
pub struct DiscordAdapter {
    base_dir: PathBuf,
    api_base: String,
    manifest: ChannelManifest,
}

impl DiscordAdapter {
    pub fn new(base_dir: PathBuf, api_base: String) -> Self {
        Self {
            base_dir,
            api_base,
            manifest: discord_manifest(),
        }
    }

    /// Load the stored Discord credential at call time. Same error
    /// shape as the Telegram adapter's `stored`.
    fn stored(&self) -> Result<StoredChannel, ChannelError> {
        load_stored_channel_from(&self.base_dir, "discord").ok_or_else(|| {
            ChannelError::bad_request("Discord chưa được kết nối — hãy connect trước")
        })
    }

    fn token(&self) -> Result<String, ChannelError> {
        Ok(self.stored()?.token)
    }
}

/// Whether a serenity client error is a CONFIGURATION failure
/// (bad token, disallowed/unset privileged intents): retrying can
/// never fix it, so `subscribe` returns `Err` and the runner falls
/// back to the legacy poll. Everything else is transient.
fn fatal_gateway_error(err: &serenity::Error) -> Option<&'static str> {
    match err {
        serenity::Error::Http(http_err) => match http_err {
            HttpError::UnsuccessfulRequest(resp) if resp.status_code.as_u16() == 401 => {
                Some("Discord rejected the bot token (HTTP 401)")
            }
            _ => None,
        },
        serenity::Error::Gateway(gateway_err) => match gateway_err {
            GatewayError::InvalidAuthentication | GatewayError::NoAuthentication => {
                Some("Discord rejected the bot token at gateway identify")
            }
            GatewayError::DisallowedGatewayIntents | GatewayError::InvalidGatewayIntents => {
                Some(
                    "Discord refused the requested gateway intents — enable the \
                     privileged MESSAGE_CONTENT intent for this bot in the \
                     Discord developer portal",
                )
            }
            _ => None,
        },
        _ => None,
    }
}

#[async_trait]
impl ChannelAdapter for DiscordAdapter {
    fn manifest(&self) -> &ChannelManifest {
        &self.manifest
    }

    /// Verify the stored credential live (`GET /users/@me` via the
    /// legacy free function — the same call the legacy connect
    /// makes). Persistence stays the legacy registry's job.
    async fn connect(&self, _account_id: &str) -> Result<(), ChannelError> {
        let token = self.token()?;
        discord::verify_token(&self.api_base, &token)
            .await
            .map_err(ChannelError::upstream)?;
        Ok(())
    }

    /// No-op: the adapter holds no per-account state; the serenity
    /// client lifecycle lives entirely inside `subscribe`, and
    /// credential removal stays the legacy registry's job
    /// (Telegram precedent).
    async fn disconnect(&self, _account_id: &str) -> Result<(), ChannelError> {
        Ok(())
    }

    async fn test(&self, _account_id: &str) -> Result<AccountInfo, ChannelError> {
        let token = self.token()?;
        let identity = discord::verify_token(&self.api_base, &token)
            .await
            .map_err(ChannelError::upstream)?;
        let display_name = identity
            .display_name
            .clone()
            .or_else(|| {
                if identity.username.is_empty() {
                    None
                } else {
                    Some(format!("@{}", identity.username))
                }
            });
        Ok(AccountInfo {
            platform_user_id: identity.id.clone(),
            display_name,
        })
    }

    /// The gateway subscription. Contract with the runner:
    ///
    /// - NO stored token → `Err` IMMEDIATELY (the runner reads an
    ///   exited subscription as "fall back to the legacy poll").
    /// - A token Discord rejects (REST verify 401, or a fatal
    ///   gateway identify/intents error) → `Err`, same reason.
    /// - Sink closed → shards shut down cleanly, `Ok(())`.
    /// - Anything else (network down, gateway drop beyond
    ///   serenity's own shard auto-reconnect) → retried INSIDE the
    ///   subscription with 5 s → 60 s backoff, logging only the
    ///   transition. This path never panics and never spams.
    async fn subscribe(&self, account_id: &str, sink: EventSink) -> Result<(), ChannelError> {
        // Fast-fail 1: no credential at all.
        let token = self.token()?;
        // Fast-fail 2: a credential Discord rejects is a config
        // error, not a transient outage — verify once over REST
        // (the injectable api_base keeps this mockable) before
        // opening any gateway connection.
        discord::verify_token(&self.api_base, &token)
            .await
            .map_err(ChannelError::upstream)?;

        let state = Arc::new(GatewayState::default());
        let mut backoff_secs: u64 = 5;
        loop {
            if sink.is_closed() {
                return Ok(());
            }
            match self
                .run_gateway_once(&token, account_id, &sink, state.clone())
                .await
            {
                GatewayRun::SinkClosed | GatewayRun::CleanExit => return Ok(()),
                GatewayRun::Fatal(message) => {
                    eprintln!("[boom-core] discord gateway: {message}");
                    return Err(ChannelError::upstream(message));
                }
                GatewayRun::Retry(reason) => {
                    if state.ready_seen.load(Ordering::SeqCst) {
                        // A connection that reached Ready resets
                        // the backoff: the next drop is a fresh
                        // incident, not a continuing failure.
                        backoff_secs = 5;
                        state.ready_seen.store(false, Ordering::SeqCst);
                    }
                    eprintln!(
                        "[boom-core] discord gateway: connection lost ({reason}); \
                         retrying in {backoff_secs}s"
                    );
                    // Interruptible backoff (500 ms ticks): a
                    // closed sink ends the subscription promptly
                    // instead of after the full sleep.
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
        if let ChannelAction::UserGet { platform_user_id } = &action {
            let token = match self.token() {
                Ok(t) => t,
                Err(e) => return ActionResponse::failed(echo, 5001, e.message),
            };
            let Some(user_id) = user_id_of(platform_user_id) else {
                return ActionResponse::failed(
                    echo,
                    2001,
                    format!("invalid discord user_id: {platform_user_id}"),
                );
            };
            let http = serenity::http::Http::new(&token);
            return match http.get_user(user_id).await {
                Ok(user) => ActionResponse::ok(
                    echo,
                    json!({
                        "platform_user_id": user.id.to_string(),
                        "display_name": user_display_name(&user),
                        "username": user.name,
                        "avatar_url": user.avatar_url(),
                        "bot": user.bot,
                    }),
                ),
                Err(_) => ActionResponse::failed(
                    echo,
                    2001,
                    "Discord refused to fetch that user",
                ),
            };
        }
        if matches!(action, ChannelAction::AccountLogout) {
            // Credential removal is the legacy registry's job.
            return ActionResponse::unsupported(echo);
        }
        let Some(address) = address else {
            return ActionResponse::failed(echo, 4004, "missing address for discord action");
        };
        let token = match self.token() {
            Ok(t) => t,
            Err(e) => return ActionResponse::failed(echo, 5001, e.message),
        };
        let Some(target) = target_channel_id(&address) else {
            return ActionResponse::failed(
                echo,
                4004,
                "invalid discord channel id in address",
            );
        };
        let http = serenity::http::Http::new(&token);
        // Platform failures collapse to a generic message: serenity
        // error values can carry request URLs; they never carry the
        // token, but this adapter formats none of them regardless.
        let platform_failed = |echo: String| {
            ActionResponse::failed(echo, 2001, "Discord request failed")
        };
        match action {
            ChannelAction::MessageSend { content } => {
                let plan = build_outbound(&content, &address);
                let builder = match build_create_message(&plan, &http, &self.base_dir).await {
                    Ok(b) => b,
                    Err(message) => return ActionResponse::failed(echo, 2001, message),
                };
                match target.send_message(&http, builder).await {
                    Ok(sent) => ActionResponse::ok(
                        echo,
                        json!({ "message_id": sent.id.to_string() }),
                    ),
                    Err(_) => platform_failed(echo),
                }
            }
            ChannelAction::MessageEdit {
                message_id,
                content,
            } => {
                let Some(mid) = message_id_of(&message_id) else {
                    return ActionResponse::failed(
                        echo,
                        2001,
                        format!("invalid discord message_id: {message_id}"),
                    );
                };
                let builder = EditMessage::new().content(content.plain_text());
                match target.edit_message(&http, mid, builder).await {
                    Ok(edited) => ActionResponse::ok(
                        echo,
                        json!({ "message_id": edited.id.to_string() }),
                    ),
                    Err(_) => platform_failed(echo),
                }
            }
            ChannelAction::MessageDelete { message_id, .. } => {
                let Some(mid) = message_id_of(&message_id) else {
                    return ActionResponse::failed(
                        echo,
                        2001,
                        format!("invalid discord message_id: {message_id}"),
                    );
                };
                match target.delete_message(&http, mid).await {
                    Ok(()) => ActionResponse::ok(echo, json!({})),
                    Err(_) => platform_failed(echo),
                }
            }
            ChannelAction::MessageReact { message_id, emoji } => {
                let Some(mid) = message_id_of(&message_id) else {
                    return ActionResponse::failed(
                        echo,
                        2001,
                        format!("invalid discord message_id: {message_id}"),
                    );
                };
                let reaction = parse_reaction_type(&emoji);
                match target.create_reaction(&http, mid, reaction).await {
                    Ok(()) => ActionResponse::ok(echo, json!({})),
                    Err(_) => platform_failed(echo),
                }
            }
            ChannelAction::MessageUnreact { message_id, emoji } => {
                let Some(mid) = message_id_of(&message_id) else {
                    return ActionResponse::failed(
                        echo,
                        2001,
                        format!("invalid discord message_id: {message_id}"),
                    );
                };
                let reaction = parse_reaction_type(&emoji);
                match target
                    .delete_reaction(&http, mid, None, reaction)
                    .await
                {
                    Ok(()) => ActionResponse::ok(echo, json!({})),
                    Err(_) => platform_failed(echo),
                }
            }
            ChannelAction::TypingStart => match target.broadcast_typing(&http).await {
                Ok(()) => ActionResponse::ok(echo, json!({})),
                Err(_) => platform_failed(echo),
            },
            // Discord typing indicators expire on their own; there
            // is nothing to stop.
            ChannelAction::TypingStop => ActionResponse::ok(echo, json!({})),
            ChannelAction::ConversationGet => match http.get_channel(target).await {
                Ok(channel) => {
                    let data = match &channel {
                        Channel::Guild(gc) => json!({
                            "id": gc.id.to_string(),
                            "title": gc.name,
                            "kind": gc.kind.name(),
                            "guild_id": gc.guild_id.to_string(),
                        }),
                        Channel::Private(pc) => json!({
                            "id": pc.id.to_string(),
                            "title": user_display_name(&pc.recipient),
                            "kind": "direct",
                        }),
                        // Channel is non-exhaustive upstream.
                        _ => json!({
                            "id": target.to_string(),
                            "title": "",
                            "kind": "unknown",
                        }),
                    };
                    ActionResponse::ok(echo, data)
                }
                Err(_) => platform_failed(echo),
            },
            ChannelAction::ConversationMembers => {
                // Resolve the guild from the channel object; a DM
                // has no member list to give.
                let guild_id = match http.get_channel(target).await {
                    Ok(Channel::Guild(gc)) => gc.guild_id,
                    // DMs and any other channel shape have no
                    // guild member list to give.
                    Ok(_) => return ActionResponse::unsupported(echo),
                    Err(_) => return platform_failed(echo),
                };
                match http.get_guild_members(guild_id, Some(100), None).await {
                    Ok(members) => {
                        let list: Vec<serde_json::Value> = members
                            .iter()
                            .map(|m| {
                                json!({
                                    "platform_user_id": m.user.id.to_string(),
                                    "display_name": m.nick.clone()
                                        .unwrap_or_else(|| user_display_name(&m.user)),
                                    "avatar_url": m.user.avatar_url(),
                                })
                            })
                            .collect();
                        ActionResponse::ok(echo, json!({ "members": list }))
                    }
                    Err(_) => platform_failed(echo),
                }
            }
            ChannelAction::HistoryList { before, limit } => {
                let limit = limit.unwrap_or(50).clamp(1, 100) as u8;
                let target_pagination = match &before {
                    Some(raw) => match message_id_of(raw) {
                        Some(mid) => {
                            Some(serenity::http::MessagePagination::Before(mid))
                        }
                        None => {
                            return ActionResponse::failed(
                                echo,
                                2001,
                                format!("invalid discord before message_id: {raw}"),
                            )
                        }
                    },
                    None => None,
                };
                match http.get_messages(target, target_pagination, Some(limit)).await {
                    Ok(mut messages) => {
                        // Discord returns newest-first; history is
                        // presented oldest-first (legacy poll
                        // parity). History includes the bot's own
                        // messages: the mapping context carries no
                        // bot id and no intent hint.
                        messages.reverse();
                        // No thread parent is resolvable on the
                        // REST path (no cache): thread messages
                        // take the documented cache-miss fallback
                        // shape — Channel kind, addressed by the
                        // thread's own channel id.
                        let ctx = MappingCtx::new(None);
                        let mut out: Vec<ChannelMessage> = Vec::new();
                        for msg in &messages {
                            if let Some(mut cm) = channel_message_from(msg, &ctx) {
                                resolve_first_image(&mut cm).await;
                                out.push(cm);
                            }
                        }
                        match serde_json::to_value(&out) {
                            Ok(value) => {
                                ActionResponse::ok(echo, json!({ "messages": value }))
                            }
                            Err(_) => platform_failed(echo),
                        }
                    }
                    Err(_) => platform_failed(echo),
                }
            }
            // UserGet / AccountLogout were handled above the
            // address gate; everything else is not implemented.
            _ => ActionResponse::unsupported(echo),
        }
    }
}

/// How one gateway run ended (see `subscribe`).
enum GatewayRun {
    /// The consumer went away; shards were shut down cleanly.
    SinkClosed,
    /// `Client::start` returned Ok (all shards stopped).
    CleanExit,
    /// Configuration failure — do not retry.
    Fatal(String),
    /// Transient failure — retry with backoff.
    Retry(&'static str),
}

impl DiscordAdapter {
    /// Run one serenity client until it exits or the sink closes.
    async fn run_gateway_once(
        &self,
        token: &str,
        account_id: &str,
        sink: &EventSink,
        state: Arc<GatewayState>,
    ) -> GatewayRun {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<EventEnvelope>(256);
        let handler = GatewayHandler {
            tx,
            state: state.clone(),
            account_id: account_id.to_string(),
        };
        let mut client = match serenity::Client::builder(token, discord_intents())
            .event_handler(handler)
            .await
        {
            Ok(c) => c,
            Err(e) => {
                return match fatal_gateway_error(&e) {
                    Some(message) => GatewayRun::Fatal(message.to_string()),
                    None => GatewayRun::Retry("client build failed"),
                }
            }
        };
        let shard_manager = client.shard_manager.clone();
        // Forwarder: internal mpsc -> the runner's sink. Ends when
        // the handler's sender drops (client stopped) or the sink
        // refuses an envelope (consumer gone).
        let sink_fwd = sink.clone();
        let forwarder = tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                if sink_fwd.push(event).await.is_err() {
                    break;
                }
            }
        });
        let mut start_task = tokio::spawn(async move { client.start().await });
        let outcome = loop {
            tokio::select! {
                joined = &mut start_task => {
                    break match joined {
                        Ok(Ok(())) => GatewayRun::CleanExit,
                        Ok(Err(e)) => match fatal_gateway_error(&e) {
                            Some(message) => GatewayRun::Fatal(message.to_string()),
                            None => GatewayRun::Retry("gateway error"),
                        },
                        Err(_) => GatewayRun::Retry("gateway task panicked"),
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(250)) => {
                    if sink.is_closed() {
                        break GatewayRun::SinkClosed;
                    }
                }
            }
        };
        // Clean shutdown on every exit path: stop the shards (this
        // is what ends a still-running start task on the SinkClosed
        // path), wait briefly for it to wind down, then stop the
        // forwarder.
        shard_manager.shutdown_all().await;
        if !start_task.is_finished() {
            let _ = tokio::time::timeout(Duration::from_secs(2), &mut start_task).await;
        }
        start_task.abort();
        forwarder.abort();
        outcome
    }
}

// ---------------------------------------------------------------------------
// Serenity event handler
// ---------------------------------------------------------------------------

/// Resolves a thread's parent channel from serenity's cache:
/// the guild's channel map carries each thread's `parent_id`.
/// Cache miss (guild/channel not cached) → `None` → the mapper's
/// documented fallback.
fn resolve_thread_parent(
    ctx: &Context,
    guild_id: Option<GuildId>,
    channel_id: ChannelId,
) -> Option<ChannelId> {
    let guild_id = guild_id?;
    let guild = ctx.cache.guild(guild_id)?;
    let channel = guild.channels.get(&channel_id)?;
    if matches!(
        channel.kind,
        ChannelType::PublicThread | ChannelType::PrivateThread | ChannelType::NewsThread
    ) {
        channel.parent_id
    } else {
        None
    }
}

struct GatewayHandler {
    tx: tokio::sync::mpsc::Sender<EventEnvelope>,
    state: Arc<GatewayState>,
    account_id: String,
}

impl GatewayHandler {
    async fn emit(&self, envelope: EventEnvelope) {
        // A failed send means subscribe is tearing down; dropping
        // the envelope is the clean end, not an error.
        let _ = self.tx.send(envelope).await;
    }

    /// Surface the MESSAGE_CONTENT hint exactly once per
    /// subscription session, the first time the mapper counts an
    /// empty-content guild message (module docs). No api_log sink
    /// is reachable from an adapter, so this goes to the same
    /// eprintln sink as the adapter's other transitions.
    fn maybe_log_intent_hint(&self, before: usize) {
        if self.state.hint.count() > before
            && !self.state.hint_logged.swap(true, Ordering::SeqCst)
        {
            eprintln!(
                "[boom-core] discord gateway: guild messages are arriving with \
                 EMPTY content — the privileged \"Message Content\" intent is \
                 OFF for this bot. Enable it in the Discord developer portal \
                 (Bot → Privileged Gateway Intents → Message Content). Until \
                 then the bot still receives DMs and direct mentions, but \
                 guild message text is stripped by Discord."
            );
        }
    }
}

#[serenity::async_trait]
impl EventHandler for GatewayHandler {
    async fn ready(&self, _ctx: Context, ready: Ready) {
        self.state.set_bot_user_id(ready.user.id);
        self.state.ready_seen.store(true, Ordering::SeqCst);
        eprintln!(
            "[boom-core] discord gateway: connected as {} ({})",
            ready.user.name, ready.user.id
        );
    }

    async fn message(&self, ctx: Context, msg: Message) {
        let hint_before = self.state.hint.count();
        let thread_parent = resolve_thread_parent(&ctx, msg.guild_id, msg.channel_id);
        let mctx = self.state.mapping_ctx(thread_parent);
        if let Some(mut envelope) = envelope_from_message(&msg, &mctx) {
            if let Some(message) = &mut envelope.message {
                resolve_first_image(message).await;
            }
            self.emit(envelope).await;
        }
        self.maybe_log_intent_hint(hint_before);
    }

    async fn message_update(
        &self,
        ctx: Context,
        _old_if_available: Option<Message>,
        new: Option<Message>,
        event: MessageUpdateEvent,
    ) {
        // Partial updates (no cached/full new message) carry no
        // reliably-mappable content — skipped, documented in the
        // module history: only full updates are mapped.
        let Some(msg) = new else {
            return;
        };
        // "Carries content": the update payload or the full new
        // message must have text — an embed/pin-only update is not
        // mapped (documented in the module docs' v1 scope).
        let update_has_content = event
            .content
            .as_deref()
            .map(|c| !c.is_empty())
            .unwrap_or(false);
        if !update_has_content && msg.content.is_empty() {
            return;
        }
        let thread_parent = resolve_thread_parent(&ctx, msg.guild_id, msg.channel_id);
        let mctx = self.state.mapping_ctx(thread_parent);
        if let Some(envelope) =
            envelope_from_message_kind(&msg, &mctx, EventKind::MessageEdited)
        {
            self.emit(envelope).await;
        }
    }

    async fn message_delete(
        &self,
        ctx: Context,
        channel_id: ChannelId,
        deleted_message_id: MessageId,
        guild_id: Option<GuildId>,
    ) {
        let thread_parent = resolve_thread_parent(&ctx, guild_id, channel_id);
        self.emit(envelope_from_delete(
            channel_id,
            deleted_message_id,
            guild_id,
            &self.account_id,
            thread_parent,
        ))
        .await;
    }

    async fn reaction_add(&self, ctx: Context, reaction: Reaction) {
        if let Some(bot) = self.state.bot_user_id() {
            if reaction.user_id == Some(bot) {
                return; // the bot's own reactions are not inbound work
            }
        }
        let thread_parent =
            resolve_thread_parent(&ctx, reaction.guild_id, reaction.channel_id);
        self.emit(envelope_from_reaction(
            &reaction,
            true,
            &self.account_id,
            thread_parent,
        ))
        .await;
    }

    async fn reaction_remove(&self, ctx: Context, reaction: Reaction) {
        if let Some(bot) = self.state.bot_user_id() {
            if reaction.user_id == Some(bot) {
                return;
            }
        }
        let thread_parent =
            resolve_thread_parent(&ctx, reaction.guild_id, reaction.channel_id);
        self.emit(envelope_from_reaction(
            &reaction,
            false,
            &self.account_id,
            thread_parent,
        ))
        .await;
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

    // -- Fixtures ----------------------------------------------------
    //
    // Serenity's model types are Deserialize, so fixtures are JSON
    // shaped like real gateway MESSAGE_CREATE payloads.

    fn user_json(id: &str, username: &str, global_name: Option<&str>) -> serde_json::Value {
        json!({
            "id": id,
            "username": username,
            "discriminator": "0",
            "avatar": null,
            "bot": false,
            "global_name": global_name,
        })
    }

    /// A base guild message; tests patch the fields they exercise.
    fn message_json() -> serde_json::Value {
        json!({
            "id": "1001",
            "channel_id": "2002",
            "guild_id": "555",
            "author": user_json("3003", "alice", Some("Alice A")),
            "content": "hello",
            "timestamp": "2026-10-28T00:00:00.000000+00:00",
            "edited_timestamp": null,
            "tts": false,
            "mention_everyone": false,
            "mentions": [],
            "mention_roles": [],
            "mention_channels": [],
            "attachments": [],
            "embeds": [],
            "reactions": [],
            "pinned": false,
            "type": 0,
        })
    }

    fn parse_message(value: serde_json::Value) -> Message {
        serde_json::from_value(value).expect("message fixture parses")
    }

    fn ctx(bot: Option<u64>) -> MappingCtx {
        MappingCtx {
            bot_user_id: bot.map(UserId::new),
            thread_parent: None,
            account_id: "default".to_string(),
            intent_hint: None,
        }
    }

    fn seed_discord_token(base: &Path) {
        let dir = base.join("channels");
        std::fs::create_dir_all(&dir).expect("channels dir");
        std::fs::write(
            dir.join("discord.json"),
            r#"{"token":"DISCORDTESTTOKEN","bot_username":"boomi","connected_at":"2026-10-28T00:00:00"}"#,
        )
        .expect("write discord.json");
    }

    // -- Inbound mapping ----------------------------------------------

    #[test]
    fn guild_message_with_mention_carves_segments() {
        let mut value = message_json();
        value["content"] = json!("hi <@4004> there");
        value["mentions"] = json!([user_json("4004", "bob", Some("Bob B"))]);
        let msg = parse_message(value);
        let envelope = envelope_from_message(&msg, &ctx(None)).expect("envelope");
        assert_eq!(envelope.kind, EventKind::MessageCreated);
        assert_eq!(envelope.event_id, "discord:1001");
        let message = envelope.message.expect("message");
        assert_eq!(message.address.conversation_kind, ConversationKind::Channel);
        assert_eq!(message.address.conversation_id, "2002");
        assert_eq!(message.address.thread_id, None);
        assert_eq!(message.author.platform_user_id, "3003");
        assert_eq!(
            message.content.0,
            vec![
                MessageSegment::Text { text: "hi ".to_string() },
                MessageSegment::Mention {
                    user_id: "4004".to_string(),
                    display_name: Some("Bob B".to_string()),
                },
                MessageSegment::Text { text: " there".to_string() },
            ]
        );
    }

    #[test]
    fn dm_message_is_direct_with_dm_channel_conversation() {
        let mut value = message_json();
        value.as_object_mut().expect("obj").remove("guild_id");
        let msg = parse_message(value);
        let envelope = envelope_from_message(&msg, &ctx(None)).expect("envelope");
        let message = envelope.message.expect("message");
        assert_eq!(message.address.conversation_kind, ConversationKind::Direct);
        // The DM channel id, matching legacy chat_id semantics.
        assert_eq!(message.address.conversation_id, "2002");
    }

    #[test]
    fn reply_message_leads_with_reply_segment_and_sets_reply_to() {
        let mut referenced = message_json();
        referenced["id"] = json!("900");
        referenced["content"] = json!("original text");
        let mut value = message_json();
        value["content"] = json!("my answer");
        value["message_reference"] = json!({
            "message_id": "900",
            "channel_id": "2002",
            "guild_id": "555",
        });
        value["referenced_message"] = referenced;
        value["type"] = json!(19); // InlineReply
        let msg = parse_message(value);
        let envelope = envelope_from_message(&msg, &ctx(None)).expect("envelope");
        let message = envelope.message.expect("message");
        assert_eq!(message.reply_to.as_deref(), Some("900"));
        match &message.content.0[0] {
            MessageSegment::Reply { message_id, quote } => {
                assert_eq!(message_id, "900");
                let quote = quote.as_ref().expect("quote present");
                assert_eq!(quote.plain_text(), "original text");
            }
            other => panic!("first segment must be Reply, got {other:?}"),
        }
        assert_eq!(
            message.content.0[1],
            MessageSegment::Text { text: "my answer".to_string() }
        );
    }

    #[test]
    fn attachments_map_by_content_type() {
        let mut value = message_json();
        value["content"] = json!("");
        value["attachments"] = json!([
            {
                "id": "1", "filename": "cat.png", "content_type": "image/png",
                "size": 123, "url": "https://cdn.example/cat.png",
                "proxy_url": "https://cdn.example/cat.png"
            },
            {
                "id": "2", "filename": "song.mp3", "content_type": "audio/mpeg",
                "size": 456, "url": "https://cdn.example/song.mp3",
                "proxy_url": "https://cdn.example/song.mp3"
            },
            {
                "id": "3", "filename": "report.pdf", "content_type": "application/pdf",
                "size": 789, "url": "https://cdn.example/report.pdf",
                "proxy_url": "https://cdn.example/report.pdf"
            }
        ]);
        let msg = parse_message(value);
        let envelope = envelope_from_message(&msg, &ctx(None)).expect("envelope");
        let message = envelope.message.expect("message");
        assert_eq!(message.content.0.len(), 3);
        match &message.content.0[0] {
            MessageSegment::Image { media, .. } => {
                assert_eq!(media.name.as_deref(), Some("cat.png"));
                assert_eq!(media.mime.as_deref(), Some("image/png"));
                assert_eq!(media.size, Some(123));
                assert_eq!(
                    media.source,
                    MediaSource::Url { url: "https://cdn.example/cat.png".to_string() }
                );
            }
            other => panic!("expected Image, got {other:?}"),
        }
        assert!(matches!(message.content.0[1], MessageSegment::Voice { .. }));
        match &message.content.0[2] {
            MessageSegment::File { media } => {
                assert_eq!(media.name.as_deref(), Some("report.pdf"));
            }
            other => panic!("expected File, got {other:?}"),
        }
    }

    #[test]
    fn thread_message_with_parent_addresses_parent_conversation() {
        let msg = parse_message(message_json());
        let mut mctx = ctx(None);
        mctx.thread_parent = Some(ChannelId::new(777));
        let envelope = envelope_from_message(&msg, &mctx).expect("envelope");
        let message = envelope.message.expect("message");
        assert_eq!(message.address.conversation_kind, ConversationKind::Thread);
        assert_eq!(message.address.conversation_id, "777");
        assert_eq!(message.address.thread_id.as_deref(), Some("2002"));
    }

    #[test]
    fn self_authored_message_is_skipped() {
        let msg = parse_message(message_json());
        // Author id is 3003 in the fixture.
        assert!(envelope_from_message(&msg, &ctx(Some(3003))).is_none());
        // A different bot id does not filter it.
        assert!(envelope_from_message(&msg, &ctx(Some(9999))).is_some());
    }

    #[test]
    fn gateway_bot_author_wires_sender_is_bot_through_to_inbound() {
        // IDEA 2 review V1: the gateway path must classify a
        // third-party bot author as bot-kind, exactly like the
        // legacy poll path (`author.bot`). Serenity's `User.bot`
        // rides `actor_from_user` -> `Actor.is_bot` ->
        // `ChannelMessage::to_inbound`.
        let mut bot_value = message_json();
        bot_value["author"] = user_json("3003", "helper_bot", Some("Helper Bot"));
        bot_value["author"]["bot"] = json!(true);
        let bot_msg = parse_message(bot_value);
        let envelope = envelope_from_message(&bot_msg, &ctx(None)).expect("envelope");
        let message = envelope.message.expect("message");
        assert!(message.author.is_bot, "gateway author bot flag must be wired: {message:?}");
        assert!(
            message.to_inbound().sender_is_bot,
            "to_inbound must carry the gateway bot flag for admission"
        );

        // The base fixture's author is human (`"bot": false`).
        let human_msg = parse_message(message_json());
        let envelope = envelope_from_message(&human_msg, &ctx(None)).expect("envelope");
        let message = envelope.message.expect("message");
        assert!(!message.author.is_bot);
        assert!(!message.to_inbound().sender_is_bot);
    }

    #[test]
    fn empty_guild_message_is_skipped_and_flags_intent_hint() {
        let mut value = message_json();
        value["content"] = json!("");
        let msg = parse_message(value);
        let hint = Arc::new(IntentHint::default());
        let mut mctx = ctx(None);
        mctx.intent_hint = Some(hint.clone());
        assert!(envelope_from_message(&msg, &mctx).is_none());
        assert_eq!(hint.count(), 1);
        assert!(hint.flagged());

        // DMs are exempt: empty DM content is skipped silently.
        let mut dm = message_json();
        dm["content"] = json!("");
        dm.as_object_mut().expect("obj").remove("guild_id");
        let dm_msg = parse_message(dm);
        assert!(envelope_from_message(&dm_msg, &mctx).is_none());
        assert_eq!(hint.count(), 1, "DM empties must not be counted");
    }

    #[test]
    fn sticker_item_maps_to_sticker_segment() {
        let mut value = message_json();
        value["content"] = json!("");
        value["sticker_items"] = json!([
            { "id": "111", "name": "wave", "format_type": 1 }
        ]);
        let msg = parse_message(value);
        let envelope = envelope_from_message(&msg, &ctx(None)).expect("envelope");
        let message = envelope.message.expect("message");
        assert_eq!(
            message.content.0,
            vec![MessageSegment::Sticker {
                media: None,
                native_id: Some("111".to_string()),
                keyword: Some("wave".to_string()),
            }]
        );
    }

    #[tokio::test]
    async fn first_image_resolves_to_inline_for_inbound_parity() {
        // The legacy poll path delivers image BYTES; to_inbound()
        // only projects Inline images, so the gateway path must
        // resolve the first image Url -> Inline or it regresses.
        let (base, _handle) = mock_server(200, "fake-png-bytes").await;
        let url = format!("{base}/cat.png");
        let mut value = message_json();
        value["content"] = json!("");
        value["attachments"] = json!([{
            "id": "1", "filename": "cat.png", "content_type": "image/png",
            "size": 13, "url": url, "proxy_url": url,
        }]);
        let msg = parse_message(value);
        let envelope = envelope_from_message(&msg, &ctx(None)).expect("envelope");
        let mut message = envelope.message.expect("message");
        // Before resolution: Url source, no inbound images.
        assert!(message.to_inbound().images.is_empty());
        resolve_first_image(&mut message).await;
        let inbound = message.to_inbound();
        assert_eq!(inbound.images.len(), 1, "resolved image must project to inbound");
        assert_eq!(inbound.images[0].mime, "image/png");
    }

    #[test]
    fn delete_envelope_is_tombstone_with_data_id() {
        let envelope = envelope_from_delete(
            ChannelId::new(2002),
            MessageId::new(1001),
            Some(GuildId::new(555)),
            "default",
            None,
        );
        assert_eq!(envelope.kind, EventKind::MessageDeleted);
        assert_eq!(envelope.data["message_id"], "1001");
        let message = envelope.message.expect("tombstone");
        assert_eq!(message.message_id, "1001");
        assert!(message.content.is_empty());
        assert_eq!(message.address.conversation_id, "2002");
    }

    #[test]
    fn reaction_envelope_carries_emoji_and_message_id() {
        let reaction: Reaction = serde_json::from_value(json!({
            "user_id": "3003",
            "channel_id": "2002",
            "message_id": "1001",
            "guild_id": "555",
            "emoji": { "id": null, "name": "👍" },
            "burst": false,
            "type": 0,
        }))
        .expect("reaction fixture parses");
        let envelope = envelope_from_reaction(&reaction, true, "default", None);
        assert_eq!(envelope.kind, EventKind::ReactionAdded);
        assert_eq!(envelope.data["emoji"], "👍");
        assert_eq!(envelope.data["message_id"], "1001");
        let actor = envelope.actor.expect("actor");
        assert_eq!(actor.platform_user_id, "3003");
    }

    // -- Outbound mapping ----------------------------------------------

    fn dm_address() -> ChannelAddress {
        ChannelAddress::new("discord", "default", "2002", ConversationKind::Direct)
    }

    #[test]
    fn outbound_text_and_mention_render() {
        let content = MessageContent(vec![
            MessageSegment::Text { text: "hi ".to_string() },
            MessageSegment::Mention {
                user_id: "4004".to_string(),
                display_name: Some("Bob B".to_string()),
            },
        ]);
        let plan = build_outbound(&content, &dm_address());
        assert_eq!(plan.content, "hi <@4004>");
        assert!(plan.attachments.is_empty());
        assert!(plan.reference.is_none());
    }

    #[tokio::test]
    async fn outbound_create_message_serializes_content_and_reference() {
        let http = serenity::http::Http::new("test-token");
        let dir = tempfile::tempdir().expect("tempdir");
        let content = MessageContent(vec![
            MessageSegment::Reply {
                message_id: "900".to_string(),
                quote: Some(Box::new(MessageContent::text("original text"))),
            },
            MessageSegment::Text { text: "answer".to_string() },
        ]);
        let plan = build_outbound(&content, &dm_address());
        assert_eq!(
            plan.reference,
            Some(("2002".to_string(), "900".to_string()))
        );
        let builder = build_create_message(&plan, &http, dir.path())
            .await
            .expect("build");
        let value = serde_json::to_value(&builder).expect("serialize");
        assert_eq!(value["content"], "answer", "quote must not be inlined: {value}");
        assert_eq!(
            value["message_reference"]["message_id"].as_str().map(|s| s.to_string())
                .or_else(|| value["message_reference"]["message_id"].as_i64().map(|n| n.to_string())),
            Some("900".to_string()),
            "reference: {value}"
        );
    }

    #[tokio::test]
    async fn outbound_image_url_and_voice_become_attachments() {
        // Two attachments = two downloads against the mock.
        let (base, _handle) = mock_server_n(200, "imgbytes", 2).await;
        let http = serenity::http::Http::new("test-token");
        let dir = tempfile::tempdir().expect("tempdir");
        let url = format!("{base}/cat.png");
        let mut media = MediaRef::url(url);
        media.name = Some("cat.png".to_string());
        media.mime = Some("image/png".to_string());
        let content = MessageContent(vec![
            MessageSegment::Image { media: media.clone(), caption: None },
            MessageSegment::Voice { media, duration_ms: None },
        ]);
        let plan = build_outbound(&content, &dm_address());
        assert_eq!(plan.attachments.len(), 2);
        assert!(matches!(plan.attachments[0], OutboundAttachment::Url(_)));
        let builder = build_create_message(&plan, &http, dir.path())
            .await
            .expect("build");
        let value = serde_json::to_value(&builder).expect("serialize");
        let attachments = value["attachments"].as_array().expect("attachments array");
        assert_eq!(attachments.len(), 2, "value: {value}");
    }

    #[test]
    fn outbound_face_and_location_degrade_to_text() {
        let content = MessageContent(vec![
            MessageSegment::Text { text: "hey".to_string() },
            MessageSegment::Face {
                face_id: "smile".to_string(),
                name: Some(":smile:".to_string()),
            },
            MessageSegment::Location {
                lat: 1.0,
                lon: 2.0,
                label: Some("Home".to_string()),
            },
        ]);
        let plan = build_outbound(&content, &dm_address());
        assert!(plan.content.contains(":smile:"), "content: {}", plan.content);
        assert!(plan.content.contains("[location: Home]"), "content: {}", plan.content);
    }

    #[test]
    fn outbound_sticker_native_id_or_keyword_text() {
        let content = MessageContent(vec![MessageSegment::Sticker {
            media: None,
            native_id: Some("111".to_string()),
            keyword: Some("wave".to_string()),
        }]);
        let plan = build_outbound(&content, &dm_address());
        assert_eq!(plan.sticker_ids, vec!["111".to_string()]);
        assert!(plan.content.is_empty());

        let content = MessageContent(vec![MessageSegment::Sticker {
            media: None,
            native_id: None,
            keyword: Some("wave".to_string()),
        }]);
        let plan = build_outbound(&content, &dm_address());
        assert!(plan.sticker_ids.is_empty());
        assert_eq!(plan.content, "wave");
    }

    #[test]
    fn reaction_type_parsing() {
        assert_eq!(
            parse_reaction_type("👍"),
            ReactionType::Unicode("👍".to_string())
        );
        assert_eq!(
            parse_reaction_type("<:pepe:123>"),
            ReactionType::Custom {
                animated: false,
                id: EmojiId::new(123),
                name: Some("pepe".to_string()),
            }
        );
        assert_eq!(
            parse_reaction_type("<a:party:456>"),
            ReactionType::Custom {
                animated: true,
                id: EmojiId::new(456),
                name: Some("party".to_string()),
            }
        );
        // Round-trip through the inbound stringifier.
        assert_eq!(
            reaction_emoji_string(&parse_reaction_type("<a:party:456>")),
            "<a:party:456>"
        );
    }

    #[test]
    fn path_resolution_requires_under_home() {
        let dir = tempfile::tempdir().expect("tempdir");
        let inside = dir.path().join("pic.png");
        std::fs::write(&inside, b"x").expect("write inside");
        assert_eq!(
            resolve_path_under_home(dir.path(), inside.to_str().expect("utf8")),
            Some(inside.canonicalize().expect("canon"))
        );
        // Relative path inside the home also resolves.
        assert!(resolve_path_under_home(dir.path(), "pic.png").is_some());
        // A file outside the home is refused.
        let outside = tempfile::tempdir().expect("tempdir2");
        let outside_file = outside.path().join("secret.png");
        std::fs::write(&outside_file, b"x").expect("write outside");
        assert_eq!(
            resolve_path_under_home(dir.path(), outside_file.to_str().expect("utf8")),
            None
        );
        // Traversal out of the home is refused even if the target exists.
        assert_eq!(resolve_path_under_home(dir.path(), "../outside.png"), None);
    }

    // -- Manifest / capability drift guard ------------------------------

    #[test]
    fn manifest_capabilities_match_builtin_table() {
        let adapter = DiscordAdapter::new(PathBuf::from("/nonexistent"), "http://127.0.0.1:1".to_string());
        let manifest = adapter.manifest();
        assert_eq!(manifest.id, "discord");
        assert_eq!(manifest.kind, ManifestKind::Builtin);
        assert_eq!(manifest.world, ChannelWorld::Business);
        assert_eq!(
            manifest.capabilities,
            builtin_capabilities("discord").expect("builtin table")
        );
        assert_eq!(manifest.capabilities.max_text_len, Some(2000));
        // P7: presence is false — the adapter emits no Presence
        // envelopes and no consumer exists (platform support is
        // not adapter delivery).
        assert!(!manifest.capabilities.presence);
    }

    #[test]
    fn manifest_actions_events_and_login_flow_are_exact() {
        let manifest = discord_manifest();
        assert_eq!(
            manifest.actions,
            vec![
                "message.send", "message.edit", "message.delete", "message.react",
                "message.unreact", "typing.start", "typing.stop", "conversation.get",
                "conversation.members", "user.get", "history.list",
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
        assert_eq!(
            manifest.login_flows[0].steps,
            vec![
                "external_instructions:message-content-intent",
                "user_input:token",
                "display_and_wait:invite",
            ]
        );
    }

    #[test]
    fn intents_are_the_documented_set() {
        let intents = discord_intents();
        for expected in [
            GatewayIntents::GUILD_MESSAGES,
            GatewayIntents::DIRECT_MESSAGES,
            GatewayIntents::GUILD_MESSAGE_REACTIONS,
            GatewayIntents::DIRECT_MESSAGE_REACTIONS,
            GatewayIntents::MESSAGE_CONTENT,
            GatewayIntents::GUILDS,
        ] {
            assert!(intents.contains(expected), "missing {expected:?}");
        }
        // Privileged intents v1 must NOT request.
        assert!(!intents.contains(GatewayIntents::GUILD_PRESENCES));
        assert!(!intents.contains(GatewayIntents::GUILD_MEMBERS));
    }

    // -- Adapter contract ------------------------------------------------

    #[tokio::test]
    async fn no_stored_token_connect_and_subscribe_fail_fast() {
        let dir = tempfile::tempdir().expect("tempdir");
        let adapter = DiscordAdapter::new(
            dir.path().to_path_buf(),
            "http://127.0.0.1:1".to_string(),
        );
        assert!(adapter.connect("default").await.is_err());
        assert!(adapter.test("default").await.is_err());
        // subscribe returns Err quickly — no hang, no panic.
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
                Some(dm_address()),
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
    async fn connect_and_test_against_mock_verify() {
        // connect() and test() each verify once = two requests.
        let (base, _handle) = mock_server_n(
            200,
            r#"{"id":"999","username":"boomi","global_name":"Boomi Bot"}"#,
            2,
        )
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        seed_discord_token(dir.path());
        let adapter = DiscordAdapter::new(dir.path().to_path_buf(), base);
        adapter.connect("default").await.expect("connect");
        let info = adapter.test("default").await.expect("test");
        assert_eq!(info.platform_user_id, "999");
        assert_eq!(info.display_name.as_deref(), Some("Boomi Bot"));
    }
}
