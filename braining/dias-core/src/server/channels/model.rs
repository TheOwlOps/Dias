//! BBP v1 model layer (design: `bridge-protocol-design.md` §3–§5, §8).
//!
//! This module is the single serde model shared by the in-core
//! `ChannelAdapter` trait and the external-bridge wire binding: the
//! same structs serialize identically in-process and over HTTP+SSE.
//! It is **additive only** (Amendment A): nothing here replaces or
//! changes any existing type — [`InboundMessage`] keeps its current
//! shape and consumers; the conversions at the bottom of this module
//! are the documented seam between the two models.
//!
//! Invariants held by this module:
//! - Messages are typed segment arrays (§4); plain text is a *derived*
//!   rendering via [`MessageContent::plain_text`], never the original.
//! - Identity is the 4-tuple of [`ChannelAddress`] (§3.2); the opaque
//!   routing string is `chan:<channel>:<account>:<conversation>`.
//! - Consumers must tolerate unknown event kinds (§3.1 rule 2):
//!   [`EventKind`] preserves an unrecognized kind string verbatim
//!   instead of failing deserialization.
//! - [`HelloResponse`] carries no account PII by construction (§3.7):
//!   there is simply no field that could hold a uid or a name.

use serde::{Deserialize, Serialize};

use crate::harness::types::MessageImage;
use crate::server::state::InboundMessage;

// ---------------------------------------------------------------------------
// §3.2 Identity and addressing
// ---------------------------------------------------------------------------

/// The kind of a conversation endpoint. A DM is a conversation kind,
/// not a special case (decision D3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationKind {
    Direct,
    Group,
    Channel,
    Thread,
}

/// The identity of a conversation endpoint (design §3.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelAddress {
    /// Registry id, e.g. `telegram`, `zalo-personal`.
    pub channel_id: String,
    /// Which connected account of that channel; `"default"` for
    /// single-account channels.
    pub account_id: String,
    /// Platform conversation id; for DMs, the peer's platform user id.
    pub conversation_id: String,
    pub conversation_kind: ConversationKind,
    /// Platform thread/topic id within the conversation, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

impl ChannelAddress {
    pub fn new(
        channel_id: impl Into<String>,
        account_id: impl Into<String>,
        conversation_id: impl Into<String>,
        conversation_kind: ConversationKind,
    ) -> Self {
        Self {
            channel_id: channel_id.into(),
            account_id: account_id.into(),
            conversation_id: conversation_id.into(),
            conversation_kind,
            thread_id: None,
        }
    }

    /// Opaque routing string (§3.2), also the Dias session id:
    /// `chan:<channel_id>:<account_id>:<conversation_id>`.
    pub fn routing_string(&self) -> String {
        format!(
            "chan:{}:{}:{}",
            self.channel_id, self.account_id, self.conversation_id
        )
    }

    /// The pre-BBP session id form, `chan_<channel>_<chat_id>`, kept
    /// so existing sessions keep resolving (Amendment A: dual-read,
    /// no clean break).
    pub fn legacy_session_id(&self) -> String {
        format!("chan_{}_{}", self.channel_id, self.conversation_id)
    }

    /// Parse a routing string produced by [`Self::routing_string`].
    ///
    /// Ambiguity rule: the string is split on the **first two** colons
    /// after the `chan:` prefix only — channel ids and account ids
    /// never contain `:`, but conversation ids may (e.g. a Messenger
    /// composite id), so everything after the second colon is the
    /// conversation id, colons included.
    ///
    /// The routing string does not encode the conversation kind or a
    /// thread id, so a parsed address defaults to
    /// [`ConversationKind::Direct`] with `thread_id: None` — parsing
    /// is lossy in exactly those two fields; callers that know the
    /// kind must set it on the parsed value.
    pub fn parse_routing_string(s: &str) -> Option<ChannelAddress> {
        let rest = s.strip_prefix("chan:")?;
        let (channel_id, rest) = rest.split_once(':')?;
        let (account_id, conversation_id) = rest.split_once(':')?;
        if channel_id.is_empty() || account_id.is_empty() || conversation_id.is_empty() {
            return None;
        }
        Some(ChannelAddress {
            channel_id: channel_id.to_string(),
            account_id: account_id.to_string(),
            conversation_id: conversation_id.to_string(),
            conversation_kind: ConversationKind::Direct,
            thread_id: None,
        })
    }
}

/// An actor on a channel platform (§3.2). Platform ids are the stable
/// key; display names are decoration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Actor {
    pub platform_user_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    /// The platform flags this actor as a bot/app account (Discord
    /// `User.bot`; Slack: the sender carries a `bot_id`), when the
    /// producing adapter's parse edge carries that signal. Additive
    /// + serde-default: old payloads load as `false`. Projected into
    /// `InboundMessage.sender_is_bot` by
    /// [`ChannelMessage::to_inbound`] (IDEA 2 review V1).
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_bot: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

// ---------------------------------------------------------------------------
// §4.1 Message model: segments, media, messages
// ---------------------------------------------------------------------------

/// Where a piece of media actually lives (design §4.1). Serialized
/// flattened into [`MediaRef`], so exactly one of the source keys
/// (`data_base64` / `url` / `path` / `native_id`) appears alongside
/// the shared metadata keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MediaSource {
    Inline { data_base64: String },
    Url { url: String },
    /// Bridge-local path; MUST resolve under `$DIAS_HOME` (the
    /// `safePath` rule every bridge already enforces).
    Path { path: String },
    /// Platform-side handle (sticker packs, platform file ids).
    Native { native_id: String },
}

/// A reference to one media payload (design §4.1, Matterbridge
/// FileInfo pattern). Media converts at the edge: adapters/bridges
/// produce this shape; the core never speaks platform media APIs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(flatten)]
    pub source: MediaSource,
}

impl MediaRef {
    pub fn inline(mime: Option<String>, data_base64: String) -> Self {
        Self {
            name: None,
            mime,
            size: None,
            sha256: None,
            source: MediaSource::Inline { data_base64 },
        }
    }

    pub fn url(url: String) -> Self {
        Self {
            name: None,
            mime: None,
            size: None,
            sha256: None,
            source: MediaSource::Url { url },
        }
    }
}

/// One typed piece of a message (design §4.1). Segment order is
/// content order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MessageSegment {
    Text { text: String },
    Mention { user_id: String, display_name: Option<String> },
    Reply { message_id: String, quote: Option<Box<MessageContent>> },
    Image { media: MediaRef, caption: Option<String> },
    Voice { media: MediaRef, duration_ms: Option<u32> },
    Video { media: MediaRef, duration_ms: Option<u32>, thumb: Option<MediaRef> },
    File { media: MediaRef },
    Sticker { media: Option<MediaRef>, native_id: Option<String>, keyword: Option<String> },
    Location { lat: f64, lon: f64, label: Option<String> },
    Contact { user_id: String, display_name: String },
    Link { url: String, title: Option<String>, media: Option<MediaRef> },
    Face { face_id: String, name: Option<String> },
    Poke { user_id: Option<String> },
    Forward { messages: Vec<ChannelMessage>, origin: Option<String> },
}

/// Ordered message content: a list of [`MessageSegment`]s (§4.1).
/// Serializes transparently as the bare JSON array.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MessageContent(pub Vec<MessageSegment>);

impl MessageContent {
    pub fn new(segments: Vec<MessageSegment>) -> Self {
        Self(segments)
    }

    pub fn text(text: impl Into<String>) -> Self {
        Self(vec![MessageSegment::Text { text: text.into() }])
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Derived plain-text rendering (§4.2) — a pure projection for
    /// the LLM prompt, session history, search, and UIs that cannot
    /// render segments. Never the stored original.
    ///
    /// Rules, per §4.2: `Text` verbatim; `Mention` →
    /// `@<display_name|user_id>`; `Reply` → a `> <quoted plain text>`
    /// line followed by the body (the remaining segments); `Image` →
    /// `[image]` / `[image: caption]`; `Voice` → `[voice <secs>s]`
    /// with the duration floored to whole seconds (`[voice]` when
    /// unknown); `Video` → `[video: <source> — call video_analyze
    /// with this source to analyse its content]` when the media
    /// carries a URL or path source, else `[video]`; `File` →
    /// `[file: <name>]`
    /// (`[file]` when unnamed); `Sticker` → `[sticker: <keyword|
    /// native_id>]` (`[sticker]` when neither); `Location` →
    /// `[location: <label|lat,lon>]`; `Contact` →
    /// `[contact: <display_name>]`; `Link` → the URL; `Face` → its
    /// name or `[face]`; `Poke` → `[poke]`.
    ///
    /// §4.2 does not specify a rendering for `Forward`; this
    /// implementation renders `[forwarded]` (documented judgment
    /// call — the forwarded messages stay available as segments).
    /// The quoted text of a `Reply` is truncated to
    /// [`QUOTE_MAX_CHARS`] chars (§4.2 says only "truncated").
    ///
    /// Segments concatenate with no separator (they are pieces of
    /// one message, e.g. `Text("hi ") + Mention`), except that a
    /// `Reply` quote line is newline-separated from what surrounds
    /// it, per the line + body shape above.
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for (i, segment) in self.0.iter().enumerate() {
            if matches!(segment, MessageSegment::Reply { .. }) {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(&segment_plain_text(segment));
                if i + 1 < self.0.len() {
                    out.push('\n');
                }
            } else {
                out.push_str(&segment_plain_text(segment));
            }
        }
        out
    }
}

/// Max chars of quoted text kept in a `Reply` plain-text line (§4.2).
const QUOTE_MAX_CHARS: usize = 200;

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let kept: String = s.chars().take(max).collect();
        format!("{kept}…")
    }
}

/// The analysable source identifier of a video's media, when it
/// has one: a direct URL or a bridge-local path — the two source
/// forms the `video_analyze` tool accepts. Inline bytes and
/// platform-native handles carry no such identifier (a native id
/// names a platform-side handle the tool cannot open), and a
/// thumbnail is deliberately NOT used: it identifies a still
/// image, not the video, so pointing the tool at it would analyse
/// the wrong payload.
fn video_source_id(media: &MediaRef) -> Option<&str> {
    match &media.source {
        MediaSource::Url { url } if !url.is_empty() => Some(url),
        MediaSource::Path { path } if !path.is_empty() => Some(path),
        _ => None,
    }
}

/// Plain-text rendering of a single segment (§4.2); see
/// [`MessageContent::plain_text`] for the rules.
fn segment_plain_text(segment: &MessageSegment) -> String {
    match segment {
        MessageSegment::Text { text } => text.clone(),
        MessageSegment::Mention { user_id, display_name } => {
            format!("@{}", display_name.as_deref().unwrap_or(user_id))
        }
        MessageSegment::Reply { quote, .. } => match quote {
            Some(quoted) => format!("> {}", truncate_chars(&quoted.plain_text(), QUOTE_MAX_CHARS)),
            None => "> [quoted message]".to_string(),
        },
        MessageSegment::Image { caption, .. } => match caption {
            Some(caption) => format!("[image: {caption}]"),
            None => "[image]".to_string(),
        },
        MessageSegment::Voice { duration_ms, .. } => match duration_ms {
            Some(ms) => format!("[voice {}s]", ms / 1000),
            None => "[voice]".to_string(),
        },
        MessageSegment::Video { media, .. } => match video_source_id(media) {
            // The source is carried into the text so the bot can
            // actually analyse the video (the `video_analyze` tool
            // takes a local path or a direct URL) instead of seeing
            // a bare placeholder.
            Some(source) => format!(
                "[video: {source} — call video_analyze with this source to analyse its content]"
            ),
            None => "[video]".to_string(),
        },
        MessageSegment::File { media } => match &media.name {
            Some(name) => format!("[file: {name}]"),
            None => "[file]".to_string(),
        },
        MessageSegment::Sticker { keyword, native_id, .. } => {
            match (keyword, native_id) {
                (Some(k), _) => format!("[sticker: {k}]"),
                (None, Some(id)) => format!("[sticker: {id}]"),
                (None, None) => "[sticker]".to_string(),
            }
        }
        MessageSegment::Location { lat, lon, label } => match label {
            Some(label) => format!("[location: {label}]"),
            None => format!("[location: {lat},{lon}]"),
        },
        MessageSegment::Contact { display_name, .. } => format!("[contact: {display_name}]"),
        MessageSegment::Link { url, .. } => url.clone(),
        MessageSegment::Face { name, .. } => match name {
            Some(name) => name.clone(),
            None => "[face]".to_string(),
        },
        MessageSegment::Poke { .. } => "[poke]".to_string(),
        MessageSegment::Forward { .. } => "[forwarded]".to_string(),
    }
}

// ---------------------------------------------------------------------------
// §5 consumption (P7): text chunking + segment degradation (pure)
// ---------------------------------------------------------------------------

/// Split `text` into chunks of at most `max_chars` **chars**
/// (never bytes — a chunk boundary never splits a UTF-8 char).
///
/// Rules:
/// - Empty input yields no chunks; `max_chars == 0` is degenerate
///   and yields the whole text as a single chunk (callers pass a
///   declared `max_text_len`, always ≥ 1 in practice) rather than
///   looping forever.
/// - Within each window of `max_chars` chars, the split prefers
///   the LAST whitespace/newline boundary in the window: the chunk
///   is the text before that boundary (trailing whitespace
///   trimmed), and the boundary whitespace itself is consumed —
///   it appears in no chunk. A boundary at the very start of the
///   window does not count (it would produce an empty chunk).
/// - When the window contains no usable boundary, the split is
///   hard at exactly `max_chars` chars.
/// - Chunk order is input order, and joining the chunks with a
///   single space reconstructs the input modulo the consumed
///   boundary whitespace.
pub fn chunk_text(text: &str, max_chars: usize) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    if max_chars == 0 {
        return vec![text.to_string()];
    }
    let mut chunks = Vec::new();
    let mut rest = text;
    while rest.chars().count() > max_chars {
        if !chunks.is_empty() {
            // A previous hard split can land immediately before a
            // whitespace char; that whitespace is a boundary and
            // is consumed like any other (never a chunk's leading
            // char, never an empty chunk).
            rest = rest.trim_start();
            if rest.chars().count() <= max_chars {
                break;
            }
        }
        // Byte offset just past the `max_chars`-th char of `rest`.
        let window_end = rest
            .char_indices()
            .nth(max_chars)
            .map(|(byte, _)| byte)
            .unwrap_or(rest.len());
        let window = &rest[..window_end];
        // Last whitespace byte offset inside the window, if it is
        // usable (not at offset 0 and the text before it is not
        // all whitespace).
        let boundary = window
            .char_indices()
            .rev()
            .find(|(_, ch)| ch.is_whitespace())
            .map(|(byte, _)| byte)
            .filter(|byte| *byte > 0 && !window[..*byte].trim().is_empty());
        match boundary {
            Some(byte) => {
                let piece = window[..byte].trim_end();
                chunks.push(piece.to_string());
                // Consume the boundary whitespace run entirely.
                rest = rest[byte..].trim_start();
            }
            None => {
                chunks.push(window.to_string());
                rest = &rest[window_end..];
            }
        }
        if rest.is_empty() {
            break;
        }
    }
    if !rest.is_empty() {
        chunks.push(rest.to_string());
    }
    chunks
}

/// The wire name of a segment's kind (e.g. `"voice"`), used in
/// [`Degradation`] records.
pub fn segment_kind_name(segment: &MessageSegment) -> &'static str {
    match segment {
        MessageSegment::Text { .. } => "text",
        MessageSegment::Mention { .. } => "mention",
        MessageSegment::Reply { .. } => "reply",
        MessageSegment::Image { .. } => "image",
        MessageSegment::Voice { .. } => "voice",
        MessageSegment::Video { .. } => "video",
        MessageSegment::File { .. } => "file",
        MessageSegment::Sticker { .. } => "sticker",
        MessageSegment::Location { .. } => "location",
        MessageSegment::Contact { .. } => "contact",
        MessageSegment::Link { .. } => "link",
        MessageSegment::Face { .. } => "face",
        MessageSegment::Poke { .. } => "poke",
        MessageSegment::Forward { .. } => "forward",
    }
}

fn segment_support(segment: &MessageSegment, caps: &ChannelCapabilities) -> Support {
    let s = &caps.segments;
    match segment {
        MessageSegment::Text { .. } => s.text,
        MessageSegment::Mention { .. } => s.mention,
        MessageSegment::Reply { .. } => s.reply,
        MessageSegment::Image { .. } => s.image,
        MessageSegment::Voice { .. } => s.voice,
        MessageSegment::Video { .. } => s.video,
        MessageSegment::File { .. } => s.file,
        MessageSegment::Sticker { .. } => s.sticker,
        MessageSegment::Location { .. } => s.location,
        MessageSegment::Contact { .. } => s.contact,
        MessageSegment::Link { .. } => s.link,
        MessageSegment::Face { .. } => s.face,
        MessageSegment::Poke { .. } => s.poke,
        MessageSegment::Forward { .. } => s.forward,
    }
}

/// One segment transformation performed by [`degrade_content`]:
/// which segment kind was replaced, what it became, and a compact
/// `"from→to"` detail string (e.g. `"voice→file"`,
/// `"sticker→text"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Degradation {
    /// Segment kind that was transformed (see
    /// [`segment_kind_name`]).
    pub segment: String,
    /// What it was transformed into: `"file"` or `"text"`.
    pub transformed_to: String,
    /// Compact summary: `"<segment>→<transformed_to>"`.
    pub detail: String,
}

impl Degradation {
    fn new(segment: &MessageSegment, transformed_to: &str) -> Self {
        let kind = segment_kind_name(segment).to_string();
        Self {
            detail: format!("{kind}→{transformed_to}"),
            segment: kind,
            transformed_to: transformed_to.to_string(),
        }
    }
}

/// Degrade `content` for a channel declaring `caps` (design §3.1
/// rule 5 / §5, P7): ONLY segments whose declared support is
/// [`Support::Unsupported`] are transformed — `Native` and
/// `Degraded` segments pass through untouched (`Degraded`
/// conversion happens at the adapter/bridge edge, not here).
///
/// Mapping for an `Unsupported` segment:
/// - `Voice` / `Video` / `Image` → `File { media }` (the media
///   payload preserved verbatim) when `caps.segments.file` is
///   `Native` or `Degraded`; otherwise → `Text` of the segment's
///   plain-text rendering (e.g. `[voice 3s]`).
/// - Every other segment type → `Text` of its plain-text
///   rendering (a `Reply` becomes its `> quote` line; body
///   segments are separate and unaffected).
/// - `Text` always passes through unchanged, whatever its
///   declared support.
///
/// Nothing is dropped: every input segment yields exactly one
/// output segment, and every replacement is recorded, in segment
/// order, in the returned [`Degradation`] list.
pub fn degrade_content(
    content: &MessageContent,
    caps: &ChannelCapabilities,
) -> (MessageContent, Vec<Degradation>) {
    let mut out: Vec<MessageSegment> = Vec::with_capacity(content.0.len());
    let mut degradations: Vec<Degradation> = Vec::new();
    for segment in &content.0 {
        // Text always passes through unchanged.
        if matches!(segment, MessageSegment::Text { .. }) {
            out.push(segment.clone());
            continue;
        }
        if segment_support(segment, caps) != Unsupported {
            out.push(segment.clone());
            continue;
        }
        let file_ok = matches!(caps.segments.file, Native | Degraded);
        let media = match segment {
            MessageSegment::Voice { media, .. }
            | MessageSegment::Video { media, .. }
            | MessageSegment::Image { media, .. } => Some(media),
            _ => None,
        };
        match media {
            Some(media) if file_ok => {
                degradations.push(Degradation::new(segment, "file"));
                out.push(MessageSegment::File { media: media.clone() });
            }
            _ => {
                degradations.push(Degradation::new(segment, "text"));
                out.push(MessageSegment::Text {
                    text: segment_plain_text(segment),
                });
            }
        }
    }
    (MessageContent(out), degradations)
}

/// One normalized channel message (design §4.1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChannelMessage {
    /// Platform message id, stable for the message's lifetime.
    pub message_id: String,
    pub address: ChannelAddress,
    pub author: Actor,
    pub content: MessageContent,
    /// RFC 3339 UTC (adapters normalize today's per-adapter formats
    /// at the edge).
    pub ts: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_ts: Option<String>,
    /// Convenience projection of a `Reply` segment, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// Sanitized original platform payload (credentials stripped by
    /// the producing adapter/bridge, §3.1 rule 4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<serde_json::Value>,
}

// ---------------------------------------------------------------------------
// §3.3 Event envelope
// ---------------------------------------------------------------------------

/// Event kind (§3.3 taxonomy v1). Unknown kinds are preserved
/// verbatim in [`EventKind::Unknown`]: §3.1 rule 2 requires
/// consumers to ignore kinds they do not know, which is only
/// possible if an unknown kind string still deserializes. Serde is
/// implemented by hand (string in / string out) so the catch-all
/// cannot be shadowed by a renamed variant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventKind {
    MessageCreated,
    MessageEdited,
    MessageDeleted,
    ReactionAdded,
    ReactionRemoved,
    MemberJoined,
    MemberLeft,
    MemberAdded,
    MemberRemoved,
    ConversationRenamed,
    ConversationAvatarChanged,
    ConversationCreated,
    Typing,
    Presence,
    ReceiptDelivered,
    ReceiptRead,
    FriendRequest,
    FriendAccepted,
    GroupInvite,
    LoginStateChanged,
    MetaHeartbeat,
    MetaError,
    Unknown(String),
}

impl EventKind {
    pub fn as_str(&self) -> &str {
        match self {
            EventKind::MessageCreated => "message.created",
            EventKind::MessageEdited => "message.edited",
            EventKind::MessageDeleted => "message.deleted",
            EventKind::ReactionAdded => "reaction.added",
            EventKind::ReactionRemoved => "reaction.removed",
            EventKind::MemberJoined => "member.joined",
            EventKind::MemberLeft => "member.left",
            EventKind::MemberAdded => "member.added",
            EventKind::MemberRemoved => "member.removed",
            EventKind::ConversationRenamed => "conversation.renamed",
            EventKind::ConversationAvatarChanged => "conversation.avatar_changed",
            EventKind::ConversationCreated => "conversation.created",
            EventKind::Typing => "typing",
            EventKind::Presence => "presence",
            EventKind::ReceiptDelivered => "receipt.delivered",
            EventKind::ReceiptRead => "receipt.read",
            EventKind::FriendRequest => "friend.request",
            EventKind::FriendAccepted => "friend.accepted",
            EventKind::GroupInvite => "group.invite",
            EventKind::LoginStateChanged => "login.state_changed",
            EventKind::MetaHeartbeat => "meta.heartbeat",
            EventKind::MetaError => "meta.error",
            EventKind::Unknown(s) => s,
        }
    }

    pub fn from_wire(s: &str) -> Self {
        match s {
            "message.created" => EventKind::MessageCreated,
            "message.edited" => EventKind::MessageEdited,
            "message.deleted" => EventKind::MessageDeleted,
            "reaction.added" => EventKind::ReactionAdded,
            "reaction.removed" => EventKind::ReactionRemoved,
            "member.joined" => EventKind::MemberJoined,
            "member.left" => EventKind::MemberLeft,
            "member.added" => EventKind::MemberAdded,
            "member.removed" => EventKind::MemberRemoved,
            "conversation.renamed" => EventKind::ConversationRenamed,
            "conversation.avatar_changed" => EventKind::ConversationAvatarChanged,
            "conversation.created" => EventKind::ConversationCreated,
            "typing" => EventKind::Typing,
            "presence" => EventKind::Presence,
            "receipt.delivered" => EventKind::ReceiptDelivered,
            "receipt.read" => EventKind::ReceiptRead,
            "friend.request" => EventKind::FriendRequest,
            "friend.accepted" => EventKind::FriendAccepted,
            "group.invite" => EventKind::GroupInvite,
            "login.state_changed" => EventKind::LoginStateChanged,
            "meta.heartbeat" => EventKind::MetaHeartbeat,
            "meta.error" => EventKind::MetaError,
            other => EventKind::Unknown(other.to_string()),
        }
    }
}

impl Serialize for EventKind {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for EventKind {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(EventKind::from_wire(&s))
    }
}

/// One event from a channel (design §3.3): one JSON object per SSE
/// `data:` line or drain-response item.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    /// Protocol name: `"bbp"`.
    pub protocol: String,
    /// Protocol version: `1` for BBP v1.
    pub version: u32,
    /// Envelope type: `"event"`.
    #[serde(rename = "type")]
    pub envelope_type: String,
    /// Bridge-minted, unique per bridge instance; dedupe key with
    /// `(channel_id, account_id)`.
    pub event_id: String,
    /// RFC 3339 UTC, bridge clock.
    pub ts: String,
    pub channel_id: String,
    pub account_id: String,
    pub kind: EventKind,
    /// Present for conversation-scoped kinds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<ChannelAddress>,
    /// Who caused the event, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Actor>,
    /// Present for `message.*` and `reaction.*` kinds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<ChannelMessage>,
    /// Kind-specific extras (reaction emoji, new title, …).
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub data: serde_json::Value,
    /// Sanitized platform payload (§3.1 rule 4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<serde_json::Value>,
}

impl EventEnvelope {
    pub fn new(
        event_id: impl Into<String>,
        ts: impl Into<String>,
        channel_id: impl Into<String>,
        account_id: impl Into<String>,
        kind: EventKind,
    ) -> Self {
        Self {
            protocol: "bbp".to_string(),
            version: 1,
            envelope_type: "event".to_string(),
            event_id: event_id.into(),
            ts: ts.into(),
            channel_id: channel_id.into(),
            account_id: account_id.into(),
            kind,
            address: None,
            actor: None,
            message: None,
            data: serde_json::Value::Null,
            raw: None,
        }
    }
}

// ---------------------------------------------------------------------------
// §3.4 / §3.6 Actions (core → channel), §3.5 response envelope
// ---------------------------------------------------------------------------

/// One action the core issues to a channel (design §3.4).
///
/// Serialized adjacently tagged as `{"action": "message.send",
/// "params": {…}}`, which is exactly the field pair
/// [`ActionRequest`] flattens into the §3.6 POST body
/// `{action_id, action, address?, params}` — the variant carries the
/// typed params the design gives each action, and unit variants
/// (no params beyond the request-level address) serialize without a
/// `params` key.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", content = "params")]
pub enum ChannelAction {
    #[serde(rename = "message.send")]
    MessageSend { content: MessageContent },
    #[serde(rename = "message.edit")]
    MessageEdit { message_id: String, content: MessageContent },
    #[serde(rename = "message.delete")]
    MessageDelete { message_id: String, for_everyone: bool },
    #[serde(rename = "message.react")]
    MessageReact { message_id: String, emoji: String },
    #[serde(rename = "message.unreact")]
    MessageUnreact { message_id: String, emoji: String },
    #[serde(rename = "typing.start")]
    TypingStart,
    #[serde(rename = "typing.stop")]
    TypingStop,
    #[serde(rename = "conversation.get")]
    ConversationGet,
    #[serde(rename = "conversation.members")]
    ConversationMembers,
    #[serde(rename = "user.get")]
    UserGet { platform_user_id: String },
    #[serde(rename = "history.list")]
    HistoryList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        /// Bounded backfill, `≤ 100` per the design.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    #[serde(rename = "account.logout")]
    AccountLogout,
    #[serde(rename = "account.status")]
    AccountStatus,
    /// P2 risk gate (whatsapp-personal): the core conveys the
    /// owner's stored risk acknowledgement to the bridge. Sent ONCE
    /// per bridge instance after hello succeeds, and only when the
    /// stored channel carries `risk_acknowledged: true`.
    #[serde(rename = "account.ack_risk")]
    AccountAckRisk { acknowledged: bool },
}

impl ChannelAction {
    /// The wire action name, e.g. `"message.send"`.
    pub fn name(&self) -> &'static str {
        match self {
            ChannelAction::MessageSend { .. } => "message.send",
            ChannelAction::MessageEdit { .. } => "message.edit",
            ChannelAction::MessageDelete { .. } => "message.delete",
            ChannelAction::MessageReact { .. } => "message.react",
            ChannelAction::MessageUnreact { .. } => "message.unreact",
            ChannelAction::TypingStart => "typing.start",
            ChannelAction::TypingStop => "typing.stop",
            ChannelAction::ConversationGet => "conversation.get",
            ChannelAction::ConversationMembers => "conversation.members",
            ChannelAction::UserGet { .. } => "user.get",
            ChannelAction::HistoryList { .. } => "history.list",
            ChannelAction::AccountLogout => "account.logout",
            ChannelAction::AccountStatus => "account.status",
            ChannelAction::AccountAckRisk { .. } => "account.ack_risk",
        }
    }
}

/// The §3.6 `POST /bbp/v1/actions` body: `{action_id, action,
/// address?, params}` (the action's `action`/`params` pair flattens
/// in from [`ChannelAction`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionRequest {
    /// Core-minted correlation id (UUID); the response echoes it
    /// verbatim in [`ActionResponse::echo`].
    pub action_id: String,
    #[serde(flatten)]
    pub action: ChannelAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<ChannelAddress>,
}

impl ActionRequest {
    pub fn new(action_id: impl Into<String>, action: ChannelAction) -> Self {
        Self { action_id: action_id.into(), action, address: None }
    }

    pub fn with_address(mut self, address: ChannelAddress) -> Self {
        self.address = Some(address);
        self
    }
}

/// Status of an action response (§3.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionStatus {
    Ok,
    Failed,
    Unsupported,
}

/// The response envelope every action returns (§3.5). `retcode`
/// bands: 0 ok; 1xxxx transport/auth; 2xxxx platform error (platform
/// code preserved in `data.platform_code`); 3xxxx capability/window
/// (e.g. 3001 reply_window_expired); 4001 unsupported action; 4004
/// unknown conversation; 5001 not_logged_in. Error payloads must not
/// contain credentials.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionResponse {
    pub status: ActionStatus,
    pub retcode: i64,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub data: serde_json::Value,
    /// The `action_id` the core sent — mandatory, echoed verbatim.
    pub echo: String,
}

impl ActionResponse {
    pub fn ok(echo: impl Into<String>, data: serde_json::Value) -> Self {
        Self { status: ActionStatus::Ok, retcode: 0, data, echo: echo.into() }
    }

    pub fn failed(echo: impl Into<String>, retcode: i64, message: impl Into<String>) -> Self {
        Self {
            status: ActionStatus::Failed,
            retcode,
            data: serde_json::json!({ "message": message.into() }),
            echo: echo.into(),
        }
    }

    pub fn unsupported(echo: impl Into<String>) -> Self {
        Self {
            status: ActionStatus::Unsupported,
            retcode: 4001,
            data: serde_json::Value::Null,
            echo: echo.into(),
        }
    }
}

// ---------------------------------------------------------------------------
// §3.7 Hello
// ---------------------------------------------------------------------------

/// Bridge login/lifecycle state (§3.7), also the values the desktop
/// renders.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginState {
    Starting,
    LoggedOut,
    QrPending,
    Connected,
    Error,
    Stopped,
}

/// Response of `GET /bbp/v1/hello` (§3.7) — the only unauthenticated
/// data endpoint. By construction it contains **no account PII** (no
/// uid, no name): account identity is available only via the authed
/// `account.status` action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloResponse {
    pub bridge_id: String,
    pub bridge_version: String,
    pub protocol_versions: Vec<u32>,
    /// Per-boot instance id; matches the instance file (§9).
    pub instance_id: String,
    pub manifest_version: u32,
    pub login_state: LoginState,
    /// Hash of the §5 capability declaration; a change means the
    /// core re-reads the manifest.
    pub capabilities_hash: String,
}

// ---------------------------------------------------------------------------
// §5.1 Capabilities
// ---------------------------------------------------------------------------

/// Three-valued support level (§5.1). `Degraded` = works via
/// adapter/bridge-side conversion (degrade-don't-leak).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    Native,
    Degraded,
    Unsupported,
}

use Support::{Degraded, Native, Unsupported};

/// One [`Support`] per segment type in §4.1.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentSupport {
    pub text: Support,
    pub mention: Support,
    pub reply: Support,
    pub image: Support,
    pub voice: Support,
    pub video: Support,
    pub file: Support,
    pub sticker: Support,
    pub location: Support,
    pub contact: Support,
    pub link: Support,
    pub face: Support,
    pub poke: Support,
    pub forward: Support,
}

impl SegmentSupport {
    pub fn all(support: Support) -> Self {
        Self {
            text: support,
            mention: support,
            reply: support,
            image: support,
            voice: support,
            video: support,
            file: support,
            sticker: support,
            location: support,
            contact: support,
            link: support,
            face: support,
            poke: support,
            forward: support,
        }
    }
}

/// Reaction capability (§5.1): none, any emoji, or a fixed platform
/// set. Serialized as `"none"` / `"any"` / `{"fixed": […]}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReactionSupport {
    None,
    Any,
    Fixed(Vec<String>),
}

/// What may be sent once a business channel's reply window has
/// expired (§5.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutsideWindow {
    TemplateOnly,
    Forbidden,
}

/// A proactive-send constraint of business channels (§5.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyWindow {
    pub window_secs: u64,
    pub outside_window: OutsideWindow,
}

impl ReplyWindow {
    pub fn hours(hours: u64, outside_window: OutsideWindow) -> Self {
        Self { window_secs: hours * 3600, outside_window }
    }
}

/// Default send pacing for personal bridges (§5.1, values per the
/// §8 sketch): pacing reduces — never eliminates — ban risk on
/// unofficial routes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PacingPolicy {
    pub min_interval_ms: u64,
    pub jitter_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_soft_cap: Option<u32>,
}

/// A channel's declared capabilities (§5.1) — data, read by the
/// runner/harness/UI instead of per-channel branches in the core.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChannelCapabilities {
    pub direct_messages: bool,
    pub groups: bool,
    pub threads: bool,
    /// Chars per single message; `None` = no known cap (the core
    /// chunks at its own default).
    pub max_text_len: Option<u32>,
    pub segments: SegmentSupport,
    /// Editing own messages.
    pub edit: Support,
    pub delete_for_everyone: Support,
    pub reactions: ReactionSupport,
    pub typing: bool,
    pub presence: bool,
    pub receipt_delivered: bool,
    pub receipt_read: bool,
    /// Proactive-send constraint of business channels.
    pub reply_window: Option<ReplyWindow>,
    pub media_max_bytes: Option<u64>,
    pub history_backfill: Support,
    pub multi_account: bool,
    /// Personal bridges: default send pacing.
    pub pacing: Option<PacingPolicy>,
}

// ---------------------------------------------------------------------------
// §5.2 Builtin capability tables
// ---------------------------------------------------------------------------

/// Telegram's fixed reaction set (Bot API). The platform list is
/// long and grows; this is the representative core set the design
/// asks for — channels validate reactions against the declared set,
/// so an under-claim here only ever rejects an exotic emoji locally
/// instead of at the platform.
pub const TELEGRAM_REACTIONS: &[&str] = &[
    "👍", "👎", "❤", "🔥", "🥰", "👏", "😁", "🤔", "🤯", "😱", "🤬", "😢", "🎉", "🤩",
    "🤮", "💩", "🙏", "👌", "🕊", "😍", "😴", "😭", "👻", "👀", "🎃", "😇", "🤝", "✍",
    "🤗", "🫡", "🎅", "🎄", "💅", "🤪", "🆒", "💘", "😘", "🙊", "😆",
];

/// Zalo Personal's fixed reaction set: exactly the 14 emojis of
/// `channels/zalo-node/src/util.ts` (`REACTIONS`, lines 35–38) —
/// the single source the bridge itself advertises via `/status`.
pub const ZALO_PERSONAL_REACTIONS: &[&str] = &[
    "❤️", "👍", "😂", "😆", "😮", "😭", "😡", "💩", "🌹", "💔", "👎", "😍", "🤔", "😉",
];

fn fixed(emoji: &[&str]) -> ReactionSupport {
    ReactionSupport::Fixed(emoji.iter().map(|s| s.to_string()).collect())
}

/// Baseline every table starts from: nothing supported; each
/// channel function below opts into exactly what §5.2 declares.
fn base_caps() -> ChannelCapabilities {
    ChannelCapabilities {
        direct_messages: false,
        groups: false,
        threads: false,
        max_text_len: None,
        segments: SegmentSupport::all(Unsupported),
        edit: Unsupported,
        delete_for_everyone: Unsupported,
        reactions: ReactionSupport::None,
        typing: false,
        presence: false,
        receipt_delivered: false,
        receipt_read: false,
        reply_window: None,
        media_max_bytes: None,
        history_backfill: Unsupported,
        multi_account: false,
        pacing: None,
    }
}

/// The §5.2 capability row for a channel id, or `None` for a channel
/// Dias does not have. Covers all channels that exist today —
/// telegram, discord, slack, whatsapp (Cloud), messenger, line,
/// zalo (OA), feishu, zalo-personal, facebook-personal — plus the
/// whatsapp-personal row from the Tier-1 table.
///
/// Reading notes where the §5.2 tables are ambiguous:
/// - The tables' `typing`/`presence`/receipt cells are ●/◐/○ while
///   §5.1 models them as bools: ◐ (partial) reads as `true` — the
///   capability exists, with the partiality noted per channel below.
/// - Segment types the tables never mention for a channel (e.g.
///   `location`, `forward`) stay `Unsupported` unless the channel
///   code itself proves a send path (the §1.2/§1.4 evidence).
/// - `media_max_bytes` is in neither table, so it stays `None`
///   everywhere rather than inventing per-platform numbers.
pub fn builtin_capabilities(channel_id: &str) -> Option<ChannelCapabilities> {
    match channel_id {
        "telegram" => Some(telegram_capabilities()),
        "discord" => Some(discord_capabilities()),
        "slack" => Some(slack_capabilities()),
        "whatsapp" => Some(whatsapp_cloud_capabilities()),
        "messenger" => Some(messenger_capabilities()),
        "line" => Some(line_capabilities()),
        "zalo" => Some(zalo_oa_capabilities()),
        "feishu" => Some(feishu_capabilities()),
        "zalo-personal" => Some(zalo_personal_capabilities()),
        "facebook-personal" => Some(facebook_personal_capabilities()),
        "whatsapp-personal" => Some(whatsapp_personal_capabilities()),
        _ => None,
    }
}

fn telegram_capabilities() -> ChannelCapabilities {
    let mut caps = base_caps();
    caps.direct_messages = true;
    caps.groups = true;
    caps.threads = true; // forum topics (◐ in the table; topics exist)
    caps.max_text_len = Some(4096);
    caps.segments = SegmentSupport {
        text: Native,
        mention: Native,
        reply: Native,
        image: Native,
        voice: Native,
        video: Native,
        file: Native,
        sticker: Native,
        // Bot API sendLocation / sendContact are real send paths.
        location: Native,
        contact: Native,
        link: Native,
        face: Unsupported,
        poke: Unsupported,
        // Bot API forwardMessage is a real send path.
        forward: Native,
    };
    // The table's threads cell is ◐ (forum topics only); that
    // partiality lives in the segment/adapter layer, the bool here
    // records that thread addressing exists.
    caps.edit = Native;
    caps.delete_for_everyone = Native;
    caps.reactions = fixed(TELEGRAM_REACTIONS);
    caps.typing = true;
    caps.presence = false;
    caps
}

fn discord_capabilities() -> ChannelCapabilities {
    // The Tier-1 (serenity) row of §5.2: gateway ingress, guild
    // channels + DMs, threads native.
    let mut caps = base_caps();
    caps.direct_messages = true;
    caps.groups = true;
    caps.threads = true;
    caps.max_text_len = Some(2000);
    caps.segments = SegmentSupport {
        text: Native,
        mention: Native,
        reply: Native, // message reference
        image: Native,
        voice: Degraded, // sent as a file attachment
        video: Native,
        file: Native,
        sticker: Native, // guild stickers
        location: Unsupported,
        contact: Unsupported,
        link: Native,
        face: Degraded, // custom emoji render as text/markup
        poke: Unsupported,
        forward: Unsupported,
    };
    caps.edit = Native; // own messages only
    caps.delete_for_everyone = Native; // own messages only
    caps.reactions = ReactionSupport::Any;
    caps.typing = true;
    // Presence is `false` here even though the Discord gateway
    // platform exposes presence: the v1 gateway adapter emits no
    // Presence envelopes and no consumer exists, so this row
    // records what the adapter actually delivers, not what the
    // platform could do. (P7 truth-in-labeling correction; the
    // model has no platform-vs-adapter distinction.)
    caps.presence = false;
    caps.history_backfill = Native; // REST history per channel
    caps
}

fn slack_capabilities() -> ChannelCapabilities {
    // The Tier-1 (Socket Mode) row of §5.2.
    let mut caps = base_caps();
    caps.direct_messages = true;
    caps.groups = true; // invited channels
    caps.threads = true; // thread_ts
    caps.max_text_len = Some(4000); // ~4 000 practical (40 k hard)
    caps.segments = SegmentSupport {
        text: Native,
        mention: Degraded, // <@id> syntax
        reply: Degraded,   // thread-as-reply
        image: Native,
        voice: Degraded, // as a file
        video: Native,
        file: Native,
        sticker: Unsupported, // custom emoji are reactions, not stickers
        location: Unsupported,
        contact: Unsupported,
        link: Native,
        face: Degraded, // custom emoji
        poke: Unsupported,
        forward: Unsupported,
    };
    caps.edit = Native; // own only, chat.update
    caps.delete_for_everyone = Native; // own only, chat.delete
    caps.reactions = ReactionSupport::Any;
    caps.typing = false; // Slack exposes no bot typing API
    caps.presence = false;
    caps.history_backfill = Degraded; // conversations.history, scope-gated
    caps
}

fn whatsapp_cloud_capabilities() -> ChannelCapabilities {
    // The business channel: the 24 h window with TemplateOnly
    // outside belongs HERE, not to whatsapp-personal (§5.2 note 1).
    let mut caps = base_caps();
    caps.direct_messages = true;
    caps.groups = true; // ◐ in the table
    caps.threads = false;
    caps.max_text_len = Some(4096); // message body
    caps.segments = SegmentSupport {
        text: Native,
        mention: Unsupported,
        reply: Native, // context quoting
        image: Native,
        voice: Native,
        video: Native,
        file: Native,
        sticker: Native,
        // Cloud API location / contacts messages are real send paths.
        location: Native,
        contact: Native,
        link: Native,
        face: Unsupported,
        poke: Unsupported,
        forward: Unsupported,
    };
    caps.edit = Unsupported;
    caps.delete_for_everyone = Unsupported;
    caps.reactions = ReactionSupport::Any;
    caps.typing = true;
    caps.receipt_delivered = true;
    caps.receipt_read = true;
    caps.reply_window = Some(ReplyWindow::hours(24, OutsideWindow::TemplateOnly));
    caps
}

fn messenger_capabilities() -> ChannelCapabilities {
    let mut caps = base_caps();
    caps.direct_messages = true; // Page ↔ user
    caps.groups = true; // ◐ in the table (Page↔user group threads)
    caps.max_text_len = Some(2000);
    caps.segments = SegmentSupport {
        text: Native,
        mention: Unsupported,
        reply: Degraded,
        image: Native,
        voice: Degraded,
        video: Degraded,
        file: Native,
        sticker: Degraded,
        location: Unsupported,
        contact: Unsupported,
        link: Native,
        face: Unsupported,
        poke: Unsupported,
        forward: Unsupported,
    };
    caps.edit = Unsupported;
    caps.delete_for_everyone = Unsupported;
    // The table shows ● for Messenger reactions → Any.
    caps.reactions = ReactionSupport::Any;
    caps.typing = true;
    caps.receipt_delivered = true;
    caps.receipt_read = true;
    // 24 h Page policy window. The design names no outside-window
    // mode for Messenger; standard messaging outside the window is
    // not permitted, so this reads as Forbidden (TemplateOnly is
    // WhatsApp Cloud's concept).
    caps.reply_window = Some(ReplyWindow::hours(24, OutsideWindow::Forbidden));
    caps
}

fn line_capabilities() -> ChannelCapabilities {
    let mut caps = base_caps();
    caps.direct_messages = true;
    caps.groups = true;
    caps.max_text_len = Some(5000);
    caps.segments = SegmentSupport {
        text: Native,
        mention: Unsupported,
        reply: Degraded,
        image: Native,
        voice: Native,
        video: Native,
        file: Native,
        sticker: Native,
        // LINE Messaging API location messages are a real send path.
        location: Native,
        contact: Unsupported,
        link: Native,
        face: Unsupported,
        poke: Unsupported,
        forward: Unsupported,
    };
    caps.edit = Unsupported;
    caps.delete_for_everyone = Unsupported;
    caps.reactions = ReactionSupport::None;
    caps.typing = false;
    caps.receipt_delivered = false;
    caps.receipt_read = true;
    // No reply window: LINE constrains proactive sends by push
    // quota instead (table note) — a quota is not a ReplyWindow.
    caps.reply_window = None;
    caps
}

fn feishu_capabilities() -> ChannelCapabilities {
    // Feishu v1 (the in-core webhook channel): text in/out for DMs
    // and group chats via im/v1/messages + the receive_v1 webhook.
    // Everything else is honestly Unsupported in v1: no media
    // send/receive paths exist in the module, the API usage here
    // implements no reactions, no edit/delete, no typing indicator,
    // and Feishu imposes no reply window on bot messages.
    let mut caps = base_caps();
    caps.direct_messages = true;
    caps.groups = true;
    // 4096 aligns with the Telegram / WhatsApp Cloud rows of this
    // table: a conservative chunk size, far below Feishu's platform
    // text limit, so long replies chunk predictably everywhere.
    caps.max_text_len = Some(4096);
    caps.segments = SegmentSupport {
        text: Native,
        // Inbound @-mentions arrive as placeholders and are resolved
        // to display names inside the text; outbound mentions are
        // plain text, not structured mention segments.
        mention: Degraded,
        reply: Unsupported,
        image: Unsupported,
        voice: Unsupported,
        video: Unsupported,
        file: Unsupported,
        sticker: Unsupported,
        location: Unsupported,
        contact: Unsupported,
        // A URL inside a text message is just text.
        link: Native,
        face: Unsupported,
        poke: Unsupported,
        forward: Unsupported,
    };
    caps.edit = Unsupported;
    caps.delete_for_everyone = Unsupported;
    caps.reactions = ReactionSupport::None;
    caps.typing = false;
    caps.presence = false;
    caps.receipt_delivered = false;
    caps.receipt_read = false;
    caps.reply_window = None;
    caps.history_backfill = Unsupported;
    caps
}

fn zalo_oa_capabilities() -> ChannelCapabilities {
    let mut caps = base_caps();
    caps.direct_messages = true;
    caps.groups = false;
    // Platform-set in the table → no declared cap.
    caps.max_text_len = None;
    caps.segments = SegmentSupport {
        text: Native,
        mention: Unsupported,
        reply: Degraded,
        image: Native,
        voice: Unsupported,
        video: Unsupported,
        file: Native,
        sticker: Native,
        location: Unsupported,
        contact: Unsupported,
        link: Native,
        face: Unsupported,
        poke: Unsupported,
        forward: Unsupported,
    };
    caps.edit = Unsupported;
    caps.delete_for_everyone = Unsupported;
    caps.reactions = ReactionSupport::None;
    caps.typing = false;
    caps.receipt_delivered = true;
    caps.receipt_read = true; // ◐ in the table
    // 48 h follower chat window; outside it the OA cannot message
    // the follower at all → Forbidden.
    caps.reply_window = Some(ReplyWindow::hours(48, OutsideWindow::Forbidden));
    caps
}

fn zalo_personal_capabilities() -> ChannelCapabilities {
    let mut caps = base_caps();
    caps.direct_messages = true;
    caps.groups = true;
    caps.max_text_len = Some(4000); // bridge-enforced
    caps.segments = SegmentSupport {
        text: Native,
        mention: Native,
        reply: Native,
        image: Native,
        voice: Native,
        video: Native,
        file: Native,
        sticker: Native, // keyword search
        location: Unsupported,
        contact: Unsupported,
        link: Native,
        face: Unsupported,
        poke: Unsupported,
        forward: Unsupported,
    };
    caps.edit = Unsupported; // no zca edit
    caps.delete_for_everyone = Native; // undo-message
    caps.reactions = fixed(ZALO_PERSONAL_REACTIONS);
    caps.typing = true;
    caps.presence = true; // ◐ in the table (seen events)
    caps.receipt_delivered = true;
    caps.receipt_read = true;
    caps.history_backfill = Degraded; // old_messages on reconnect
    caps
}

fn facebook_personal_capabilities() -> ChannelCapabilities {
    let mut caps = base_caps();
    caps.direct_messages = true;
    caps.groups = true;
    // Platform-set in the table → no declared cap.
    caps.max_text_len = None;
    caps.segments = SegmentSupport {
        text: Native,
        mention: Native,
        reply: Native, // message_reply
        image: Native,
        voice: Degraded, // voice via file (§5.2)
        video: Native,
        file: Native,
        sticker: Native,
        // fb_send_message covers location in one call (§1.4).
        location: Native,
        contact: Unsupported,
        link: Native, // url via fb_send_message
        face: Degraded, // emoji via fb_send_message
        poke: Unsupported,
        forward: Unsupported,
    };
    caps.edit = Degraded; // fb_edit_message, fire-and-forget
    caps.delete_for_everyone = Native; // fb_unsend
    caps.reactions = ReactionSupport::Any;
    caps.typing = true;
    caps.presence = true; // ◐ in the table; login opts disable it today
    caps.receipt_delivered = true;
    caps.receipt_read = true;
    caps.history_backfill = Degraded; // fb_history
    caps
}

fn whatsapp_personal_capabilities() -> ChannelCapabilities {
    // The personal route: NO reply window (§5.2 note 1) — its real
    // constraint is ban risk, expressed as pacing with the §8
    // sketch values.
    let mut caps = base_caps();
    caps.direct_messages = true;
    caps.groups = true;
    // Platform-set (~65 k) in the table → no declared cap; the core
    // chunks at its own default.
    caps.max_text_len = None;
    caps.segments = SegmentSupport {
        text: Native,
        mention: Native,
        reply: Native,
        image: Native,
        voice: Native,
        video: Native,
        file: Native,
        sticker: Native, // webp
        location: Native,
        contact: Native,
        link: Native,
        face: Unsupported,
        poke: Unsupported,
        forward: Degraded,
    };
    caps.edit = Native;
    caps.delete_for_everyone = Native; // revoke
    caps.reactions = ReactionSupport::Any;
    caps.typing = true;
    caps.presence = true;
    caps.receipt_delivered = true;
    caps.receipt_read = true;
    caps.reply_window = None;
    caps.history_backfill = Degraded; // sync history on link, bounded
    caps.pacing = Some(PacingPolicy {
        min_interval_ms: 1200,
        jitter_ms: 800,
        daily_soft_cap: Some(250),
    });
    caps
}

// ---------------------------------------------------------------------------
// §8 Bridge manifest
// ---------------------------------------------------------------------------

/// Whether a channel is an external bridge or built into the core
/// (§8: `"bridge"` / `"builtin"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManifestKind {
    Bridge,
    Builtin,
}

/// Which world a channel belongs to (§8): personal-account channels
/// and business channels are labeled separately and never blurred.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelWorld {
    Personal,
    Business,
}

/// How a bridge binary is run (§8 `runtime`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestRuntime {
    /// e.g. `"sea-binary"`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
}

/// How the core reaches a bridge (§8 `transport`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestTransport {
    #[serde(rename = "type")]
    pub transport_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_port: Option<u16>,
}

/// One secret a bridge needs (§8 `secrets`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestSecret {
    pub key: String,
    /// e.g. `"per-boot"`.
    pub storage: String,
    pub required: bool,
}

/// One declared login flow (§8 `login_flows`); its `steps` are the
/// §6 step kinds in order, e.g. `"display_and_wait:qr_png"`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginFlow {
    pub id: String,
    pub label_i18n: String,
    pub steps: Vec<String>,
}

/// A channel's `bridge.json` manifest (§8) — the same struct
/// in-core channels construct from Rust constants. Read by the core
/// and the desktop **without executing bridge code**; in P0 it is
/// serde-only (discovery/supervision land in later phases).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChannelManifest {
    pub manifest_version: u32,
    pub id: String,
    pub display_name: String,
    pub kind: ManifestKind,
    pub version: String,
    pub protocol_versions: Vec<u32>,
    pub world: ChannelWorld,
    /// Unofficial (personal-account impersonation) — renders the
    /// risk badge + connect-time warning.
    pub unofficial: bool,
    pub runtime: ManifestRuntime,
    pub transport: ManifestTransport,
    /// State directory name under `$DIAS_HOME`.
    pub state_dir: String,
    /// JSON Schema for per-account config, rendered by the
    /// login/config UI and validated by the core.
    pub config_schema: serde_json::Value,
    pub secrets: Vec<ManifestSecret>,
    pub capabilities: ChannelCapabilities,
    pub login_flows: Vec<LoginFlow>,
    /// Action names (§3.4) the channel implements.
    pub actions: Vec<String>,
    /// Event kinds (§3.3) the channel can emit.
    pub events: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pacing: Option<PacingPolicy>,
}

impl ChannelManifest {
    /// The builtin manifest for the Zalo Personal bridge (§8, §10.2
    /// step 2) — the same declaration the bridge ships as
    /// `channels/zalo-node/bridge.json`; the two are pinned equal on
    /// capabilities by a test in `server::bridges`. Field values per
    /// the P1 spec: BBP protocol 1, loopback HTTP on the bridge's
    /// long-standing port 17890, per-boot token secret, QR login.
    pub fn builtin_zalo_personal() -> Self {
        Self {
            manifest_version: 1,
            id: "zalo-personal".to_string(),
            display_name: "Zalo Personal".to_string(),
            kind: ManifestKind::Bridge,
            version: "0.1.0".to_string(),
            protocol_versions: vec![1],
            world: ChannelWorld::Personal,
            unofficial: true,
            runtime: ManifestRuntime {
                kind: "sea-binary".to_string(),
                asset: Some("zalo-node-bridge".to_string()),
                entry: None,
            },
            transport: ManifestTransport {
                transport_type: "http".to_string(),
                bind: Some("127.0.0.1".to_string()),
                default_port: Some(17890),
            },
            state_dir: "zalo_personal".to_string(),
            config_schema: serde_json::json!({ "type": "object", "properties": {} }),
            secrets: vec![ManifestSecret {
                key: "bridge_token".to_string(),
                storage: "per-boot".to_string(),
                required: true,
            }],
            capabilities: builtin_capabilities("zalo-personal")
                .expect("zalo-personal has a builtin capability table"),
            login_flows: vec![LoginFlow {
                id: "qr".to_string(),
                label_i18n: "loginFlow.qrTitle".to_string(),
                steps: vec!["display_and_wait:qr_png".to_string()],
            }],
            actions: [
                "message.send",
                "message.delete",
                "message.react",
                "message.unreact",
                "typing.start",
                "typing.stop",
                "conversation.get",
                "conversation.members",
                "user.get",
                "history.list",
                "account.logout",
                "account.status",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            events: [
                "message.created",
                "message.deleted",
                "reaction.added",
                "reaction.removed",
                "typing",
                "receipt.delivered",
                "receipt.read",
                "friend.request",
                "friend.accepted",
                "login.state_changed",
                "meta.heartbeat",
                "meta.error",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            pacing: None,
        }
    }

    /// The builtin manifest for the WhatsApp Personal bridge (P2) —
    /// mirrors [`ChannelManifest::builtin_zalo_personal`], built
    /// from [`whatsapp_personal_capabilities`]; the bridge ships the
    /// same declaration as `channels/whatsapp-node/bridge.json` and
    /// the two are pinned equal on capabilities by a drift-guard
    /// test in `server::bridges`. BBP protocol 1, loopback HTTP on
    /// port 17891, per-boot token secret, QR + pairing-code login,
    /// pacing from the §5.2 personal row (ban-risk constraint).
    pub fn builtin_whatsapp_personal() -> Self {
        let pacing = PacingPolicy {
            min_interval_ms: 1200,
            jitter_ms: 800,
            daily_soft_cap: Some(250),
        };
        Self {
            manifest_version: 1,
            id: "whatsapp-personal".to_string(),
            display_name: "WhatsApp Personal".to_string(),
            kind: ManifestKind::Bridge,
            version: "0.1.0".to_string(),
            protocol_versions: vec![1],
            world: ChannelWorld::Personal,
            unofficial: true,
            runtime: ManifestRuntime {
                kind: "sea-binary".to_string(),
                asset: Some("whatsapp-node-bridge".to_string()),
                entry: None,
            },
            transport: ManifestTransport {
                transport_type: "http".to_string(),
                bind: Some("127.0.0.1".to_string()),
                default_port: Some(17891),
            },
            state_dir: "whatsapp_personal".to_string(),
            config_schema: serde_json::json!({ "type": "object", "properties": {} }),
            secrets: vec![ManifestSecret {
                key: "bridge_token".to_string(),
                storage: "per-boot".to_string(),
                required: true,
            }],
            capabilities: whatsapp_personal_capabilities(),
            login_flows: vec![
                LoginFlow {
                    id: "qr".to_string(),
                    label_i18n: "loginFlow.qrTitle".to_string(),
                    steps: vec!["display_and_wait:qr_png".to_string()],
                },
                LoginFlow {
                    id: "pairing".to_string(),
                    label_i18n: "loginFlow.pairingTitle".to_string(),
                    steps: vec![
                        "user_input:phone".to_string(),
                        "display_and_wait:code".to_string(),
                    ],
                },
            ],
            actions: [
                "message.send",
                "message.edit",
                "message.react",
                "message.delete",
                "typing.start",
                "conversation.get",
                "conversation.members",
                "user.get",
                "account.status",
                "account.logout",
                "account.login.start",
                "account.ack_risk",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            events: [
                "message.created",
                "message.deleted",
                "reaction.added",
                "typing",
                "receipt.delivered",
                "receipt.read",
                "login.state_changed",
                "meta.heartbeat",
                "meta.error",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            pacing: Some(pacing),
        }
    }

    /// The builtin manifest for the Facebook Personal bridge (P5) —
    /// mirrors the other builtin bridge manifests, built from
    /// [`facebook_personal_capabilities`]; the bridge ships the
    /// same declaration as `channels/facebook-personal/bridge.json`
    /// and the two are pinned equal on capabilities by a drift-guard
    /// test in `server::bridges`. Deliberate differences from the
    /// Zalo/WhatsApp manifests, per design §10.3: the BBP listener
    /// lives in the SAME process as the MCP stdio server (stdout
    /// belongs to MCP), and the manifest declares no fixed port
    /// (`default_port: None`) — the bridge announces the ACTUAL
    /// bound loopback port (17892 by default, env-overridable)
    /// through `facebook_personal/bbp-endpoint.json`; login is phase-A
    /// `external_instructions` (import cookies / run the login
    /// helper out-of-app) plus a `verify` recheck — there is no QR
    /// flow and no risk-acknowledgement gate. (P6 adds a second,
    /// core-side `cookies_import` flow for the in-app import; see the
    /// `login_flows` field below.)
    pub fn builtin_facebook_personal() -> Self {
        Self {
            manifest_version: 1,
            id: "facebook-personal".to_string(),
            display_name: "Facebook Personal".to_string(),
            kind: ManifestKind::Bridge,
            version: "0.1.0".to_string(),
            protocol_versions: vec![1],
            world: ChannelWorld::Personal,
            unofficial: true,
            runtime: ManifestRuntime {
                kind: "sea-binary".to_string(),
                asset: Some("facebook-personal-bridge".to_string()),
                entry: None,
            },
            transport: ManifestTransport {
                transport_type: "http".to_string(),
                bind: Some("127.0.0.1".to_string()),
                default_port: None,
            },
            state_dir: "facebook_personal".to_string(),
            config_schema: serde_json::json!({ "type": "object", "properties": {} }),
            secrets: vec![ManifestSecret {
                key: "bridge_token".to_string(),
                storage: "per-boot".to_string(),
                required: true,
            }],
            capabilities: facebook_personal_capabilities(),
            login_flows: vec![
                LoginFlow {
                    id: "external_instructions".to_string(),
                    label_i18n: "loginFlow.externalTitle".to_string(),
                    steps: vec![
                        "external_instructions:import_cookies".to_string(),
                        "verify".to_string(),
                    ],
                },
                // BBP P6 (additive): the phase-B in-app cookie import.
                // The step string `cookies_import` is not a §6 step
                // kind; the login-flows endpoint expands it into the
                // typed `cookies_import` step (with the per-request
                // `server_action`, which depends on whether this
                // install can locate the bridge's import-cookies CLI).
                // The bridge's own bridge.json keeps declaring only
                // the phase-A flow — the drift guard in
                // `server::bridges` pins capabilities (and id) only,
                // so this core-side flow does not drift it.
                LoginFlow {
                    id: "cookies_import".to_string(),
                    label_i18n: "loginFlow.cookiesTitle".to_string(),
                    steps: vec!["cookies_import".to_string(), "verify".to_string()],
                },
            ],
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
                "account.logout",
                "account.status",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            events: [
                "message.created",
                "message.deleted",
                "reaction.added",
                "reaction.removed",
                "typing",
                "receipt.read",
                "member.added",
                "member.left",
                "conversation.renamed",
                "login.state_changed",
                "meta.heartbeat",
                "meta.error",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            pacing: None,
        }
    }
}

// ---------------------------------------------------------------------------
// §4.3 Conversions to/from today's InboundMessage
// ---------------------------------------------------------------------------

impl ChannelMessage {
    /// Project today's [`InboundMessage`] into the BBP model (§4.3).
    ///
    /// - `conversation_id` = the inbound `chat_id`; `account_id` is
    ///   `"default"` (existing channels are single-account).
    /// - `author.platform_user_id` reuses the `sender` label when
    ///   present, else `""`. This is the documented lossy seam:
    ///   `InboundMessage` carries no stable sender id — `sender` is a
    ///   display label (§1.1) — so the projection cannot invent one;
    ///   adapters progressively fill the real id as they migrate.
    /// - Content is one `Text` segment (when the text is non-empty)
    ///   followed by one `Image` segment per inbound image, with the
    ///   base64 payload as an [`MediaSource::Inline`] source.
    /// - `ts` passes through untouched: adapters emit mixed formats
    ///   today (§4.3 promises normalization at the adapter edge as
    ///   they migrate) and this conversion must not invent or
    ///   rewrite timestamps.
    pub fn from_inbound(
        channel_id: &str,
        kind: ConversationKind,
        msg: &InboundMessage,
    ) -> ChannelMessage {
        let mut segments = Vec::new();
        if !msg.text.is_empty() {
            segments.push(MessageSegment::Text { text: msg.text.clone() });
        }
        for image in &msg.images {
            segments.push(MessageSegment::Image {
                media: MediaRef::inline(Some(image.mime.clone()), image.data_base64.clone()),
                caption: None,
            });
        }
        ChannelMessage {
            message_id: msg.id.clone(),
            address: ChannelAddress::new(
                channel_id,
                "default",
                msg.chat_id.clone(),
                kind,
            ),
            author: Actor {
                platform_user_id: msg.sender.clone().unwrap_or_default(),
                display_name: msg.sender.clone(),
                avatar_url: None,
                is_bot: msg.sender_is_bot,
            },
            content: MessageContent(segments),
            ts: msg.ts.clone().unwrap_or_default(),
            edited_ts: None,
            reply_to: None,
            raw: None,
        }
    }

    /// Project back into today's [`InboundMessage`] (§4.3): the
    /// pipeline below the seam still consumes the old shape during
    /// the dual-stack migration.
    ///
    /// - `text` is the derived [`MessageContent::plain_text`].
    /// - Only `Image` segments with an [`MediaSource::Inline`]
    ///   source project back to `images` (the old model can only
    ///   carry downloaded base64); Url/Path/Native media have no
    ///   representation there and appear only in the derived text.
    /// - Asymmetry, deliberately not papered over: `ChannelMessage`
    ///   has no `language_code` field in the design, so the
    ///   projection yields `language_code: None` (only Telegram
    ///   fills it today, at its own adapter edge). No field was
    ///   added to the design's struct to force symmetry.
    /// - An image segment without a mime projects as
    ///   `application/octet-stream`.
    pub fn to_inbound(&self) -> InboundMessage {
        let images = self
            .content
            .0
            .iter()
            .filter_map(|segment| match segment {
                MessageSegment::Image {
                    media: MediaRef { mime, source: MediaSource::Inline { data_base64 }, .. },
                    ..
                } => Some(MessageImage {
                    mime: mime
                        .clone()
                        .unwrap_or_else(|| "application/octet-stream".to_string()),
                    data_base64: data_base64.clone(),
                }),
                _ => None,
            })
            .collect();
        InboundMessage {
            id: self.message_id.clone(),
            chat_id: self.address.conversation_id.clone(),
            // Sender identity for admission / routine filters /
            // self-echo: the display name when the adapter supplied
            // one (Discord gateway, Slack — prompts render it), else
            // the stable platform user id. Bridges that wire actors
            // with ONLY a platform id (facebook-personal,
            // whatsapp-personal, zalo-personal without a name)
            // previously projected `sender: None` for every message,
            // which admission classifies as SenderKind::Unknown —
            // allowlists and sender filters could never match them.
            sender: self
                .author
                .display_name
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    if self.author.platform_user_id.trim().is_empty() {
                        None
                    } else {
                        Some(self.author.platform_user_id.clone())
                    }
                }),
            text: self.content.plain_text(),
            ts: if self.ts.is_empty() { None } else { Some(self.ts.clone()) },
            language_code: None,
            image_file_id: None,
            images,
            // The author's platform bot flag, when the producing
            // adapter wired one into `Actor.is_bot` (Discord
            // gateway: serenity `User.bot`, IDEA 2 review V1).
            // Adapters whose model actors carry no signal leave it
            // false; adapters that parse a flag natively into
            // `InboundMessage` (Telegram/Discord poll) set it at
            // their own edge instead.
            sender_is_bot: self.author.is_bot,
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn addr(channel: &str, conversation: &str, kind: ConversationKind) -> ChannelAddress {
        ChannelAddress::new(channel, "default", conversation, kind)
    }

    fn actor(id: &str, name: &str) -> Actor {
        Actor {
            platform_user_id: id.to_string(),
            display_name: Some(name.to_string()),
            avatar_url: None,
            is_bot: false,
        }
    }

    fn message(
        channel: &str,
        conversation: &str,
        kind: ConversationKind,
        content: Vec<MessageSegment>,
    ) -> ChannelMessage {
        ChannelMessage {
            message_id: "m-1".to_string(),
            address: addr(channel, conversation, kind),
            author: actor("u-1", "Alice"),
            content: MessageContent(content),
            ts: "2026-10-27T15:04:05Z".to_string(),
            edited_ts: None,
            reply_to: None,
            raw: None,
        }
    }

    fn round_trip<T>(value: &T) -> T
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
    {
        let text = serde_json::to_string(value).expect("serialize");
        let back: T = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(*value, back, "round-trip via {text}");
        back
    }

    fn url_media(url: &str) -> MediaRef {
        MediaRef::url(url.to_string())
    }

    // -- ChannelMessage shapes -------------------------------------------

    #[test]
    fn channel_message_telegram_text_dm_round_trip() {
        let msg = message(
            "telegram",
            "4242",
            ConversationKind::Direct,
            vec![MessageSegment::Text { text: "hello".to_string() }],
        );
        round_trip(&msg);
    }

    #[test]
    fn channel_message_telegram_photo_with_caption_round_trip() {
        let mut media = MediaRef::inline(Some("image/jpeg".to_string()), "QUJD".to_string());
        media.name = Some("photo.jpg".to_string());
        let msg = message(
            "telegram",
            "4242",
            ConversationKind::Direct,
            vec![MessageSegment::Image { media, caption: Some("look at this".to_string()) }],
        );
        round_trip(&msg);
    }

    #[test]
    fn channel_message_zalo_personal_quote_round_trip() {
        let msg = message(
            "zalo-personal",
            "thread-9",
            ConversationKind::Group,
            vec![
                MessageSegment::Reply {
                    message_id: "m-0".to_string(),
                    quote: Some(Box::new(MessageContent::text("original text"))),
                },
                MessageSegment::Text { text: "my reply".to_string() },
            ],
        );
        let back = round_trip(&msg);
        assert_eq!(back.content.plain_text(), "> original text\nmy reply");
    }

    #[test]
    fn channel_message_discord_file_attachment_round_trip() {
        let mut media = url_media("https://cdn.example/report.pdf");
        media.name = Some("report.pdf".to_string());
        media.mime = Some("application/pdf".to_string());
        let msg = message(
            "discord",
            "chan-7",
            ConversationKind::Channel,
            vec![MessageSegment::File { media }],
        );
        round_trip(&msg);
    }

    #[test]
    fn channel_message_forward_round_trip() {
        let forwarded = message(
            "telegram",
            "111",
            ConversationKind::Direct,
            vec![MessageSegment::Text { text: "forwarded body".to_string() }],
        );
        let msg = message(
            "telegram",
            "222",
            ConversationKind::Group,
            vec![MessageSegment::Forward {
                messages: vec![forwarded],
                origin: Some("111".to_string()),
            }],
        );
        round_trip(&msg);
    }

    // -- Every MessageSegment variant -------------------------------------

    #[test]
    fn every_segment_variant_round_trips() {
        let segments: Vec<MessageSegment> = vec![
            MessageSegment::Text { text: "hi".to_string() },
            MessageSegment::Mention { user_id: "u-2".to_string(), display_name: Some("Bob".to_string()) },
            MessageSegment::Mention { user_id: "u-3".to_string(), display_name: None },
            MessageSegment::Reply {
                message_id: "m-0".to_string(),
                quote: Some(Box::new(MessageContent::text("quoted"))),
            },
            MessageSegment::Reply { message_id: "m-0".to_string(), quote: None },
            MessageSegment::Image { media: url_media("https://x/img.png"), caption: None },
            MessageSegment::Voice { media: url_media("https://x/a.ogg"), duration_ms: Some(3000) },
            MessageSegment::Video {
                media: url_media("https://x/v.mp4"),
                duration_ms: Some(9000),
                thumb: Some(url_media("https://x/t.jpg")),
            },
            MessageSegment::File { media: MediaRef {
                name: Some("a.zip".to_string()),
                mime: None,
                size: Some(12),
                sha256: None,
                source: MediaSource::Path { path: "/dias/home/a.zip".to_string() },
            } },
            MessageSegment::Sticker {
                media: None,
                native_id: Some("st-1".to_string()),
                keyword: Some("wave".to_string()),
            },
            MessageSegment::Location { lat: 10.5, lon: 106.5, label: Some("Saigon".to_string()) },
            MessageSegment::Contact { user_id: "u-9".to_string(), display_name: "Carol".to_string() },
            MessageSegment::Link {
                url: "https://example.com".to_string(),
                title: Some("Example".to_string()),
                media: None,
            },
            MessageSegment::Face { face_id: "smile".to_string(), name: Some("smile".to_string()) },
            MessageSegment::Poke { user_id: Some("u-2".to_string()) },
            MessageSegment::Forward { messages: vec![], origin: None },
        ];
        for segment in &segments {
            round_trip(segment);
            // Each variant also round-trips inside a content array.
            round_trip(&MessageContent(vec![segment.clone()]));
        }
        // Every MediaSource variant round-trips inside a MediaRef.
        for source in [
            MediaSource::Inline { data_base64: "QUJD".to_string() },
            MediaSource::Url { url: "https://x/f".to_string() },
            MediaSource::Path { path: "/dias/home/f".to_string() },
            MediaSource::Native { native_id: "n-1".to_string() },
        ] {
            round_trip(&MediaRef {
                name: None,
                mime: Some("image/png".to_string()),
                size: None,
                sha256: None,
                source,
            });
        }
    }

    // -- plain_text (§4.2) -------------------------------------------------

    fn plain(segments: Vec<MessageSegment>) -> String {
        MessageContent(segments).plain_text()
    }

    #[test]
    fn plain_text_video_carries_analysable_source() {
        // Path source: rendered with the path and the tool hint.
        let path_media = MediaRef {
            name: Some("clip.mp4".into()),
            mime: Some("video/mp4".into()),
            size: None,
            sha256: None,
            source: MediaSource::Path { path: "/dias/home/uploads/1-clip.mp4".into() },
        };
        assert_eq!(
            plain(vec![MessageSegment::Video { media: path_media, duration_ms: Some(9000), thumb: None }]),
            "[video: /dias/home/uploads/1-clip.mp4 — call video_analyze with this source to analyse its content]"
        );
        // No analysable source (inline bytes / native handle): the
        // honest bare placeholder — no source is invented, and a
        // thumbnail alone does not become the video's source.
        let inline_media = MediaRef::inline(Some("video/mp4".into()), "QUJD".into());
        assert_eq!(
            plain(vec![MessageSegment::Video {
                media: inline_media,
                duration_ms: None,
                thumb: Some(url_media("https://x/t.jpg")),
            }]),
            "[video]"
        );
        let native_media = MediaRef {
            name: None,
            mime: None,
            size: None,
            sha256: None,
            source: MediaSource::Native { native_id: "n-1".into() },
        };
        assert_eq!(
            plain(vec![MessageSegment::Video { media: native_media, duration_ms: None, thumb: None }]),
            "[video]"
        );
    }

    #[test]
    fn plain_text_projection_per_segment_type() {
        assert_eq!(plain(vec![MessageSegment::Text { text: "verbatim".into() }]), "verbatim");
        assert_eq!(
            plain(vec![MessageSegment::Mention { user_id: "u-2".into(), display_name: Some("Bob".into()) }]),
            "@Bob"
        );
        assert_eq!(
            plain(vec![MessageSegment::Mention { user_id: "u-2".into(), display_name: None }]),
            "@u-2"
        );
        // Reply: quote line + body.
        assert_eq!(
            plain(vec![
                MessageSegment::Reply {
                    message_id: "m-0".into(),
                    quote: Some(Box::new(MessageContent::text("quoted words"))),
                },
                MessageSegment::Text { text: "body".into() },
            ]),
            "> quoted words\nbody"
        );
        assert_eq!(
            plain(vec![MessageSegment::Image { media: url_media("https://x/i"), caption: None }]),
            "[image]"
        );
        assert_eq!(
            plain(vec![MessageSegment::Image {
                media: url_media("https://x/i"),
                caption: Some("a cat".into()),
            }]),
            "[image: a cat]"
        );
        // Voice duration floors to whole seconds.
        assert_eq!(
            plain(vec![MessageSegment::Voice { media: url_media("https://x/v"), duration_ms: Some(5500) }]),
            "[voice 5s]"
        );
        assert_eq!(
            plain(vec![MessageSegment::Voice { media: url_media("https://x/v"), duration_ms: None }]),
            "[voice]"
        );
        assert_eq!(
            plain(vec![MessageSegment::Video { media: url_media("https://x/v"), duration_ms: None, thumb: None }]),
            "[video: https://x/v — call video_analyze with this source to analyse its content]"
        );
        let mut named = url_media("https://x/f");
        named.name = Some("report.pdf".to_string());
        assert_eq!(plain(vec![MessageSegment::File { media: named }]), "[file: report.pdf]");
        assert_eq!(
            plain(vec![MessageSegment::File { media: url_media("https://x/f") }]),
            "[file]"
        );
        assert_eq!(
            plain(vec![MessageSegment::Sticker { media: None, native_id: None, keyword: Some("wave".into()) }]),
            "[sticker: wave]"
        );
        assert_eq!(
            plain(vec![MessageSegment::Sticker { media: None, native_id: Some("st-7".into()), keyword: None }]),
            "[sticker: st-7]"
        );
        assert_eq!(
            plain(vec![MessageSegment::Location { lat: 1.5, lon: 2.5, label: Some("Home".into()) }]),
            "[location: Home]"
        );
        assert_eq!(
            plain(vec![MessageSegment::Location { lat: 1.5, lon: 2.5, label: None }]),
            "[location: 1.5,2.5]"
        );
        assert_eq!(
            plain(vec![MessageSegment::Contact { user_id: "u-9".into(), display_name: "Carol".into() }]),
            "[contact: Carol]"
        );
        assert_eq!(
            plain(vec![MessageSegment::Link { url: "https://example.com/x".into(), title: None, media: None }]),
            "https://example.com/x"
        );
        assert_eq!(
            plain(vec![MessageSegment::Face { face_id: "f-1".into(), name: Some("smile".into()) }]),
            "smile"
        );
        assert_eq!(
            plain(vec![MessageSegment::Face { face_id: "f-1".into(), name: None }]),
            "[face]"
        );
        assert_eq!(plain(vec![MessageSegment::Poke { user_id: None }]), "[poke]");
        assert_eq!(
            plain(vec![MessageSegment::Forward { messages: vec![], origin: None }]),
            "[forwarded]"
        );
        // Segments concatenate with no separator (pieces of one message).
        assert_eq!(
            plain(vec![
                MessageSegment::Text { text: "hi ".into() },
                MessageSegment::Mention { user_id: "u-2".into(), display_name: Some("Bob".into()) },
            ]),
            "hi @Bob"
        );
    }

    // -- InboundMessage conversions (§4.3) --------------------------------

    fn sample_inbound() -> InboundMessage {
        InboundMessage {
            id: "in-1".to_string(),
            chat_id: "chat-55".to_string(),
            sender: Some("Alice".to_string()),
            text: "see this".to_string(),
            ts: Some("2026-10-27T15:04:05Z".to_string()),
            language_code: Some("en".to_string()),
            image_file_id: None,
            images: vec![
                MessageImage { mime: "image/png".to_string(), data_base64: "AAA=".to_string() },
                MessageImage { mime: "image/jpeg".to_string(), data_base64: "BBB=".to_string() },
            ],
            sender_is_bot: false,
        }
    }

    #[test]
    fn inbound_to_channel_to_inbound_preserves_text_and_images() {
        let inbound = sample_inbound();
        let channel = ChannelMessage::from_inbound("telegram", ConversationKind::Direct, &inbound);
        assert_eq!(channel.address.conversation_id, "chat-55");
        assert_eq!(channel.address.account_id, "default");
        assert_eq!(channel.author.display_name.as_deref(), Some("Alice"));
        // Documented lossy seam: no stable sender id exists in
        // InboundMessage, so platform_user_id reuses the label.
        assert_eq!(channel.author.platform_user_id, "Alice");
        assert_eq!(channel.content.0.len(), 3); // text + 2 images

        let back = channel.to_inbound();
        assert_eq!(back.chat_id, inbound.chat_id);
        // to_inbound text is the derived plain_text() (§4.3): the
        // original text verbatim plus one [image] placeholder per
        // image segment — the original text is preserved as the
        // leading part, the images themselves as `images` below.
        assert_eq!(back.text, channel.content.plain_text());
        assert!(back.text.starts_with(&inbound.text));
        assert_eq!(back.images.len(), 2);
        assert_eq!(back.images[0].mime, "image/png");
        assert_eq!(back.images[0].data_base64, "AAA=");
        assert_eq!(back.images[1].mime, "image/jpeg");
        assert_eq!(back.images[1].data_base64, "BBB=");
        assert_eq!(back.ts.as_deref(), Some("2026-10-27T15:04:05Z"));
        // Deliberate asymmetry: ChannelMessage has no language_code.
        assert_eq!(back.language_code, None);
    }

    #[test]
    fn bot_flag_round_trips_through_the_morphism_seam() {
        // IDEA 2 review V1: an adapter-wired bot flag must survive
        // InboundMessage -> ChannelMessage -> InboundMessage (and
        // the reverse projection must read `Actor.is_bot`), or the
        // Discord gateway path classifies bot authors as human.
        let mut inbound = sample_inbound();
        inbound.sender_is_bot = true;
        let channel = ChannelMessage::from_inbound("discord", ConversationKind::Channel, &inbound);
        assert!(channel.author.is_bot, "from_inbound must carry the flag");
        assert!(channel.to_inbound().sender_is_bot, "to_inbound must project it back");

        // Legacy actor payloads without the field load as human.
        let legacy: Actor = serde_json::from_str(
            r#"{"platform_user_id":"u-9","display_name":"Old"}"#,
        )
        .expect("legacy actor parses");
        assert!(!legacy.is_bot);
    }

    #[test]
    fn channel_to_inbound_to_channel_preserves_text_and_images() {
        let channel = message(
            "discord",
            "chan-7",
            ConversationKind::Channel,
            vec![
                MessageSegment::Text { text: "with pic".to_string() },
                MessageSegment::Image {
                    media: MediaRef::inline(Some("image/png".to_string()), "ZZZ=".to_string()),
                    caption: None,
                },
            ],
        );
        let inbound = channel.to_inbound();
        assert_eq!(inbound.text, "with pic[image]");
        assert_eq!(inbound.images.len(), 1);

        let back = ChannelMessage::from_inbound("discord", ConversationKind::Channel, &inbound);
        // The re-ingested text segment carries the derived text
        // (placeholder included) verbatim: this seam is lossy exactly
        // here, which is why adapters migrate to native segments
        // instead of round-tripping derived text (§4.3). The text
        // content and the image itself survive unchanged.
        assert!(matches!(&back.content.0[0], MessageSegment::Text { text } if text == "with pic[image]"));
        let images: Vec<&MessageSegment> = back
            .content
            .0
            .iter()
            .filter(|s| matches!(s, MessageSegment::Image { .. }))
            .collect();
        assert_eq!(images.len(), 1);
        match images[0] {
            MessageSegment::Image { media, .. } => {
                assert_eq!(media.mime.as_deref(), Some("image/png"));
                assert!(matches!(&media.source, MediaSource::Inline { data_base64 } if data_base64 == "ZZZ="));
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn to_inbound_falls_back_to_platform_user_id_when_no_display_name() {
        // Bridges whose actors carry only a platform id (no display
        // name — facebook-personal and whatsapp-personal wire their
        // actors exactly that way) must still yield a sender
        // identity: `sender: None` classifies as SenderKind::Unknown
        // in admission and can never match an allowlist or a routine
        // sender filter.
        let mut channel = message(
            "whatsapp-personal",
            "12345@s.whatsapp.net",
            ConversationKind::Direct,
            vec![MessageSegment::Text {
                text: "hi".to_string(),
            }],
        );
        channel.author = Actor {
            platform_user_id: "12345".to_string(),
            display_name: None,
            avatar_url: None,
            is_bot: false,
        };
        assert_eq!(channel.to_inbound().sender.as_deref(), Some("12345"));

        // A present display name still wins (existing behaviour for
        // Discord gateway / Slack, whose prompts render the name).
        channel.author.display_name = Some("Alice".to_string());
        assert_eq!(channel.to_inbound().sender.as_deref(), Some("Alice"));
    }

    #[test]
    fn from_inbound_without_sender_uses_empty_platform_user_id() {
        let mut inbound = sample_inbound();
        inbound.sender = None;
        inbound.text = String::new();
        inbound.images = vec![];
        let channel = ChannelMessage::from_inbound("line", ConversationKind::Direct, &inbound);
        assert_eq!(channel.author.platform_user_id, "");
        assert_eq!(channel.author.display_name, None);
        assert!(channel.content.is_empty());
    }

    // -- Routing strings (§3.2) --------------------------------------------

    #[test]
    fn routing_and_legacy_session_id_formats() {
        let a = addr("telegram", "4242", ConversationKind::Direct);
        assert_eq!(a.routing_string(), "chan:telegram:default:4242");
        assert_eq!(a.legacy_session_id(), "chan_telegram_4242");
    }

    #[test]
    fn routing_string_parse_round_trips() {
        // Conversation id containing ':' (Messenger-style composite):
        // split happens on the first two colons only.
        let a = ChannelAddress::new(
            "messenger",
            "default",
            "page-1:user-9",
            ConversationKind::Group,
        );
        let parsed = ChannelAddress::parse_routing_string(&a.routing_string())
            .expect("routing string parses");
        assert_eq!(parsed.channel_id, "messenger");
        assert_eq!(parsed.account_id, "default");
        assert_eq!(parsed.conversation_id, "page-1:user-9");
        // Kind/thread are not encoded in the string (documented loss).
        assert_eq!(parsed.conversation_kind, ConversationKind::Direct);
        assert_eq!(parsed.thread_id, None);

        let group = addr("zalo-personal", "g-123", ConversationKind::Group);
        let parsed = ChannelAddress::parse_routing_string(&group.routing_string()).unwrap();
        assert_eq!(parsed.conversation_id, "g-123");
        assert_eq!(parsed.routing_string(), group.routing_string());

        assert_eq!(ChannelAddress::parse_routing_string("chan_telegram_4242"), None);
        assert_eq!(ChannelAddress::parse_routing_string("chan:telegram"), None);
        assert_eq!(ChannelAddress::parse_routing_string("chan:telegram:default:"), None);
        assert_eq!(ChannelAddress::parse_routing_string(""), None);
    }

    // -- Event envelope (§3.3) ----------------------------------------------

    #[test]
    fn event_envelope_message_created_round_trips() {
        let mut env = EventEnvelope::new(
            "01J0000000000000000000000",
            "2026-10-27T15:04:05.123Z",
            "whatsapp-personal",
            "default",
            EventKind::MessageCreated,
        );
        env.address = Some(addr("whatsapp-personal", "62812", ConversationKind::Direct));
        env.actor = Some(actor("62812", "Alice"));
        env.message = Some(message(
            "whatsapp-personal",
            "62812",
            ConversationKind::Direct,
            vec![MessageSegment::Text { text: "hi".to_string() }],
        ));
        let back = round_trip(&env);
        assert_eq!(back.kind, EventKind::MessageCreated);
        let text = serde_json::to_string(&env).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["protocol"], "bbp");
        assert_eq!(value["version"], 1);
        assert_eq!(value["type"], "event");
        assert_eq!(value["kind"], "message.created");
    }

    #[test]
    fn event_envelope_unknown_kind_still_deserializes() {
        // §3.1 rule 2: consumers must ignore unknown kinds, so an
        // unrecognized kind string parses and is preserved verbatim.
        let text = r#"{
            "protocol": "bbp", "version": 1, "type": "event",
            "event_id": "e-9", "ts": "2026-10-27T15:04:05Z",
            "channel_id": "telegram", "account_id": "default",
            "kind": "message.pinned_by_admin"
        }"#;
        let env: EventEnvelope = serde_json::from_str(text).expect("unknown kind parses");
        assert_eq!(env.kind, EventKind::Unknown("message.pinned_by_admin".to_string()));
        assert_eq!(env.kind.as_str(), "message.pinned_by_admin");
        // …and re-serializes to the same string.
        let value: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&env).unwrap()).unwrap();
        assert_eq!(value["kind"], "message.pinned_by_admin");
    }

    // -- Actions (§3.4–§3.6) --------------------------------------------------

    #[test]
    fn action_request_message_send_round_trips() {
        let req = ActionRequest::new(
            "act-1",
            ChannelAction::MessageSend { content: MessageContent::text("hello there") },
        )
        .with_address(addr("telegram", "4242", ConversationKind::Direct));
        let back = round_trip(&req);
        assert_eq!(back.action.name(), "message.send");
        // Wire shape is the §3.6 body: {action_id, action, address, params}.
        let value: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&req).unwrap()).unwrap();
        assert_eq!(value["action_id"], "act-1");
        assert_eq!(value["action"], "message.send");
        assert_eq!(value["params"]["content"][0]["type"], "text");
        assert_eq!(value["params"]["content"][0]["text"], "hello there");
        assert_eq!(value["address"]["conversation_id"], "4242");
    }

    #[test]
    fn every_action_variant_round_trips() {
        let actions = vec![
            ChannelAction::MessageSend { content: MessageContent::text("x") },
            ChannelAction::MessageEdit {
                message_id: "m-1".into(),
                content: MessageContent::text("y"),
            },
            ChannelAction::MessageDelete { message_id: "m-1".into(), for_everyone: true },
            ChannelAction::MessageReact { message_id: "m-1".into(), emoji: "👍".into() },
            ChannelAction::MessageUnreact { message_id: "m-1".into(), emoji: "👍".into() },
            ChannelAction::TypingStart,
            ChannelAction::TypingStop,
            ChannelAction::ConversationGet,
            ChannelAction::ConversationMembers,
            ChannelAction::UserGet { platform_user_id: "u-1".into() },
            ChannelAction::HistoryList { before: Some("m-9".into()), limit: Some(50) },
            ChannelAction::AccountLogout,
            ChannelAction::AccountStatus,
        ];
        for action in &actions {
            let req = ActionRequest::new("act-x", action.clone());
            round_trip(&req);
        }
    }

    #[test]
    fn action_response_echo_matches_request_action_id() {
        let req = ActionRequest::new(
            "act-42",
            ChannelAction::MessageSend { content: MessageContent::text("hi") },
        );
        let resp = ActionResponse::ok(req.action_id.clone(), json!({ "message_id": "m-77" }));
        assert_eq!(resp.echo, req.action_id);
        assert_eq!(resp.status, ActionStatus::Ok);
        assert_eq!(resp.retcode, 0);
        round_trip(&resp);

        let failed = ActionResponse::failed(req.action_id.clone(), 5001, "not logged in");
        assert_eq!(failed.echo, "act-42");
        assert_eq!(failed.data["message"], "not logged in");
        round_trip(&failed);

        let unsupported = ActionResponse::unsupported(req.action_id.clone());
        assert_eq!(unsupported.status, ActionStatus::Unsupported);
        assert_eq!(unsupported.retcode, 4001);
        round_trip(&unsupported);
    }

    #[test]
    fn hello_response_round_trips_and_has_no_account_fields() {
        let hello = HelloResponse {
            bridge_id: "zalo-personal".to_string(),
            bridge_version: "0.2.0".to_string(),
            protocol_versions: vec![1],
            instance_id: "inst-1".to_string(),
            manifest_version: 1,
            login_state: LoginState::Connected,
            capabilities_hash: "abc123".to_string(),
        };
        round_trip(&hello);
        let value: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&hello).unwrap()).unwrap();
        // §3.7: no account PII in hello, by construction.
        assert!(value.get("account").is_none());
        assert!(value.get("uid").is_none());
        assert!(value.get("name").is_none());
        assert_eq!(value["login_state"], "connected");
    }

    // -- Capabilities (§5.2) ---------------------------------------------------

    #[test]
    fn builtin_capabilities_cover_all_known_channels() {
        for id in [
            "telegram",
            "discord",
            "slack",
            "whatsapp",
            "messenger",
            "line",
            "zalo",
            "feishu",
            "zalo-personal",
            "facebook-personal",
            "whatsapp-personal",
        ] {
            assert!(builtin_capabilities(id).is_some(), "missing caps for {id}");
            // The tables are plain data: they must serde round-trip.
            round_trip(&builtin_capabilities(id).unwrap());
        }
        assert!(builtin_capabilities("no-such-channel").is_none());
        assert!(builtin_capabilities("").is_none());
    }

    #[test]
    fn capability_spot_checks_match_design_tables() {
        let telegram = builtin_capabilities("telegram").unwrap();
        assert_eq!(telegram.max_text_len, Some(4096));
        assert!(matches!(telegram.reactions, ReactionSupport::Fixed(_)));

        let discord = builtin_capabilities("discord").unwrap();
        assert_eq!(discord.max_text_len, Some(2000));
        assert_eq!(discord.reactions, ReactionSupport::Any);
        // P7: presence records what the v1 adapter delivers (no
        // Presence envelopes, no consumer) — false, not the
        // platform's theoretical support.
        assert!(!discord.presence);

        let slack = builtin_capabilities("slack").unwrap();
        assert_eq!(slack.max_text_len, Some(4000));
        assert!(!slack.typing); // no bot typing API

        let whatsapp = builtin_capabilities("whatsapp").unwrap();
        assert_eq!(whatsapp.max_text_len, Some(4096));
        let window = whatsapp.reply_window.expect("cloud window");
        assert_eq!(window.window_secs, 24 * 3600);
        assert_eq!(window.outside_window, OutsideWindow::TemplateOnly);

        let messenger = builtin_capabilities("messenger").unwrap();
        assert_eq!(messenger.max_text_len, Some(2000));
        assert_eq!(
            messenger.reply_window.map(|w| w.window_secs),
            Some(24 * 3600)
        );

        let personal = builtin_capabilities("whatsapp-personal").unwrap();
        assert_eq!(personal.reply_window, None); // window is Cloud-only
        let pacing = personal.pacing.expect("personal pacing");
        assert_eq!(pacing.min_interval_ms, 1200);
        assert_eq!(pacing.jitter_ms, 800);
        assert_eq!(pacing.daily_soft_cap, Some(250));

        let zalo_oa = builtin_capabilities("zalo").unwrap();
        assert_eq!(zalo_oa.reply_window.map(|w| w.window_secs), Some(48 * 3600));
        assert_eq!(zalo_oa.reactions, ReactionSupport::None);

        let line = builtin_capabilities("line").unwrap();
        assert_eq!(line.max_text_len, Some(5000));
        assert_eq!(line.reactions, ReactionSupport::None);
        assert_eq!(line.reply_window, None); // push quota instead

        let zalo_personal = builtin_capabilities("zalo-personal").unwrap();
        assert_eq!(zalo_personal.max_text_len, Some(4000));
        match &zalo_personal.reactions {
            ReactionSupport::Fixed(set) => assert_eq!(set.len(), 14),
            other => panic!("zalo-personal reactions must be Fixed(14), got {other:?}"),
        }

        let fb = builtin_capabilities("facebook-personal").unwrap();
        assert_eq!(fb.reactions, ReactionSupport::Any);

        // Feishu v1: text-only DM + group, nothing else claimed.
        let feishu = builtin_capabilities("feishu").unwrap();
        assert!(feishu.direct_messages);
        assert!(feishu.groups);
        assert!(!feishu.threads);
        assert_eq!(feishu.max_text_len, Some(4096));
        assert_eq!(feishu.segments.text, Support::Native);
        assert_eq!(feishu.segments.image, Support::Unsupported);
        assert_eq!(feishu.segments.voice, Support::Unsupported);
        assert_eq!(feishu.edit, Support::Unsupported);
        assert_eq!(feishu.reactions, ReactionSupport::None);
        assert!(!feishu.typing);
        assert_eq!(feishu.reply_window, None);
    }

    // -- Chunking + degradation (P7, §5 consumption) ---------------------------

    #[test]
    fn chunk_text_exact_boundary_and_one_over() {
        assert_eq!(chunk_text("hello", 5), vec!["hello"]);
        assert_eq!(chunk_text("hello!", 5), vec!["hello", "!"]);
        assert_eq!(chunk_text("", 5), Vec::<String>::new());
        assert_eq!(chunk_text("hi", 10), vec!["hi"]);
        // Degenerate cap never loops and never loses the text.
        assert_eq!(chunk_text("abc", 0), vec!["abc"]);
    }

    #[test]
    fn chunk_text_counts_chars_not_bytes_and_never_splits_a_char() {
        // Vietnamese diacritics: each vowel+tone is ONE char but
        // multiple bytes.
        let text = "tiếng việt đẹp"; // 14 chars
        let chunks = chunk_text(text, 6);
        assert!(chunks.iter().all(|c| c.chars().count() <= 6), "{chunks:?}");
        assert_eq!(chunks.join(" "), text);
        // Emoji (4-byte, some ZWJ sequences) and CJK (3-byte):
        // hard splits land on char boundaries exactly.
        let emoji = "😀😃😄😁😆"; // 5 chars
        assert_eq!(chunk_text(emoji, 2), vec!["😀😃", "😄😁", "😆"]);
        let cjk = "你好世界朋友"; // 6 chars
        assert_eq!(chunk_text(cjk, 4), vec!["你好世界", "朋友"]);
        // Mixed multibyte with a whitespace boundary.
        let mixed = "xin chào 😀 bạn";
        let chunks = chunk_text(mixed, 8);
        assert!(chunks.iter().all(|c| c.chars().count() <= 8), "{chunks:?}");
        assert_eq!(chunks.join(" "), mixed);
    }

    #[test]
    fn chunk_text_prefers_last_whitespace_boundary_and_consumes_it() {
        // Window "hello world" (11): last boundary is after
        // "hello", so the first chunk is "hello" — NOT the full
        // window — and the space is consumed (no chunk carries it).
        assert_eq!(
            chunk_text("hello world foo bar", 11),
            vec!["hello", "world foo", "bar"]
        );
        // Newlines are boundaries too.
        assert_eq!(
            chunk_text("line one\nline two\nline three", 12),
            vec!["line one", "line two", "line three"]
        );
        // No chunk is ever empty or whitespace-padded at a split.
        for chunk in chunk_text("aa  bb cc dd ee", 5) {
            assert!(!chunk.is_empty());
            assert_eq!(chunk, chunk.trim());
        }
    }

    #[test]
    fn chunk_text_hard_splits_without_boundary_and_preserves_order() {
        let text = "abcdefghijklmnopqrstuvwxyz";
        let chunks = chunk_text(text, 10);
        assert_eq!(chunks, vec!["abcdefghij", "klmnopqrst", "uvwxyz"]);
        // Hard splits lose nothing: plain concatenation is exact.
        assert_eq!(chunks.concat(), text);
        // A single very long word among words still hard-splits.
        let chunks = chunk_text("go abcdefghijklmnop end", 8);
        assert!(chunks.iter().all(|c| c.chars().count() <= 8), "{chunks:?}");
        assert!(chunks[0] == "go");
    }

    #[test]
    fn chunk_text_reconstruction_modulo_boundary_whitespace() {
        let text = "the quick brown fox jumps over the lazy dog again";
        let chunks = chunk_text(text, 10);
        assert!(chunks.len() > 2);
        assert!(chunks.iter().all(|c| c.chars().count() <= 10));
        assert_eq!(chunks.join(" "), text);
    }

    fn caps_with(segments: SegmentSupport) -> ChannelCapabilities {
        let mut caps = base_caps();
        caps.segments = segments;
        caps
    }

    fn sample_media() -> MediaRef {
        let mut m = MediaRef::url("https://x/media.bin".to_string());
        m.name = Some("media.bin".to_string());
        m
    }

    fn one_of_each_segment() -> Vec<MessageSegment> {
        vec![
            MessageSegment::Text { text: "body".to_string() },
            MessageSegment::Mention { user_id: "u-2".to_string(), display_name: Some("Bob".to_string()) },
            MessageSegment::Reply {
                message_id: "m-0".to_string(),
                quote: Some(Box::new(MessageContent::text("quoted words"))),
            },
            MessageSegment::Image { media: sample_media(), caption: Some("a cat".to_string()) },
            MessageSegment::Voice { media: sample_media(), duration_ms: Some(3000) },
            MessageSegment::Video { media: sample_media(), duration_ms: Some(9000), thumb: None },
            MessageSegment::File { media: sample_media() },
            MessageSegment::Sticker { media: None, native_id: Some("st-1".to_string()), keyword: Some("wave".to_string()) },
            MessageSegment::Location { lat: 1.5, lon: 2.5, label: Some("Home".to_string()) },
            MessageSegment::Contact { user_id: "u-9".to_string(), display_name: "Carol".to_string() },
            MessageSegment::Link { url: "https://example.com".to_string(), title: None, media: None },
            MessageSegment::Face { face_id: "f-1".to_string(), name: Some("smile".to_string()) },
            MessageSegment::Poke { user_id: Some("u-2".to_string()) },
            MessageSegment::Forward { messages: vec![], origin: None },
        ]
    }

    #[test]
    fn degrade_all_unsupported_matrix_to_text_when_file_unsupported() {
        // Everything Unsupported (base_caps), file included: every
        // non-text segment becomes its plain-text rendering, in
        // order, and every replacement is recorded.
        let caps = caps_with(SegmentSupport::all(Unsupported));
        let content = MessageContent(one_of_each_segment());
        let expected_plain = content.plain_text();
        let (out, degradations) = degrade_content(&content, &caps);
        assert_eq!(out.0.len(), content.0.len(), "nothing is dropped");
        // Text passes through; everything else is now Text.
        assert!(out.0.iter().all(|s| matches!(s, MessageSegment::Text { .. })));
        assert_eq!(degradations.len(), content.0.len() - 1);
        let details: Vec<&str> = degradations.iter().map(|d| d.detail.as_str()).collect();
        assert_eq!(
            details,
            vec![
                "mention→text", "reply→text", "image→text", "voice→text",
                "video→text", "file→text", "sticker→text", "location→text",
                "contact→text", "link→text", "face→text", "poke→text",
                "forward→text",
            ]
        );
        // Information survives: the degraded plain text carries
        // every piece the original derived text carries. The one
        // difference is rendering, not content: `plain_text()`
        // newline-separates a Reply segment's quote line from its
        // neighbours, while the degraded Text segment holds the
        // quote line itself ("> quoted words") — so the comparison
        // is made modulo those separator newlines.
        assert_eq!(
            out.plain_text().replace('\n', ""),
            expected_plain.replace('\n', "")
        );
        assert!(out.plain_text().contains("> quoted words"));
    }

    #[test]
    fn degrade_voice_video_image_to_file_when_file_supported() {
        for file_support in [Native, Degraded] {
            let mut segments = SegmentSupport::all(Unsupported);
            segments.file = file_support;
            let caps = caps_with(segments);
            let content = MessageContent(vec![
                MessageSegment::Voice { media: sample_media(), duration_ms: Some(3000) },
                MessageSegment::Video { media: sample_media(), duration_ms: None, thumb: None },
                MessageSegment::Image { media: sample_media(), caption: None },
                MessageSegment::Sticker { media: None, native_id: None, keyword: Some("wave".to_string()) },
            ]);
            let (out, degradations) = degrade_content(&content, &caps);
            assert!(matches!(out.0[0], MessageSegment::File { .. }), "{file_support:?}");
            assert!(matches!(out.0[1], MessageSegment::File { .. }), "{file_support:?}");
            assert!(matches!(out.0[2], MessageSegment::File { .. }), "{file_support:?}");
            // The media payload survives the conversion verbatim.
            match &out.0[0] {
                MessageSegment::File { media } => {
                    assert_eq!(media.name.as_deref(), Some("media.bin"));
                }
                _ => unreachable!(),
            }
            // Sticker has no file conversion: it degrades to text.
            assert!(matches!(out.0[3], MessageSegment::Text { .. }));
            let details: Vec<&str> = degradations.iter().map(|d| d.detail.as_str()).collect();
            assert_eq!(
                details,
                vec!["voice→file", "video→file", "image→file", "sticker→text"]
            );
        }
    }

    #[test]
    fn degrade_voice_to_text_note_when_file_unsupported() {
        let caps = caps_with(SegmentSupport::all(Unsupported));
        let content = MessageContent(vec![MessageSegment::Voice {
            media: sample_media(),
            duration_ms: Some(5500),
        }]);
        let (out, degradations) = degrade_content(&content, &caps);
        assert_eq!(out.plain_text(), "[voice 5s]");
        assert_eq!(degradations.len(), 1);
        assert_eq!(degradations[0].segment, "voice");
        assert_eq!(degradations[0].transformed_to, "text");
        assert_eq!(degradations[0].detail, "voice→text");
    }

    #[test]
    fn degrade_native_and_degraded_segments_pass_through_untouched() {
        for support in [Native, Degraded] {
            let caps = caps_with(SegmentSupport::all(support));
            let content = MessageContent(one_of_each_segment());
            let (out, degradations) = degrade_content(&content, &caps);
            assert_eq!(out, content, "{support:?} must not transform anything");
            assert!(degradations.is_empty());
        }
        // Mixed: only the Unsupported kinds transform.
        let mut segments = SegmentSupport::all(Native);
        segments.sticker = Unsupported;
        segments.voice = Unsupported;
        segments.file = Unsupported;
        let caps = caps_with(segments);
        let content = MessageContent(vec![
            MessageSegment::Text { text: "keep".to_string() },
            MessageSegment::Voice { media: sample_media(), duration_ms: None },
            MessageSegment::Sticker { media: None, native_id: None, keyword: Some("wave".to_string()) },
            MessageSegment::Image { media: sample_media(), caption: None },
        ]);
        let (out, degradations) = degrade_content(&content, &caps);
        assert_eq!(out.0.len(), 4);
        assert!(matches!(out.0[0], MessageSegment::Text { ref text } if text == "keep"));
        assert!(matches!(out.0[1], MessageSegment::Text { .. })); // voice→text (file unsupported)
        assert!(matches!(out.0[2], MessageSegment::Text { .. })); // sticker→text
        assert!(matches!(out.0[3], MessageSegment::Image { .. })); // native: untouched
        assert_eq!(degradations.len(), 2);
    }

    #[test]
    fn degrade_text_passes_even_when_text_declared_unsupported() {
        // Text is the universal fallback rendering; it is never
        // itself degraded away.
        let caps = caps_with(SegmentSupport::all(Unsupported));
        let content = MessageContent::text("plain words");
        let (out, degradations) = degrade_content(&content, &caps);
        assert_eq!(out, content);
        assert!(degradations.is_empty());
    }

    // -- Manifest (§8) ----------------------------------------------------------

    #[test]
    fn channel_manifest_deserializes_whatsapp_personal_sketch() {
        // Fixture mirroring the §8 whatsapp-personal sketch shape,
        // with the §5.1 capabilities struct embedded verbatim.
        let fixture = json!({
            "manifest_version": 1,
            "id": "whatsapp-personal",
            "display_name": "WhatsApp Personal",
            "kind": "bridge",
            "version": "0.1.0",
            "protocol_versions": [1],
            "world": "personal",
            "unofficial": true,
            "runtime": { "kind": "sea-binary", "asset": "whatsapp-node-bridge", "entry": null },
            "transport": { "type": "http", "bind": "127.0.0.1", "default_port": 17891 },
            "state_dir": "whatsapp_personal",
            "config_schema": { "type": "object", "properties": {} },
            "secrets": [ { "key": "bridge_token", "storage": "per-boot", "required": true } ],
            "capabilities": builtin_capabilities("whatsapp-personal").unwrap(),
            "login_flows": [
                { "id": "qr", "label_i18n": "loginFlow.qrTitle",
                  "steps": ["progress", "display_and_wait:qr_png"] },
                { "id": "pairing", "label_i18n": "loginFlow.pairingTitle",
                  "steps": ["user_input:phone", "display_and_wait:code"] }
            ],
            "actions": ["message.send", "message.delete", "message.react", "typing.start"],
            "events": ["message.created", "message.deleted", "reaction.added", "receipt.read"],
            "pacing": { "min_interval_ms": 1200, "jitter_ms": 800, "daily_soft_cap": 250 }
        });
        let manifest: ChannelManifest =
            serde_json::from_value(fixture).expect("manifest sketch deserializes");
        assert_eq!(manifest.id, "whatsapp-personal");
        assert_eq!(manifest.kind, ManifestKind::Bridge);
        assert_eq!(manifest.world, ChannelWorld::Personal);
        assert!(manifest.unofficial);
        assert_eq!(manifest.transport.default_port, Some(17891));
        assert_eq!(manifest.login_flows.len(), 2);
        assert_eq!(
            manifest.capabilities.pacing.as_ref().map(|p| p.min_interval_ms),
            Some(1200)
        );
        let pacing = manifest.pacing.as_ref().expect("manifest pacing");
        assert_eq!(pacing.daily_soft_cap, Some(250));
        round_trip(&manifest);
    }
}
