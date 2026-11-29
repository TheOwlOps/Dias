//! Channel auto-reply runner: inbound channel messages drive bot
//! turns and the replies go back to the channel.
//!
//! Before this module existed, the channel adapters could poll and
//! the bot tools could send, but nothing connected the two: inbound
//! messages were only ever surfaced when the UI polled them by hand.
//!
//! ## Opt-in (per channel)
//!
//! A channel is runner-managed only when its config file
//! (`$BOOM_HOME/channels/<id>.json`) carries `"auto_reply": true` and
//! `"bot_id": "<id>"` (see [`super::state::AutoReplyBinding`]). Every
//! other channel behaves exactly as before — the runner never polls
//! it, never sends to it.
//!
//! ## Per-message pipeline
//!
//! 1. **Dedupe + durability** — a durable ticket is intaked first
//!    (see `server::tickets`, IDEA 1), then the message id is claimed
//!    in persistent storage (kv `channels.runner_seen.<channel>`,
//!    newest ~5000 kept) BEFORE dispatch, so a crash mid-turn can
//!    never produce a double reply — and the ticket pump re-drives
//!    the work the crash interrupted instead of losing it.
//!    Replies the runner itself sends are claimed too (their platform
//!    ids come back through Discord-style polls).
//! 2. **Self-echo / human handoff** — a message whose sender is the
//!    channel account itself (and which the runner did not just send,
//!    see 1) means the owner is typing as the account: the message is
//!    not answered and auto-replies for that chat pause for an hour
//!    (kv `channels.runner_pause.<channel>.<chat>`, persisted). Most
//!    adapters pre-filter true echoes (Messenger `is_echo`, Telegram
//!    never delivers the bot's own messages), so in practice this
//!    fires where an owner can post as the account (e.g. Discord).
//! 3. **Dispatch** — one harness turn as the bound bot, through the
//!    same machinery as `POST /api/bots/{id}/message` (per-session
//!    turn lock, `resolve_bot_context`, history block + sliding
//!    window, auto-compact, per-bot provider override), with session
//!    id `chan_<channel>_<chat_id>`. The bot-factory task-local is
//!    re-scoped inside the runner task (spawned tasks do not inherit
//!    task-locals), exactly like the group DM executor does.
//! 4. **Reply** — the turn's reply text is sent through the adapter's
//!    own `send_text`. Group chats are answered exactly like DMs: the
//!    owner explicitly bound this bot to this channel, so a group
//!    message is a message to the bot; the reply is posted plainly,
//!    with no @-mention fabricated (the send functions take raw text).
//!
//! ## v1 limits
//!
//! - Replies are not streamed into the channel (no typing
//!   indicators). Long replies ARE chunked since BBP P7:
//!   `send_reply` splits at the channel's declared `max_text_len`
//!   via `chunk_text` and sends the chunks in order (see
//!   `send_reply`'s docs).
//! - Discord is polled over REST (no gateway websocket): each
//!   configured channel id (`"poll_channel_ids"` in the binding) is
//!   fetched once per cycle, so inbound latency is up to one poll
//!   cycle plus the page fetch, and a burst larger than one page
//!   (50 messages) between cycles is picked up over several cycles
//!   as the cursor walks forward. The per-channel cursor is
//!   persisted (kv `channels.runner_cursor.discord.<channel_id>`)
//!   and only advances after a batch is fully dispatched, so a
//!   restart never re-delivers — and never loses — a message: the
//!   persisted seen-set dedupes anything re-fetched. A channel with
//!   no stored cursor is bootstrapped at its newest existing
//!   message: the runner never answers history from before it was
//!   bound. Slack has no poll at all (the adapter honestly returns
//!   501) and is skipped quietly.
//! - Discord dual-stack (BBP P3, additive): Discord ALSO has an
//!   in-core gateway adapter (serenity, registry v2). When that
//!   adapter's subscription is LIVE for a cycle, the runner
//!   ingests gateway events and skips the REST poll above for that
//!   cycle — poll cursors are left untouched, so the fallback's
//!   place is never lost. When the subscription is NOT live (the
//!   gateway adapter fast-fails with no stored token, or its task
//!   has exited), the runner falls through to the REST poll
//!   exactly as described above: poll-channel-id gate, per-channel
//!   cursors, bootstrap semantics and self-exclusion all unchanged.
//!   The poll path remains present and functional as the fallback;
//!   the gateway is the preferred path, never the only one.
//! - Slack dual-stack (BBP P4, additive): Slack ALSO has an
//!   in-core Socket Mode adapter (slack-morphism, registry v2).
//!   When that adapter's subscription is LIVE for a cycle, the
//!   runner ingests socket events and the legacy poll is skipped
//!   for that cycle. When it is NOT live — the adapter fast-fails
//!   when either token (xoxb bot token, xapp app token) is
//!   missing — the runner falls through to the legacy poll path:
//!   `poll_updates` answers its honest 501 and, with no socket
//!   handle registered, the channel is disabled quietly exactly
//!   as above. With a socket handle registered the 501 cycle is
//!   a quiet no-op instead of a permanent disable: the entry-
//!   liveness rule (see `drain_adapter_events`) reports the very
//!   first, still-warming-up cycle as not live, and permanently
//!   disabling there would kill a gateway that is about to go
//!   live — the Discord branch's non-destructive fallback is the
//!   precedent. The 501 poll remains present and functional as
//!   the fallback; the socket is the preferred path, never the
//!   only one.
//! - Bindings are edited in the channel JSON file by hand; there is
//!   no settings UI or route for them yet.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::{sync::Semaphore, task::JoinSet};

use crate::groups::sanitize_group_text;

use super::{
    channels::{
        adapter::{ChannelHandle, EventSink},
        discord, feishu, line, messenger, slack, telegram, whatsapp, zalo,
        model::{
            builtin_capabilities, chunk_text, degrade_content, ActionResponse, ActionStatus,
            ChannelAction, ChannelAddress, ChannelCapabilities, ConversationKind, EventEnvelope,
            EventKind, MessageContent, ReactionSupport, Support,
        },
    },
    routes::{
        bots::{build_history_block, with_bot_factory_scope},
        chat::{resolve_bot_context, PERSONALITY_RULE},
        misc::maybe_auto_compact,
    },
    state::{
        now_epoch, AppState, AutoReplyBinding, Bot, InboundMessage, ProviderOverride, Storage,
        TurnError, TurnRequest,
    },
    tickets::{
        cap_reply, send_backoff_secs, DeliveryStatus, NewTicket, TicketState, MAX_SEND_ATTEMPTS,
    },
};

/// Supervisor poll cadence: every bound channel is polled once per
/// cycle through the registry's existing `poll_updates` entry point
/// (Telegram `getUpdates`, webhook channels drain their queue).
const POLL_INTERVAL_SECS: u64 = 5;
/// How long auto-replies pause for a chat after the account owner
/// posts as the account (human handoff).
const HANDOFF_PAUSE_SECS: i64 = 3600;
/// Cap on the persisted seen-id list per channel (newest kept).
const MAX_SEEN_IDS: usize = 5000;
/// Turn budget for one channel turn (same leash as background DMs).
const TURN_TIMEOUT_SECS: u64 = 180;
/// Concurrent channel turns across ALL channels.
const MAX_CONCURRENT_TURNS: usize = 4;

/// Per-process runner bookkeeping (never persisted): the Telegram
/// poll cursor per channel (the persistent seen-set is the real
/// dedupe across restarts), channels whose adapter cannot be
/// polled (marked once, so a broken channel does not spam the log
/// every cycle), and the Discord bot's own user id (fetched once
/// from `/users/@me`, so the runner can drop the bot's own posts
/// by author id instead of by display name).
/// Per-bridge-channel subscription state (BBP P1): a shared inbox
/// per channel that the bridge subscription task fills and
/// `process_channel` drains, plus the set of channels whose
/// subscription task is currently running. `Arc`-wrapped inside
/// [`RunnerBook`] so the spawned subscription/forwarder tasks can
/// hold it without holding the book itself.
#[derive(Default)]
pub(crate) struct BridgeBook {
    inboxes: Mutex<HashMap<String, Arc<Mutex<Vec<EventEnvelope>>>>>,
    started: Mutex<HashSet<String>>,
}

impl BridgeBook {
    fn inbox(&self, channel: &str) -> Arc<Mutex<Vec<EventEnvelope>>> {
        let mut map = self
            .inboxes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.entry(channel.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(Vec::new())))
            .clone()
    }

    /// Mark a channel's subscription as started. Returns true only
    /// for the caller that won the mark (it must spawn the task).
    fn mark_started(&self, channel: &str) -> bool {
        self.started
            .lock()
            .map(|mut s| s.insert(channel.to_string()))
            .unwrap_or(false)
    }

    /// Clear the started mark (the subscription task ended), so the
    /// next cycle resubscribes.
    fn clear_started(&self, channel: &str) {
        if let Ok(mut s) = self.started.lock() {
            s.remove(channel);
        }
    }

    /// Whether a subscription task is currently marked started
    /// (BBP P3: the Discord gateway drain reads this as its
    /// liveness signal — a cleared mark means `subscribe` exited
    /// and the caller should fall back to the legacy path).
    fn is_started(&self, channel: &str) -> bool {
        self.started
            .lock()
            .map(|s| s.contains(channel))
            .unwrap_or(false)
    }

    /// Take every queued envelope for a channel.
    fn drain(&self, channel: &str) -> Vec<EventEnvelope> {
        let inbox = self.inbox(channel);
        let mut guard = inbox
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *guard)
    }
}

#[derive(Default)]
pub(crate) struct RunnerBook {
    cursors: Mutex<HashMap<String, String>>,
    disabled: Mutex<HashSet<String>>,
    discord_self_id: Mutex<Option<String>>,
    bridge: Arc<BridgeBook>,
}

impl RunnerBook {
    fn cursor(&self, channel: &str) -> Option<String> {
        self.cursors
            .lock()
            .ok()
            .and_then(|m| m.get(channel).cloned())
    }

    fn set_cursor(&self, channel: &str, value: String) {
        if let Ok(mut m) = self.cursors.lock() {
            m.insert(channel.to_string(), value);
        }
    }

    fn discord_self_id(&self) -> Option<String> {
        self.discord_self_id
            .lock()
            .ok()
            .and_then(|m| m.clone())
    }

    fn set_discord_self_id(&self, id: String) {
        if let Ok(mut m) = self.discord_self_id.lock() {
            *m = Some(id);
        }
    }

    fn bridge_book(&self) -> Arc<BridgeBook> {
        self.bridge.clone()
    }

    fn is_disabled(&self, channel: &str) -> bool {
        self.disabled
            .lock()
            .map(|s| s.contains(channel))
            .unwrap_or(false)
    }

    /// Mark a channel unpollable. Returns true the first time only.
    fn disable(&self, channel: &str) -> bool {
        self.disabled
            .lock()
            .map(|mut s| s.insert(channel.to_string()))
            .unwrap_or(false)
    }
}

/// Start the runner as a background task. Called ONLY from the real
/// serve paths (`serve_on_port` / `spawn_server`) — never from
/// `AppState` construction, so tests and embedders that build state
/// by hand get no background polling. The loop never dies: a failing
/// poll or turn is logged and the cycle continues.
pub fn spawn(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let book = RunnerBook::default();
        let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_TURNS));
        loop {
            run_cycle(&state, &book, &sem).await;
            tokio::time::sleep(Duration::from_secs(POLL_INTERVAL_SECS)).await;
        }
    })
}

/// One pass over every channel: poll + process the ones with an
/// auto-reply binding, skip everything else silently.
async fn run_cycle(state: &AppState, book: &RunnerBook, sem: &Arc<Semaphore>) {
    let legacy_order = state.channels.channel_ids();
    let legacy_ids: HashSet<String> = legacy_order.iter().cloned().collect();
    for channel in &legacy_order {
        let Some(binding) = state.channels.auto_reply_binding(channel) else {
            continue;
        };
        if book.is_disabled(channel) {
            continue;
        }
        if let Err(e) = process_channel(state, book, sem, channel, &binding).await {
            state.api_log(format!("channel runner: {e}"));
        }
    }
    // BBP bridge channels (additive, P1): ids registered in registry
    // v2 as `Bridge` handles that are NOT legacy channels —
    // `zalo-personal` (P1), `whatsapp-personal` (P2) and
    // `facebook-personal` (P5, discovery-only supervision: the
    // handle exists only while the MCP-owned bridge is adopted).
    // Same gates as the legacy loop
    // (an auto-reply binding must exist; a disabled channel is
    // skipped); ingestion itself branches inside `process_channel`.
    for channel in state.channel_adapters.ids() {
        if legacy_ids.contains(&channel) {
            continue;
        }
        let Some(handle) = state.channel_adapters.adapter(&channel) else {
            continue;
        };
        if !matches!(handle, ChannelHandle::Bridge(_)) {
            continue;
        }
        let Some(binding) = state.channels.auto_reply_binding(&channel) else {
            continue;
        };
        if book.is_disabled(&channel) {
            continue;
        }
        if let Err(e) = process_channel(state, book, sem, &channel, &binding).await {
            state.api_log(format!("channel runner: {e}"));
        }
    }
}

/// Bridge ingestion for one cycle (BBP P1): make sure a
/// subscription task is running for this bridge, then drain its
/// inbox into inbound messages for the shared grouping/dispatch
/// tail of [`process_channel`].
///
/// Subscription mechanics: the first cycle to see the channel marks
/// it started and spawns two tasks — the adapter's `subscribe`
/// (for `BridgeClient`, the §3.6 drain-poll loop; its in-memory
/// cursor lives inside the client) pushing envelopes into an mpsc
/// channel, and a forwarder moving them into the per-channel inbox.
/// When `subscribe` returns, the started mark is cleared so the
/// next cycle resubscribes. Cross-restart dedupe stays the storage
/// seen-set in the shared gate — no second dedupe lives here.
///
/// Filtering, per the P1 spec: only `message.created` envelopes
/// with a message payload are ingested, and envelopes flagged
/// `data.self == true` (the account owner's own sends, echoed by
/// the bridge) are skipped — the runner never auto-replies to the
/// owner. An empty drain is a quiet no-op.
fn drain_bridge_events(
    book: &RunnerBook,
    channel: &str,
    handle: &ChannelHandle,
) -> Vec<InboundMessage> {
    drain_subscription_events(book, channel, handle)
}

/// The generalized subscription drain (BBP P3): the exact
/// mechanics [`drain_bridge_events`] has always used — ensure the
/// subscription task is running (the `started` mark decides who
/// spawns), forward its envelopes into the per-channel inbox, then
/// drain the inbox — shared verbatim by bridge handles (P1) and by
/// in-core adapter handles (the Discord gateway, via
/// [`drain_adapter_events`]). The bridge path's behavior is
/// unchanged: this is the same body, factored out, not a rewrite.
fn drain_subscription_events(
    book: &RunnerBook,
    channel: &str,
    handle: &ChannelHandle,
) -> Vec<InboundMessage> {
    let bridge = book.bridge_book();
    if bridge.mark_started(channel) {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<EventEnvelope>(256);
        let inbox = bridge.inbox(channel);
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                if let Ok(mut queued) = inbox.lock() {
                    queued.push(event);
                }
            }
        });
        let handle = handle.clone();
        let bridge_task = bridge.clone();
        let channel_task = channel.to_string();
        tokio::spawn(async move {
            let _ = handle
                .as_adapter()
                .subscribe("default", EventSink::new(tx))
                .await;
            bridge_task.clear_started(&channel_task);
        });
    }
    let mut msgs = Vec::new();
    for event in bridge.drain(channel) {
        if event.kind != EventKind::MessageCreated {
            continue;
        }
        if event.data.get("self").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }
        let Some(message) = event.message else {
            continue;
        };
        msgs.push(message.to_inbound());
    }
    msgs
}

/// Adapter (in-core) ingestion for one cycle (BBP P3, Discord
/// gateway): drain the subscription inbox exactly like the bridge
/// path, and ALSO report subscription liveness.
///
/// Liveness is the dual-stack signal for Discord: live ⇒ the
/// caller uses gateway messages and skips the legacy poll this
/// cycle; NOT live ⇒ no subscription from an earlier cycle is
/// running (it exited — the designed case is the Discord
/// adapter's no-token fast-fail) and the caller falls through to
/// the legacy poll.
///
/// Liveness is read from the `started` mark AT ENTRY, before this
/// call's spawn attempt — deliberately. The mark a spawn just set
/// cannot prove anything (the spawned task has not run yet within
/// the same synchronous drain, so a post-spawn check would report
/// live forever and the fallback could never engage); the mark at
/// entry is exactly "a subscription spawned in an earlier cycle
/// is still running". Consequence, a safer variant of the design's
/// known race: the very first cycle reports NOT live and polls
/// while the gateway warms up (one cycle of dual operation, no
/// skipped poll, no lost messages — the storage seen-set dedupes
/// any overlap, and poll cursors only ever advance inside the
/// legacy branch) and from the second cycle on a healthy gateway
/// reports live. A fast-failing subscription reports not-live on
/// every cycle, so the legacy poll runs every cycle, exactly as
/// it did before the gateway existed.
///
/// The drained messages are returned regardless of liveness: a
/// subscription that delivered envelopes and then exited must not
/// have them dropped — the caller merges them into the batch even
/// on a fallback cycle.
fn drain_adapter_events(
    book: &RunnerBook,
    channel: &str,
    handle: &ChannelHandle,
) -> (Vec<InboundMessage>, bool) {
    let live = book.bridge_book().is_started(channel);
    let msgs = drain_subscription_events(book, channel, handle);
    (msgs, live)
}

/// Poll one bound channel once and process the whole batch. Messages
/// are grouped by chat: turns within one chat run sequentially (the
/// conversation stays coherent), different chats run in parallel
/// under the shared semaphore.
pub(crate) async fn process_channel(
    state: &AppState,
    book: &RunnerBook,
    sem: &Arc<Semaphore>,
    channel: &str,
    binding: &AutoReplyBinding,
) -> Result<(), String> {
    // Discord cursors to persist once the batch below is fully
    // dispatched: (discord channel id, newest message id seen).
    let mut discord_cursors: Vec<(String, String)> = Vec::new();
    // BBP bridge channels first (additive, P1): when registry v2
    // holds a `Bridge` handle for this id, ingestion is the bridge
    // subscription inbox — the legacy poll below (whose registry
    // does not even know ids like `zalo-personal`) is never reached
    // for them. In-core handles (Telegram) keep the legacy path.
    let bridge_handle = state
        .channel_adapters
        .adapter(channel)
        .filter(|h| matches!(h, ChannelHandle::Bridge(_)));
    let msgs = if let Some(handle) = &bridge_handle {
        drain_bridge_events(book, channel, handle)
    } else if channel == "discord" {
        // BBP P3 dual-stack (additive): when registry v2 holds an
        // IN-CORE handle for Discord (the serenity gateway
        // adapter), it is the PREFERRED ingress — ensure its
        // subscription is spawned and drain its inbox. While the
        // subscription is live, its messages (possibly none) are
        // this cycle's batch and the legacy poll below is SKIPPED
        // (poll cursors untouched). When it is NOT live — the
        // adapter's subscribe exited, e.g. its no-token fast-fail —
        // execution falls through to the legacy poll below
        // (poll_discord + cursor persistence unchanged), with any
        // gateway messages drained this cycle merged into the
        // batch so a deliver-then-exit subscription loses nothing.
        // See drain_adapter_events for how liveness is read.
        let gateway_handle = state
            .channel_adapters
            .adapter(channel)
            .filter(|h| matches!(h, ChannelHandle::InCore(_)));
        let (gateway_msgs, gateway_live) = match &gateway_handle {
            Some(handle) => drain_adapter_events(book, channel, handle),
            None => (Vec::new(), false),
        };
        if gateway_live {
            gateway_msgs
        } else if binding.poll_channel_ids.is_empty() {
            if gateway_handle.is_some() {
                // A gateway handle exists, so the empty poll-id
                // list must NOT disable the channel (the legacy
                // gate below predates the gateway, which needs no
                // poll ids at all): this cycle simply has nothing
                // to fall back to — use whatever the gateway inbox
                // held (possibly empty) and keep cycling.
                gateway_msgs
            } else {
                // Discord polls per configured channel id (it has no "all
                // channels" ingress); without ids there is nothing to poll —
                // skip quietly instead of erroring every cycle.
                if book.disable(channel) {
                    state.api_log(
                        "channel runner: discord binding has no poll_channel_ids — \
                         add \"poll_channel_ids\": [\"<channel id>\", ...] to \
                         channels/discord.json to enable auto-reply",
                    );
                }
                return Ok(());
            }
        } else {
            match poll_discord(state, book, binding).await {
                Ok((msgs, cursors)) => {
                    discord_cursors = cursors;
                    let mut batch = gateway_msgs;
                    batch.extend(msgs);
                    batch
                }
                Err(e) => {
                    if gateway_msgs.is_empty() {
                        return Err(format!("poll {channel} failed: {e}"));
                    }
                    state.api_log(format!(
                        "channel runner: poll {channel} failed: {e} — \
                         delivering the gateway batch drained this cycle"
                    ));
                    gateway_msgs
                }
            }
        }
    } else if channel == "slack" {
        // BBP P4 dual-stack (additive): when registry v2 holds an
        // IN-CORE handle for Slack (the Socket Mode adapter), it
        // is the PREFERRED ingress — ensure its subscription is
        // spawned and drain its inbox. While the subscription is
        // live, its messages (possibly none) are this cycle's
        // batch and the legacy poll below is SKIPPED. When it is
        // NOT live — the adapter's subscribe exited, e.g. its
        // two-token fast-fail — execution falls through to the
        // legacy poll path: `poll_updates` answers 501, with any
        // socket messages drained this cycle merged into the
        // batch so a deliver-then-exit subscription loses
        // nothing. See drain_adapter_events for how liveness is
        // read, and the module docs for why the 501 disable is
        // applied only when no socket handle is registered.
        let socket_handle = state
            .channel_adapters
            .adapter(channel)
            .filter(|h| matches!(h, ChannelHandle::InCore(_)));
        let (socket_msgs, socket_live) = match &socket_handle {
            Some(handle) => drain_adapter_events(book, channel, handle),
            None => (Vec::new(), false),
        };
        if socket_live {
            socket_msgs
        } else {
            let after = book.cursor(channel);
            match state
                .channels
                .poll_updates(channel, None, after.as_deref())
                .await
            {
                Ok(m) => {
                    let mut batch = socket_msgs;
                    batch.extend(m);
                    batch
                }
                Err(e) if e.status == 501 => {
                    // The legacy adapter has no poll at all — skip
                    // quietly. With NO socket handle this is the
                    // pre-P4 world: disable the channel, exactly
                    // as the generic path below does. With a
                    // handle, do NOT disable: entry-liveness
                    // reports the first warm-up cycle as not live,
                    // and a permanent disable there would kill a
                    // gateway that is about to go live (module
                    // docs); a fast-failing adapter simply keeps
                    // cycling quietly and self-heals when the
                    // owner pastes the missing app token.
                    if socket_handle.is_none() {
                        if book.disable(channel) {
                            state.api_log(format!(
                                "channel runner: {channel} has no inbound poll — auto-reply disabled for it"
                            ));
                        }
                        return Ok(());
                    }
                    if socket_msgs.is_empty() {
                        return Ok(());
                    }
                    socket_msgs
                }
                Err(e) => {
                    if socket_msgs.is_empty() {
                        return Err(format!("poll {channel} failed: {}", e.message));
                    }
                    state.api_log(format!(
                        "channel runner: poll {channel} failed: {} — \
                         delivering the socket batch drained this cycle",
                        e.message
                    ));
                    socket_msgs
                }
            }
        }
    } else {
        let after = book.cursor(channel);
        let msgs = match state
            .channels
            .poll_updates(channel, None, after.as_deref())
            .await
        {
            Ok(m) => m,
            Err(e) if e.status == 501 => {
                // The adapter has no poll at all (Slack) — skip quietly.
                if book.disable(channel) {
                    state.api_log(format!(
                        "channel runner: {channel} has no inbound poll — auto-reply disabled for it"
                    ));
                }
                return Ok(());
            }
            Err(e) => return Err(format!("poll {channel} failed: {}", e.message)),
        };
        if channel == "telegram" {
            // Advance the in-memory cursor past everything just seen so
            // Telegram stops re-delivering it; the persisted seen-set
            // remains the dedupe of record across restarts.
            if let Some(max) = msgs
                .iter()
                .filter_map(|m| m.id.parse::<i64>().ok())
                .max()
            {
                book.set_cursor(channel, max.to_string());
            }
        }
        msgs
    };
    // Group by chat, preserving arrival order inside each chat.
    let mut order: Vec<String> = Vec::new();
    let mut by_chat: HashMap<String, Vec<InboundMessage>> = HashMap::new();
    for msg in msgs {
        if !by_chat.contains_key(&msg.chat_id) {
            order.push(msg.chat_id.clone());
        }
        by_chat.entry(msg.chat_id.clone()).or_default().push(msg);
    }
    let mut set = JoinSet::new();
    for chat_id in order {
        let group = by_chat.remove(&chat_id).unwrap_or_default();
        let state = state.clone();
        let sem = sem.clone();
        let channel = channel.to_string();
        let binding = binding.clone();
        set.spawn(async move {
            // The semaphore is never closed; an Err here is a bug,
            // not a runtime condition — fall through and process.
            let _permit = sem.acquire().await.ok();
            for msg in group {
                handle_message(&state, &channel, &binding, msg, now_epoch()).await;
            }
        });
    }
    while let Some(res) = set.join_next().await {
        if let Err(e) = res {
            state.api_log(format!("channel runner: dispatch task failed: {e}"));
        }
    }
    // Persist the Discord cursors only now that the batch is fully
    // dispatched: a crash before this point re-fetches the batch on
    // the next start and the seen-set dedupes what was already
    // claimed — no message is answered twice or silently skipped.
    for (chat_id, newest) in discord_cursors {
        let _ = state
            .storage
            .set_channel_poll_cursor(channel, &chat_id, &newest);
    }
    Ok(())
}

/// Poll every Discord channel in the binding once. Returns the
/// inbound batch plus the per-channel cursors to persist after
/// dispatch. The bot's own posts are dropped by author id (fetched
/// once from `/users/@me` and cached in the book) — name matching
/// alone is too fragile for this, since the owner can also post
/// through the account and display names collide.
///
/// A channel with no persisted cursor is bootstrapped: its newest
/// existing message becomes the cursor and nothing is dispatched —
/// the runner answers new messages, never pre-binding history.
async fn poll_discord(
    state: &AppState,
    book: &RunnerBook,
    binding: &AutoReplyBinding,
) -> Result<(Vec<InboundMessage>, Vec<(String, String)>), String> {
    let token = state
        .channels
        .channel_token("discord")
        .map_err(|e| e.message)?;
    let api = state.channels.channel_api_base("discord");
    let self_id = match book.discord_self_id() {
        Some(id) => id,
        None => {
            let identity = discord::verify_token(&api, &token).await?;
            book.set_discord_self_id(identity.id.clone());
            identity.id
        }
    };
    let mut all = Vec::new();
    let mut cursors = Vec::new();
    for channel_id in &binding.poll_channel_ids {
        let cursor = state.storage.channel_poll_cursor("discord", channel_id);
        let (mut msgs, newest) = discord::poll_messages_excluding(
            &api,
            &token,
            channel_id,
            cursor.as_deref(),
            &self_id,
        )
        .await?;
        if let Some(newest) = newest {
            cursors.push((channel_id.clone(), newest));
        }
        if cursor.is_none() {
            // Bootstrap: establish the cursor, dispatch nothing.
            continue;
        }
        discord::resolve_images(&mut msgs).await;
        all.extend(msgs);
    }
    Ok((all, cursors))
}

/// What the runner decided to do with one inbound message (also the
/// test surface for the pipeline).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Turn ran and the reply was sent to the channel.
    Replied,
    /// Turn ran but produced an empty reply — nothing sent.
    NoReply,
    /// Already claimed earlier (dedupe).
    Seen,
    /// Sent by the channel account itself — skipped, chat paused.
    SelfEcho,
    /// Chat is inside a human-handoff pause window.
    Paused,
    /// No text and no images — nothing to answer.
    Empty,
    /// The bound bot no longer exists.
    BotMissing,
    /// No LLM provider configured.
    NotConfigured,
    /// The harness turn failed or timed out.
    TurnFailed,
    /// The turn ran but the adapter send failed.
    SendFailed,
    /// Admission at intake (IDEA 2): the sender is not on an
    /// enforced allowlist — no ticket, no turn.
    NotAllowed,
}

/// The dedupe + handoff gate, in one place so it is unit-testable
/// without a live adapter. Side effects: claims the message id in
/// persistent storage, and (for self-echoes) sets the chat's pause.
enum Gate {
    Proceed,
    Seen,
    SelfEcho,
    Paused,
}

fn gate(
    storage: &dyn Storage,
    channel: &str,
    binding: &AutoReplyBinding,
    msg: &InboundMessage,
    now: i64,
) -> Gate {
    // Claim first, atomically (A2-W2-01): the storage layer's
    // check-and-record is a single locked operation, so the
    // seen-check, the self-echo claim and the claim-before-paused
    // check below are one indivisible step — two chats on this
    // channel claiming at the same moment can no longer erase each
    // other's claim. Seen first also matters semantically: ids the
    // runner claimed itself — including replies it sent, claimed at
    // send time — are dropped silently and must NOT trip the handoff
    // pause below.
    // F7 exception: an EMPTY message id dedupes nothing honestly —
    // claiming "" would make every id-less message after the first
    // a "duplicate". Id-less messages skip the seen claim entirely
    // (their tickets are likewise keyed per-arrival, see
    // `NewTicket::channel`); self-echo / pause checks still apply.
    if !msg.id.trim().is_empty() && !storage.claim_channel_seen_id(channel, &msg.id) {
        return Gate::Seen;
    }
    if is_self_echo(msg, binding.own_sender.as_deref()) {
        let _ = storage.set_channel_pause_until(
            channel,
            &msg.chat_id,
            now + HANDOFF_PAUSE_SECS,
        );
        return Gate::SelfEcho;
    }
    // The claim above already happened BEFORE dispatch (and before
    // the pause check): a crash mid-turn cannot double-reply, and a
    // message gated as Paused stays claimed.
    if is_paused(storage, channel, &msg.chat_id, now) {
        return Gate::Paused;
    }
    Gate::Proceed
}

/// Claim one message id for a channel (idempotent), keeping only the
/// newest [`MAX_SEEN_IDS`] ids (the cap is enforced inside the
/// storage layer's claim, which mirrors that constant).
fn mark_seen(storage: &dyn Storage, channel: &str, id: &str) {
    let _ = MAX_SEEN_IDS;
    storage.claim_channel_seen_id(channel, id);
}

fn is_paused(storage: &dyn Storage, channel: &str, chat_id: &str, now: i64) -> bool {
    storage
        .channel_pause_until(channel, chat_id)
        .map(|until| until > now)
        .unwrap_or(false)
}

/// True when the message was sent by the channel account itself.
/// Sender labels vary per adapter (`"@name"` on Telegram/Discord,
/// raw ids elsewhere); the stored account label is `bot_username`,
/// so compare leniently: trimmed, `@`-stripped, case-insensitive.
/// Adapters that fully pre-filter their own messages (Messenger
/// echoes, Telegram) make this a no-op for them; where no identity
/// is stored, self-echo is undetectable and this returns false.
fn is_self_echo(msg: &InboundMessage, own_sender: Option<&str>) -> bool {
    let (Some(sender), Some(own)) = (msg.sender.as_deref(), own_sender) else {
        return false;
    };
    let norm = |s: &str| s.trim().trim_start_matches('@').to_lowercase();
    let (a, b) = (norm(sender), norm(own));
    !a.is_empty() && a == b
}

/// Process one inbound message end to end: ticket intake → gate →
/// bot turn → reply. Never panics and never propagates errors;
/// every failure mode is an [`Outcome`] plus a log line.
///
/// IDEA 1 (the hole fix): the ticket is intaked FIRST, atomically
/// (create-if-absent in the ticket store), before the seen-set
/// gate runs — the work now exists durably before dispatch, so a
/// crash mid-turn no longer loses it (the pump re-drives it). The
/// seen-set keeps its old jobs (reply-echo suppression, handoff
/// pause) and the gate's claim order/semantics are unchanged.
pub(crate) async fn handle_message(
    state: &AppState,
    channel: &str,
    binding: &AutoReplyBinding,
    msg: InboundMessage,
    now: i64,
) -> Outcome {
    // 0. Admission at intake (IDEA 2, DESIGN §5): before any ticket
    //    exists. Self-echo senders are NOT admission's case — the
    //    gate's handoff/pause semantics own them, unchanged. An
    //    ignored sender produces NO ticket and NO turn; its id is
    //    claimed in the seen-set exactly as the gate would have
    //    claimed it (so a poller redelivery dedupes instead of
    //    re-auditing) and the pause state is never touched. A
    //    webhook-route pre-intaked ticket for the same message
    //    (IDEA 1 §5) is closed visibly so the pump never claims it.
    let admission_verdict = if is_self_echo(&msg, binding.own_sender.as_deref()) {
        None
    } else {
        use super::admission::{evaluate, AdmissionInput, AdmissionSource, SenderKind};
        let bot_list = state
            .storage
            .get_bot(&binding.bot_id)
            .map(|b| b.sender_allowlist)
            .unwrap_or_default();
        // IDEA 2 review F3: an adapter-flagged bot author (Telegram
        // `from.is_bot`, Discord `author.bot`) classifies as Bot —
        // the evaluator then never admits it via an allowlist.
        // Self-echo was already excluded above (the gate owns it).
        let sender_kind = if msg.sender_is_bot {
            SenderKind::Bot
        } else if msg.sender.is_some() {
            SenderKind::Human
        } else {
            SenderKind::Unknown
        };
        let v = evaluate(&AdmissionInput {
            source: AdmissionSource::ChannelMessage,
            channel,
            sender: msg.sender.as_deref(),
            sender_kind,
            accept_mode: crate::tools::cron::AcceptMode::Auto,
            bot_allowlist: &bot_list,
            channel_allowlist: &binding.sender_allowlist,
            exact_sender_filter: None,
            allow_bot_messages: false,
        });
        if v.decision == super::admission::Decision::Ignore {
            let would_id = super::tickets::channel_ticket_id(channel, &msg.id);
            // IDEA 2 review F2: claim the id in the seen-set FIRST,
            // exactly as the gate claims it. The claim reports
            // whether this delivery is the FIRST sighting: a
            // redelivery of an already-decided ignored message is a
            // known duplicate — its first delivery's audit lines
            // (this DM record AND the routine records from the hook
            // below) already stand, so neither is written again.
            // Id-less messages claim nothing (F7a) and are audited
            // per arrival, as before. Admitted decisions are never
            // deduped here: they are recorded only after a
            // successful ticket claim (below), which a redelivery
            // cannot repeat.
            let duplicate = !msg.id.trim().is_empty()
                && !state.storage.claim_channel_seen_id(channel, &msg.id);
            if !duplicate {
                super::admission::record_decision(&super::admission::make_record(
                    AdmissionSource::ChannelMessage,
                    &binding.bot_id,
                    channel,
                    Some(&msg.chat_id),
                    msg.sender.as_deref(),
                    sender_kind,
                    &v,
                    None,
                    would_id.clone(),
                ));
            }
            close_pre_intaked_ticket(state, channel, &binding.bot_id, &msg, &would_id);
            state.api_log(format!(
                "channel runner: {channel}/{}: sender not admitted ({}) — dropped, no ticket",
                msg.chat_id, v.reason
            ));
            // Routines are a SEPARATE admission domain from this
            // bot's DM conversation: the hook still runs, and each
            // routine's own admission decides (for THIS bot's
            // routines the same list produces their own ignored
            // records with routine ticket ids; another bot's
            // routines judge the sender against their own lists).
            // Without this, a DM-dropped sender would silently
            // starve every routine on the channel. A known
            // duplicate skips the hook too: its first delivery
            // already ran every routine's admission (and fire).
            if !duplicate {
                super::routine_triggers::on_channel_message(state, channel, &msg, false);
            }
            return Outcome::NotAllowed;
        }
        Some((v, sender_kind))
    };
    // 1. Ticket intake (atomic create-if-absent).
    let intake = state
        .tickets
        .intake(NewTicket::channel(&binding.bot_id, channel, &msg));
    let ticket_id = intake.ticket.id.clone();
    if !intake.created && intake.ticket.state != TicketState::Pending {
        // Accept-once: an identical event already has a ticket in
        // flight (or finished) — the owning instance handles it.
        return Outcome::Seen;
    }
    // 2. The existing gate (seen-set claim → self-echo → paused),
    //    unchanged. A fresh ticket that the gate drops is closed
    //    visibly instead of being dispatched.
    match gate(state.storage.as_ref(), channel, binding, &msg, now) {
        Gate::Seen => {
            drop_fresh_ticket(state, &ticket_id, "dropped_seen");
            return Outcome::Seen;
        }
        Gate::SelfEcho => {
            // Event-triggered routines: this message IS bot/account-
            // originated (the gate's own-post drop just fired), so
            // routines see it flagged as such — they exclude it
            // unless they opted in with allow_bot_messages.
            super::routine_triggers::on_channel_message(state, channel, &msg, true);
            state.api_log(format!(
                "channel runner: {channel}/{}: owner is typing as the account — \
                 auto-replies paused for 1h",
                msg.chat_id
            ));
            drop_fresh_ticket(state, &ticket_id, "dropped_self_echo");
            return Outcome::SelfEcho;
        }
        Gate::Paused => {
            drop_fresh_ticket(state, &ticket_id, "dropped_paused");
            return Outcome::Paused;
        }
        Gate::Proceed => {}
    }
    // 3. Claim the ticket (guarded — the pump may have won a
    //    pre-intaked webhook ticket first), then dispatch.
    if state.tickets.claim_one(&ticket_id, now_epoch()).is_none() {
        return Outcome::Seen;
    }
    // IDEA 2: the admitted decision is audited once the claim makes
    // this instance the owner, stamped with the REAL ticket id.
    if let Some((v, sender_kind)) = &admission_verdict {
        super::admission::record_decision(&super::admission::make_record(
            super::admission::AdmissionSource::ChannelMessage,
            &binding.bot_id,
            channel,
            Some(&msg.chat_id),
            msg.sender.as_deref(),
            *sender_kind,
            v,
            None,
            ticket_id.clone(),
        ));
    }
    let _ = state.tickets.transition(
        &ticket_id,
        &[TicketState::Claimed],
        TicketState::Running,
        "dispatch",
    );
    // Event-triggered routines: every channel family converges on
    // this funnel (legacy pollers, webhook-receive routes and BBP
    // bridges all reach handle_message via process_channel), so this
    // one hook covers them all. Matching runs after the own-post
    // drop above; fires are spawned inside, never blocking ingress.
    // Live path ONLY: pump re-drives skip this hook (it already
    // fired when the message was first intaked).
    super::routine_triggers::on_channel_message(state, channel, &msg, false);
    dispatch_claimed(state, &ticket_id, channel, binding, msg, false).await
}

/// IDEA 2: close a webhook-route pre-intaked ticket for a message
/// admission just ignored, so the pump never dispatches it (DESIGN
/// §5). With a real message id the ticket id is deterministic
/// ([`super::tickets::channel_ticket_id`]) and the close is a direct
/// lookup. An id-less message was intaked under a per-arrival nonce
/// key ([`super::tickets::NewTicket::channel`], IDEA 1 F7), so no
/// id lookup can find it — the close falls back to the stored
/// payload: the one Pending channel ticket for this bot+channel
/// whose stored message is itself id-less and matches this
/// arrival's chat/sender/text/ts (the route intaked the very same
/// message values the runner now sees). One ignored event closes
/// at most one ticket. (IDEA 2 review F4.)
fn close_pre_intaked_ticket(
    state: &AppState,
    channel: &str,
    bot_id: &str,
    msg: &InboundMessage,
    would_id: &str,
) {
    if let Some(existing) = state.tickets.get(would_id) {
        if existing.state == TicketState::Pending {
            drop_fresh_ticket(state, would_id, "dropped_not_allowed");
        }
        return;
    }
    if !msg.id.trim().is_empty() {
        return;
    }
    let pending = state.tickets.list(&super::tickets::TicketFilter {
        state: Some(TicketState::Pending),
        kind: Some(super::tickets::TicketKind::ChannelMessage),
        bot_id: Some(bot_id.to_string()),
    });
    for t in pending {
        if t.channel.as_deref() != Some(channel) {
            continue;
        }
        let Some(stored) = &t.msg else {
            continue;
        };
        if stored.id.trim().is_empty()
            && stored.chat_id == msg.chat_id
            && stored.sender == msg.sender
            && stored.text == msg.text
            && stored.ts == msg.ts
        {
            drop_fresh_ticket(state, &t.id, "dropped_not_allowed");
            return;
        }
    }
}

/// Close a just-intaked ticket the gate dropped (self-echo /
/// paused / already-seen): `done` with a visible outcome note,
/// never dispatched.
fn drop_fresh_ticket(state: &AppState, ticket_id: &str, note: &str) {
    let _ = state.tickets.update(ticket_id, |t| {
        if t.state == TicketState::Pending {
            t.state = TicketState::Done;
            t.outcome_note = Some(note.to_string());
        }
    });
}

fn ticket_needs_human(state: &AppState, ticket_id: &str, reason: &str) {
    let _ = state.tickets.update(ticket_id, |t| {
        t.state = TicketState::NeedsHuman;
        t.blocked_reason = Some(reason.to_string());
        t.next_attempt_at = None;
    });
}

/// The shared post-gate dispatch: the ticket is already `running`
/// (claimed by the live path or by the ticket pump). Runs the
/// Empty / BotMissing / NotConfigured checks, the harness turn,
/// and the ticketed delivery sequence (DESIGN.md §3/§4).
pub(crate) async fn dispatch_claimed(
    state: &AppState,
    ticket_id: &str,
    channel: &str,
    binding: &AutoReplyBinding,
    msg: InboundMessage,
    redrive: bool,
) -> Outcome {
    // N1: this ticket's execution is live in-process for the
    // whole dispatch (turn + delivery) — zombie recovery must
    // never touch it, whatever its age. (Channel turns are also
    // hard-capped at TURN_TIMEOUT_SECS; the registration makes
    // the invariant independent of that cap.)
    let _live_execution = super::tickets::register_live_execution(ticket_id);
    // Resolve the session exactly as dispatch_turn will (legacy
    // key when the conversation already has history there, else
    // the BBP routing string) and record it on the ticket — the
    // by_session join key for digests/approvals.
    let legacy_id = format!("chan_{channel}_{}", msg.chat_id);
    let legacy_exists = !state.storage.list_session_messages(&legacy_id).is_empty();
    let session_id = pick_session_id(legacy_exists, channel, &msg.chat_id);
    let _ = state.tickets.update(ticket_id, |t| {
        t.session_id = session_id.clone();
    });
    if msg.text.trim().is_empty() && msg.images.is_empty() {
        let _ = state.tickets.update(ticket_id, |t| {
            t.state = TicketState::Done;
            t.outcome_note = Some("dropped_empty".to_string());
        });
        return Outcome::Empty;
    }
    let Some(bot) = state.storage.get_bot(&binding.bot_id) else {
        state.api_log(format!(
            "channel runner: {channel}: bound bot {} no longer exists — skipping",
            binding.bot_id
        ));
        ticket_needs_human(state, ticket_id, "bot_missing");
        return Outcome::BotMissing;
    };
    if !state.harness.is_configured() {
        state.api_log(format!(
            "channel runner: {channel}: no LLM provider configured — cannot answer"
        ));
        ticket_needs_human(state, ticket_id, "not_configured");
        return Outcome::NotConfigured;
    }
    let (reply, watchdog_cut, failure) = match tokio::time::timeout(
        Duration::from_secs(TURN_TIMEOUT_SECS),
        dispatch_turn(state, &bot, channel, &msg, redrive),
    )
    .await
    {
        Ok(Ok(pair)) => pair,
        Ok(Err(e)) => {
            state.api_log(format!(
                "channel runner: {channel}/{}: turn failed: {e}",
                msg.chat_id
            ));
            let _ = state
                .tickets
                .fail_attempt(ticket_id, &e, "turn_failed_exhausted");
            return Outcome::TurnFailed;
        }
        Err(_) => {
            state.api_log(format!(
                "channel runner: {channel}/{}: turn timed out after {TURN_TIMEOUT_SECS}s",
                msg.chat_id
            ));
            let _ = state.tickets.fail_attempt(
                ticket_id,
                &format!("turn timed out after {TURN_TIMEOUT_SECS}s"),
                "turn_failed_exhausted",
            );
            return Outcome::TurnFailed;
        }
    };
    if reply.trim().is_empty() {
        let _ = state.tickets.update(ticket_id, |t| {
            t.state = TicketState::Done;
            t.outcome_note = Some("no_reply".to_string());
        });
        return Outcome::NoReply;
    }
    // Delivery (DESIGN.md §4): persist the reply on the ticket
    // with delivery=pending BEFORE any send, then attempt. A
    // watchdog-cut turn (BITE 1) stamps its outcome on the ticket
    // in the same write: the delivered text is the cut notice, and
    // the record must not read as a clean completion.
    let _ = state.tickets.update(ticket_id, |t| {
        t.delivery.status = DeliveryStatus::Pending;
        t.delivery.reply_text = Some(cap_reply(&reply));
        if let Some(cut) = &watchdog_cut {
            t.outcome_note = Some(format!("watchdog_cut:{cut}"));
        } else if let Some(f) = &failure {
            // Bug B: the delivered text is the truthful-abort
            // notice (the user sees the turn did not complete),
            // and the ticket record says so too — it must not
            // read as a clean completion.
            t.outcome_note = Some(format!("turn_unsuccessful:{f}"));
        }
    });
    deliver_ticket_reply(state, ticket_id, channel, &msg.chat_id).await
}

/// Attempt the send of a ticket's persisted reply (first attempt
/// and pump send-retries share this): mark `attempted` immediately
/// before the send call; confirmed → `done`; failure → delivery
/// back to `pending` with its own send-retry schedule, or after
/// [`MAX_SEND_ATTEMPTS`] sends, delivery `unknown` →
/// `needs_human(delivery_failed)`. The turn is NEVER re-run here.
pub(crate) async fn deliver_ticket_reply(
    state: &AppState,
    ticket_id: &str,
    channel: &str,
    chat_id: &str,
) -> Outcome {
    // N1: the delivery phase is live execution too — it runs
    // after the originating turn released the per-bot/session
    // turn lock, so lock state cannot prove liveness here; this
    // registration can, and zombie recovery honours it. (Nested
    // inside a dispatch/execute segment the registration is
    // refcounted; standalone send-retries register themselves.)
    let _live_execution = super::tickets::register_live_execution(ticket_id);
    let Some(ticket) = state.tickets.get(ticket_id) else {
        return Outcome::SendFailed;
    };
    let Some(reply) = ticket.delivery.reply_text.clone() else {
        return Outcome::SendFailed;
    };
    // Attention economy (IDEA 3, DESIGN §3.2): THE policy gate —
    // the only place it exists. The ticket's persisted reply is
    // classified `Result` and the effective ceiling applied
    // BEFORE the `attempted` stamp, so every background delivery
    // through this seam (channel replies, routine `deliver_to`,
    // pump send-retries — which re-gate and therefore resend the
    // same gated text) is at most one platform message while the
    // policy is enabled. With the policy disabled `decide`
    // returns the reply unchanged and the send below is
    // byte-identical to before. The decision is stamped on the
    // ticket in the same update that stamps `attempted`.
    let (config, config_bad) =
        super::attention::config_from_raw(state.storage.attention_config_raw().as_deref());
    if config_bad {
        state.api_log(
            "attention: stored settings.attention_economy is unusable — defaults applied"
                .to_string(),
        );
    }
    let capability_max = resolve_capabilities(state, channel).and_then(|c| c.max_text_len);
    let (text, mut stamp) = match super::attention::decide(&super::attention::AttentionInput {
        kind: super::attention::DeliveryKind::Result,
        channel,
        ticket_id,
        session_id: &ticket.session_id,
        text: &reply,
        capability_max,
        config: &config,
    }) {
        super::attention::AttentionDecision::Send { text, stamp } => (text, stamp),
        // `decide` returns Send for `Result` by construction; the
        // other variants exist for kinds this seam never passes.
        // Fail open to the untruncated reply rather than dropping
        // a delivery the ticket owns.
        _ => (reply.clone(), super::attention::AttentionStamp {
            ceiling: None,
            original_chars: reply.chars().count(),
            sent_chars: reply.chars().count(),
            truncated: false,
            at: 0,
        }),
    };
    stamp.at = now_epoch();
    let _ = state.tickets.update(ticket_id, |t| {
        t.delivery.status = DeliveryStatus::Attempted;
        t.delivery.attempts += 1;
        t.attention = Some(stamp.clone());
    });
    match send_reply(state, channel, chat_id, &text).await {
        Ok(sent_id) => {
            // Claim our own reply's platform id: when it comes back
            // through a poll (Discord), the seen gate drops it before
            // it can look like an owner takeover.
            if let Some(id) = sent_id {
                mark_seen(state.storage.as_ref(), channel, &id);
            }
            let _ = state.tickets.update(ticket_id, |t| {
                t.delivery.status = DeliveryStatus::Confirmed;
                t.delivery.last_error = None;
                t.state = TicketState::Done;
                t.next_attempt_at = None;
            });
            Outcome::Replied
        }
        Err(e) => {
            state.api_log(format!(
                "channel runner: {channel}/{chat_id}: send failed: {e}"
            ));
            let now = now_epoch();
            let _ = state.tickets.update(ticket_id, |t| {
                t.delivery.last_error = Some(e.clone());
                t.last_error = Some(e.clone());
                if t.delivery.attempts >= MAX_SEND_ATTEMPTS {
                    t.delivery.status = DeliveryStatus::Unknown;
                    t.state = TicketState::NeedsHuman;
                    t.blocked_reason = Some("delivery_failed".to_string());
                    t.next_attempt_at = None;
                } else {
                    // Retry the SEND via the pump, not the turn.
                    t.delivery.status = DeliveryStatus::Pending;
                    t.state = TicketState::Failed;
                    t.next_attempt_at =
                        Some(now + send_backoff_secs(t.delivery.attempts));
                }
            });
            Outcome::SendFailed
        }
    }
}

/// Pump entry for a channel ticket whose turn already produced a
/// persisted reply: retry the SEND only (DESIGN.md §4).
pub(crate) async fn retry_ticket_delivery(
    state: &AppState,
    ticket: &crate::server::tickets::Ticket,
) -> Outcome {
    let _ = state.tickets.transition(
        &ticket.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "delivery_retry",
    );
    let channel = ticket.channel.clone().unwrap_or_default();
    let chat_id = ticket.chat_id.clone().unwrap_or_default();
    deliver_ticket_reply(state, &ticket.id, &channel, &chat_id).await
}

/// Choose the session id for one channel conversation (BBP §10.4
/// as amended by Amendment A — dual-read, NO clean break): a
/// conversation that already has history under the legacy
/// `chan_<channel>_<chat_id>` key keeps resolving to that key, so
/// its stored history is never orphaned; a conversation with no
/// legacy history gets the new BBP routing string
/// `chan:<channel>:<account>:<conversation>` (account `"default"`).
/// Pure so the branch is unit-testable without storage.
pub(crate) fn pick_session_id(legacy_exists: bool, channel: &str, chat_id: &str) -> String {
    if legacy_exists {
        format!("chan_{channel}_{chat_id}")
    } else {
        ChannelAddress::new(channel, "default", chat_id, ConversationKind::Direct)
            .routing_string()
    }
}

/// Run one harness turn as `bot` for a channel message. Mirrors
/// `POST /api/bots/{id}/message` (`routes::bots::message_bot`): the
/// shared TurnPool admission (wait for a grant, never abandon as
/// "agent busy"), bot context, session persistence with a
/// sliding history window, auto-compact, language directive and the
/// per-bot provider override all behave the same as a UI-driven bot
/// chat. Session id: see [`pick_session_id`] (legacy
/// `chan_<channel>_<chat_id>` when that session already has
/// history, else the BBP routing string).
/// Run one channel turn; returns the reply plus, when the turn
/// watchdog cut the turn (BITE 1), the cut's stop reason, and —
/// when the harness flagged the turn unsuccessful or it was
/// cancelled (bug hunt 2026-11-05, Bug B) — that failure reason.
/// The reply of a cut/aborted turn IS the visible notice — it is
/// delivered like any other reply; the caller stamps the reason
/// on the ticket so the record shows the turn was cut / did not
/// complete, not a clean completion.
async fn dispatch_turn(
    state: &AppState,
    bot: &Bot,
    channel: &str,
    msg: &InboundMessage,
    redrive: bool,
) -> Result<(String, Option<String>, Option<String>), String> {
    // Dual-read probe (§10.4 / Amendment A): the conversation
    // "exists" under its legacy key when that session has any
    // stored messages — the same storage read side the turn itself
    // uses below (`list_session_messages` after appending).
    let legacy_id = format!("chan_{channel}_{}", msg.chat_id);
    let legacy_exists = !state.storage.list_session_messages(&legacy_id).is_empty();
    let session_id = pick_session_id(legacy_exists, channel, &msg.chat_id);
    // TurnPool intake (parallel-chat P2, design §2.1/§4-P2): the
    // channel session joins the SAME pool as `/api/chat` (same
    // `chat:{session}` key family, same per-bot budget). The old
    // behaviour — try the turn lock 20×250ms, then abandon the
    // message as "agent busy" — is gone: the turn WAITS for its
    // pool grant (FIFO per conversation) instead of giving up.
    // The wait is in-memory through the pool, deliberately NOT a
    // durable ticket queue of its own: the inbound message is
    // already backed by a durable ticket (the pump claims it, and
    // `dispatch_claimed`'s turn timeout bounds this whole future —
    // on timeout the ticket drops, which removes the queued turn,
    // and the ticket's fail-attempt schedule re-drives the message
    // later). Durability therefore lives in the ticket, where it
    // already was; the pool only orders admission. Intake refuses
    // only when the conversation's queue would exceed 10 waiting.
    let turn_key = crate::server::state::chat_turn_key(&session_id);
    let ticket = match state.pool.begin(&turn_key, Some(&bot.id)) {
        Ok(t) => t,
        Err(crate::server::turn_pool::QueueFull) => {
            return Err("turn queue full".to_string());
        }
    };
    let turn_id = ticket.turn_id.clone();
    let turn_seq = ticket.seq;

    let bot_ctx = resolve_bot_context(state, Some(&bot.id), Some(&msg.text))
        .map_err(|e| e.message().to_string())?;
    let (system_prompt, tools) = (bot_ctx.system_prompt, bot_ctx.tools);
    state.storage.touch_session(&session_id);
    // Auto-compact, same as the bot message route: summarize an
    // overgrown history in place before this turn. Best-effort.
    // Parallel-chat guard (design §2.2): skipped while a sibling
    // turn of this conversation is in flight — compact rewrites
    // history in place and must not run concurrently with one.
    // `begin` already counted THIS turn (a free slot is reserved in
    // place), so a running count of 1 means no sibling is flying.
    let siblings_in_flight = state.pool.running_count(&turn_key) > 1
        || state.pool.turns_for(&turn_key).len() > 1;
    if !siblings_in_flight {
        maybe_auto_compact(state, &session_id).await;
    }
    // Persist the user message at intake, before the grant, so a
    // queued turn's message is already in the transcript (design
    // §2.2); the history snapshot below is built after the grant.
    state
        .storage
        .append_session_message(&session_id, "user", &msg.text);
    // Wait for the pool grant: this is the wait that replaces the
    // old retry-and-abandon loop. The permit is held for the whole
    // turn and released on drop (completion, failure, or the
    // caller's timeout dropping this future alike).
    let _permit = state.pool.grant(ticket).await;
    let history = state.storage.list_session_messages(&session_id);
    let history_block = build_history_block(&history, 20);
    // Plan re-injection, same as the bot message route: an
    // unfinished plan from an earlier turn of this channel session
    // leads the prompt so the work is resumed, not forgotten.
    let plan_block = crate::tools::plan::open_plan_block(&session_id);
    let from_name = msg.sender.as_deref().unwrap_or("user");
    let lang = crate::server::language::resolve_language(&msg.text, msg.language_code.as_deref());
    let lang_rule = crate::server::language::language_directive(lang.as_deref());
    let provider_override = bot.provider_id.as_ref().map(|pid| ProviderOverride {
        provider_id: pid.clone(),
        model: bot.model.clone(),
    });
    // F8: a re-driven turn is at-least-once — the user message
    // was already appended by the interrupted attempt (and is
    // appended again below; the history block therefore shows it
    // twice) and its tool side effects may already have happened.
    // The recovery note tells the model exactly that. First
    // attempts get an empty note: their prompt is byte-identical
    // to before.
    let recovery_note = if redrive {
        format!("{}\n\n", super::tickets::RECOVERY_NOTE)
    } else {
        String::new()
    };
    let req = TurnRequest {
        prompt: format!(
            "{plan_block}{history_block}{recovery_note}{from_name} says:\n\n{}\n\nReply as yourself, naturally and in character.\n\n{PERSONALITY_RULE}\n\n{lang_rule}",
            msg.text
        ),
        strategy: "auto".to_string(),
        session_id: session_id.clone(),
        system_prompt,
        tool_index_at: bot_ctx.tool_index_at,
        tools,
        progress: None,
        provider_override,
        mode: None,
        bot_id: Some(bot.id.clone()),
        force_agent: false,
        images: msg.images.clone(),
    };
    // The runner lives in a spawned task: task-locals set by the
    // original request (there is none) do not exist here, so the
    // bot-factory scope the `create_bot` tool needs is established
    // explicitly — the same re-scoping the group DM executor does
    // for its background turns. The cold-DM scope rides along so a
    // channel turn can also open a cold DM to a teammate (`dm_bot`).
    // Per-turn cancel + turn-meta scopes (parallel-chat §2.5):
    // this turn registers its OWN signal under the session's chat
    // key, so `POST /api/turns/cancel` can stop this channel turn
    // by `turn_id`, or every turn of the conversation by session —
    // previously channel turns held only the lock and could not be
    // stopped at all.
    let meta = crate::server::turn_pool::TurnMeta {
        turn_id: turn_id.clone(),
        seq: turn_seq,
        key: turn_key.clone(),
    };
    let result = crate::harness::cancel::scope_turn_parallel(
        &turn_key,
        &turn_id,
        crate::server::turn_pool::scope_turn_meta(
            meta,
            super::routes::bot_groups::with_cold_dm_scope_origin(
                state,
                &bot.id,
                &bot.name,
                crate::groups::dm::DmOrigin::Direct,
                Some(msg.text.clone()),
                super::routes::bots::with_primary_note_scope(
                    state,
                    &bot.id,
                    with_bot_factory_scope(state, None, &bot.id, &bot.name, async {
                        state.harness.run_turn(req).await
                    }),
                ),
            ),
        ),
    )
    .await
    .map_err(|e| match e {
        TurnError::NotConfigured => "no LLM provider configured".to_string(),
        TurnError::Failed(msg) => msg,
        TurnError::FailedWithLlm { msg, .. } => msg,
    })?;
    // Channel conversations get the same reply cleaning as UI DM
    // and group replies: strip any tool/"research pack" JSON dump
    // the turn pasted into its answer BEFORE the text is persisted
    // and before it leaves this function — the caller sends the
    // returned text back out over the channel — so the message the
    // user receives and the stored history agree.
    let reply = sanitize_group_text(&result.reply);
    // Secret-egress GĐ1 (audit E1): the final channel reply is the
    // widest egress — its recipient is a third party. A known-value
    // hit REFUSES the send: the secret text is neither persisted nor
    // sent; a fixed short notice takes its place (and is what gets
    // persisted, so history and the channel agree), the interception
    // is audited with the store label only, and the turn completes
    // normally (the caller sees a non-empty reply and sends it).
    let reply = shield_channel_reply(&reply, &bot.id, &session_id);
    state
        .storage
        .append_session_message(&session_id, "assistant", &reply);
    // Watchdog cut (BITE 1): the wiring layer stamps the stop
    // reason into the turn's errors map; pass it to the caller.
    let watchdog_cut = result
        .errors
        .get("watchdog")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    // Unsuccessful / cancelled turn (Bug B): same treatment.
    let failure = result
        .errors
        .get("unsuccessful")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or_else(|| {
            result
                .errors
                .contains_key("cancelled")
                .then(|| "cancelled".to_string())
        });
    Ok((reply, watchdog_cut, failure))
}

/// The fixed notice substituted for a withheld channel reply. It
/// names no store class and no content — the audit log carries the
/// class for the owner; the channel peer only learns a reply was
/// withheld for safety.
pub(crate) const SECRET_WITHHELD_NOTICE: &str =
    "[A reply was withheld because it contained a known secret.]";

/// Production entry: scan with the process-global shield and audit
/// to the production audit log.
pub(crate) fn shield_channel_reply(text: &str, bot_id: &str, session_id: &str) -> String {
    shield_channel_reply_with(
        text,
        &crate::security::shield(),
        bot_id,
        session_id,
        &crate::server::state::boom_home_dir().join("approval-decisions.jsonl"),
    )
}

/// Shield one final channel reply: a known-secret hit substitutes
/// [`SECRET_WITHHELD_NOTICE`] and records a `secret_egress` audit
/// event (label only); anything else passes through unchanged.
pub(crate) fn shield_channel_reply_with(
    text: &str,
    shield: &crate::security::SecretShield,
    bot_id: &str,
    session_id: &str,
    audit_path: &std::path::Path,
) -> String {
    shield_reply_with(text, shield, bot_id, session_id, audit_path, "channel_reply")
}

/// Production entry for group replies: same shield, same notice,
/// same audit shape as channel replies (audit E1), with the audit
/// event's surface labelled `group_reply`.
pub(crate) fn shield_group_reply(text: &str, bot_id: &str, session_id: &str) -> String {
    shield_group_reply_with(
        text,
        &crate::security::shield(),
        bot_id,
        session_id,
        &crate::server::state::boom_home_dir().join("approval-decisions.jsonl"),
    )
}

/// Shield one final group reply (audit F2): group replies egress to
/// every member of the room, so a known-secret hit is withheld
/// exactly like a channel reply — notice substituted, interception
/// audited with the store label only.
pub(crate) fn shield_group_reply_with(
    text: &str,
    shield: &crate::security::SecretShield,
    bot_id: &str,
    session_id: &str,
    audit_path: &std::path::Path,
) -> String {
    shield_reply_with(text, shield, bot_id, session_id, audit_path, "group_reply")
}

/// Production entry for bot-to-bot DM replies: same shield, same
/// notice, same audit shape as channel/group replies, with the
/// audit event's surface labelled `dm_reply`.
pub(crate) fn shield_dm_reply(text: &str, bot_id: &str, session_id: &str) -> String {
    shield_dm_reply_with(
        text,
        &crate::security::shield(),
        bot_id,
        session_id,
        &crate::server::state::boom_home_dir().join("approval-decisions.jsonl"),
    )
}

/// Shield one final bot-to-bot DM reply: a DM reply is quoted back
/// to the sender bot (sync) and persisted in the DM thread (sync AND
/// async), and the sender may relay it into a group — so a
/// known-secret hit is withheld exactly like a channel/group reply:
/// notice substituted, interception audited with the store label
/// only. Without this scan the `run_prepared_dm` chokepoint applied
/// only sanitize/strip helpers and a known secret persisted and
/// delivered raw.
pub(crate) fn shield_dm_reply_with(
    text: &str,
    shield: &crate::security::SecretShield,
    bot_id: &str,
    session_id: &str,
    audit_path: &std::path::Path,
) -> String {
    shield_reply_with(text, shield, bot_id, session_id, audit_path, "dm_reply")
}

/// Production entry for the SEND side of a cold bot-to-bot DM: scan
/// the outgoing task/context before anything is persisted or
/// delivered (see [`shield_dm_send_with`]).
pub(crate) fn shield_dm_send(text: &str, bot_id: &str, session_id: &str) -> Result<(), String> {
    shield_dm_send_with(
        text,
        &crate::security::shield(),
        bot_id,
        session_id,
        &crate::server::state::boom_home_dir().join("approval-decisions.jsonl"),
    )
}

/// Shield one outgoing cold-DM body (task + context). Unlike a reply
/// — where a notice is substituted so the exchange still completes —
/// a SEND is the sender bot's own composition: on a known-secret hit
/// the DM is refused outright (nothing delivered, interception
/// audited label-only with surface `dm_send`) and the sender is told
/// to redo it without the secret. The executor records the refusal
/// as a metadata-only `blocked` row in the DM ledger — the blocked
/// text itself is never persisted anywhere. Before this scan a
/// cold DM's task was persisted and handed to the recipient raw; the
/// reply-side shield could not protect it, because the recipient
/// might legitimately quote the task back in a clean-looking reply.
pub(crate) fn shield_dm_send_with(
    text: &str,
    shield: &crate::security::SecretShield,
    bot_id: &str,
    session_id: &str,
    audit_path: &std::path::Path,
) -> Result<(), String> {
    shield_dm_send_classified_with(text, shield, bot_id, session_id, audit_path)
        .map_err(|block| block.reason)
}

/// Why a cold-DM send was refused: the sender-facing reason plus the
/// shield's classification of the secret that stopped it. The class
/// is a category label (`StoreClass::label`) — never the value, and
/// never derived from it — so it is safe to persist on the refusal
/// record in the DM ledger.
pub(crate) struct DmSendBlock {
    pub store_class: crate::security::StoreClass,
    pub reason: String,
}

/// Production entry for the classified send shield: same scan and
/// audit as [`shield_dm_send`], but the caller also learns WHICH
/// class of secret stopped the send, for the refusal record.
pub(crate) fn shield_dm_send_classified(
    text: &str,
    bot_id: &str,
    session_id: &str,
) -> Result<(), DmSendBlock> {
    shield_dm_send_classified_with(
        text,
        &crate::security::shield(),
        bot_id,
        session_id,
        &crate::server::state::boom_home_dir().join("approval-decisions.jsonl"),
    )
}

/// Classified variant of [`shield_dm_send_with`] (custom shield +
/// audit path, for tests).
pub(crate) fn shield_dm_send_classified_with(
    text: &str,
    shield: &crate::security::SecretShield,
    bot_id: &str,
    session_id: &str,
    audit_path: &std::path::Path,
) -> Result<(), DmSendBlock> {
    match shield.first_hit(text) {
        Some(store) => {
            crate::security::secret_shield::audit_secret_egress_at(
                audit_path,
                "dm_send",
                bot_id,
                session_id,
                store,
            );
            Err(DmSendBlock {
                store_class: store,
                reason: "Your DM was NOT sent: it contains a known secret (a stored credential). \
                 Secrets never travel bot-to-bot. Redo the task without the secret value — \
                 refer to the credential by name if the teammate needs it."
                    .to_string(),
            })
        }
        None => Ok(()),
    }
}

/// Shared reply shield for the channel (`channel_reply`) and group
/// (`group_reply`) surfaces: `surface` is the audit event's tool
/// label; every other field of the event is identical.
pub(crate) fn shield_reply_with(
    text: &str,
    shield: &crate::security::SecretShield,
    bot_id: &str,
    session_id: &str,
    audit_path: &std::path::Path,
    surface: &str,
) -> String {
    match shield.first_hit(text) {
        Some(store) => {
            crate::security::secret_shield::audit_secret_egress_at(
                audit_path,
                surface,
                bot_id,
                session_id,
                store,
            );
            SECRET_WITHHELD_NOTICE.to_string()
        }
        None => text.to_string(),
    }
}

/// The channel's declared capabilities for capability
/// consumption (BBP P7, design §5): registry v2 first (an
/// adapter's manifest is the live declaration), the builtin
/// §5.2 table as the fallback for channels with no adapter.
pub(crate) fn resolve_capabilities(
    state: &AppState,
    channel: &str,
) -> Option<ChannelCapabilities> {
    state
        .channel_adapters
        .capabilities(channel)
        .or_else(|| builtin_capabilities(channel))
}

/// Pure capability pre-emption (BBP P7): when `caps` declares an
/// action impossible, the answer is a local `unsupported` (4001)
/// response and the adapter is never called. Returns `None` when
/// the action is NOT pre-empted (the adapter decides). Gated:
///
/// - `MessageReact` / `MessageUnreact`: `reactions` is
///   [`ReactionSupport::None`], or `Fixed(set)` not containing
///   the emoji;
/// - `TypingStart` / `TypingStop`: `caps.typing` is false;
/// - `MessageEdit`: `caps.edit` is [`Support::Unsupported`];
/// - `MessageDelete` with `for_everyone: true`:
///   `caps.delete_for_everyone` is [`Support::Unsupported`]
///   (a `for_everyone: false` delete is NOT gated — deleting an
///   own-side copy is a lesser operation the row does not model).
///
/// Every other action is not pre-empted.
pub(crate) fn preempted_by_capabilities(
    caps: &ChannelCapabilities,
    action: &ChannelAction,
) -> Option<ActionResponse> {
    let unsupported = || ActionResponse::unsupported(uuid::Uuid::new_v4().to_string());
    match action {
        ChannelAction::MessageReact { emoji, .. }
        | ChannelAction::MessageUnreact { emoji, .. } => match &caps.reactions {
            ReactionSupport::None => Some(unsupported()),
            ReactionSupport::Fixed(set) if !set.iter().any(|e| e == emoji) => {
                Some(unsupported())
            }
            _ => None,
        },
        ChannelAction::TypingStart | ChannelAction::TypingStop => {
            if caps.typing {
                None
            } else {
                Some(unsupported())
            }
        }
        ChannelAction::MessageEdit { .. } => {
            if caps.edit == Support::Unsupported {
                Some(unsupported())
            } else {
                None
            }
        }
        ChannelAction::MessageDelete { for_everyone, .. } => {
            if *for_everyone && caps.delete_for_everyone == Support::Unsupported {
                Some(unsupported())
            } else {
                None
            }
        }
        _ => None,
    }
}

/// The capability choke point for adapter actions (BBP P7): every
/// runner-issued adapter action goes through here. Returns `None`
/// when registry v2 has no adapter for the channel (the caller
/// uses its legacy path); otherwise consults the channel's
/// capabilities via [`preempted_by_capabilities`] BEFORE calling
/// `act` — a pre-empted action returns its local 4001 response
/// with ZERO adapter calls — and otherwise forwards to the
/// adapter exactly once.
pub(crate) async fn act_via_adapter(
    state: &AppState,
    channel: &str,
    address: Option<ChannelAddress>,
    action: ChannelAction,
) -> Option<ActionResponse> {
    let handle = state.channel_adapters.adapter(channel)?;
    if let Some(caps) = resolve_capabilities(state, channel) {
        if let Some(preempted) = preempted_by_capabilities(&caps, &action) {
            return Some(preempted);
        }
    }
    Some(handle.act(address, action).await)
}

/// Send ONE chunk of a reply through the dual-stack logic
/// (extracted from the pre-P7 `send_reply` body, behavior
/// unchanged): the registry-v2 adapter — via
/// [`act_via_adapter`], with the content first run through
/// [`degrade_content`] against the channel's capabilities
/// (degradations are logged; a plain `Text` content passes
/// through degradation unchanged) — is preferred, and only an
/// `Ok` action response is final; a failed / unsupported /
/// pre-empted response (or no adapter at all) falls through to
/// the legacy per-channel match.
async fn send_one_chunk(
    state: &AppState,
    channel: &str,
    chat_id: &str,
    text: &str,
) -> Result<Option<String>, String> {
    if state.channel_adapters.adapter(channel).is_some() {
        let mut content = MessageContent::text(text);
        if let Some(caps) = resolve_capabilities(state, channel) {
            let (degraded, degradations) = degrade_content(&content, &caps);
            for degradation in &degradations {
                state.api_log(format!(
                    "channel runner: {channel}/{chat_id}: degraded {} for channel capabilities",
                    degradation.detail
                ));
            }
            content = degraded;
        }
        let response = act_via_adapter(
            state,
            channel,
            Some(ChannelAddress {
                channel_id: channel.to_string(),
                account_id: "default".to_string(),
                conversation_id: chat_id.to_string(),
                conversation_kind: ConversationKind::Direct,
                thread_id: None,
            }),
            ChannelAction::MessageSend { content },
        )
        .await;
        if let Some(response) = response {
            if response.status == ActionStatus::Ok {
                return Ok(response.data.get("message_id").and_then(|v| {
                    v.as_str()
                        .map(|s| s.to_string())
                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                }));
            }
        }
    }
    let token = state
        .channels
        .channel_token(channel)
        .map_err(|e| e.message)?;
    let api = state.channels.channel_api_base(channel);
    match channel {
        "telegram" => telegram::send_text(&api, &token, chat_id, text)
            .await
            .map(|id| Some(id.to_string())),
        "discord" => discord::send_text(&api, &token, chat_id, text)
            .await
            .map(Some),
        "messenger" => messenger::send_text(&api, &token, chat_id, text)
            .await
            .map(Some),
        "slack" => slack::send_text(&api, &token, chat_id, text)
            .await
            .map(Some),
        "whatsapp" => whatsapp::send_text(&api, &token, chat_id, text)
            .await
            .map(Some),
        "line" => line::send_text(&api, &token, chat_id, text)
            .await
            .map(|_| None),
        "zalo" => zalo::send_text(&api, &token, chat_id, text)
            .await
            .map(Some),
        "feishu" => {
            // Feishu send needs the credential PAIR (unlike the
            // single-token siblings): `token` here is the App Secret,
            // the App ID comes from the stored channel's secrets —
            // the same place the registry keeps it.
            let app_id = state
                .channels
                .channel_secret("feishu", "app_id")
                .ok_or_else(|| {
                    "Feishu App ID chưa được lưu — hãy connect lại".to_string()
                })?;
            feishu::send_text(&api, &app_id, &token, chat_id, text)
                .await
                .map(Some)
        }
        other => Err(format!("no send function for channel {other}")),
    }
}

/// Send the reply through the channel adapter's own `send_text`
/// (the same functions the channel tools and the registry self-test
/// use), with the credential + API base from the registry. `Ok`
/// carries the platform message id when the adapter returns one.
/// Shared with the cron scheduler, which delivers job replies to a
/// job's `deliver_to` target through this same path.
///
/// BBP P7 (capability consumption, design §5): the channel's
/// declared `max_text_len` (registry v2 first, builtin table as
/// fallback — see [`resolve_capabilities`]) chunks the reply via
/// [`chunk_text`], and the chunks go through the dual-stack
/// single-send ([`send_one_chunk`]) IN ORDER. Every chunk id the
/// platform returns is claimed via [`mark_seen`] (so a chunk that
/// comes back through a poll cannot look like an owner takeover);
/// `Ok` carries the LAST chunk's id. A mid-sequence failure logs
/// which chunk failed — stating plainly that delivery is PARTIAL
/// (the earlier chunks are already on the channel) — and returns
/// `Err`. When the capability cap is unknown, or the text fits in
/// one message, there is exactly one chunk and behavior is
/// byte-identical to the pre-P7 single send.
pub(crate) async fn send_reply(
    state: &AppState,
    channel: &str,
    chat_id: &str,
    text: &str,
) -> Result<Option<String>, String> {
    let max_chars = resolve_capabilities(state, channel)
        .and_then(|caps| caps.max_text_len)
        .map(|n| n as usize)
        .filter(|n| *n > 0);
    let chunks: Vec<String> = match max_chars {
        Some(max) if text.chars().count() > max => chunk_text(text, max),
        _ => vec![text.to_string()],
    };
    let total = chunks.len();
    let mut last_id: Option<String> = None;
    for (idx, chunk) in chunks.iter().enumerate() {
        match send_one_chunk(state, channel, chat_id, chunk).await {
            Ok(sent_id) => {
                if let Some(id) = &sent_id {
                    mark_seen(state.storage.as_ref(), channel, id);
                }
                last_id = sent_id;
            }
            Err(e) => {
                if total > 1 {
                    state.api_log(format!(
                        "channel runner: {channel}/{chat_id}: send_reply chunk {}/{} failed: {e} — partial delivery ({}/{} chunks sent)",
                        idx + 1,
                        total,
                        idx,
                        total
                    ));
                }
                return Err(e);
            }
        }
    }
    Ok(last_id)
}

#[cfg(test)]
mod tests;
