//! BBP v1 adapter layer (design: `bridge-protocol-design.md` §7.2,
//! §3.6) — registry v2 alongside the legacy [`FileChannelRegistry`].
//!
//! This module is **additive only** (Amendment A): the legacy
//! registry, its dispatch matches, and its callers are untouched.
//! New consumers (the channel runner's send path first) prefer an
//! adapter from [`AdapterRegistry`] and fall back to the legacy path
//! whenever the adapter is absent, fails, or reports `unsupported`.
//!
//! Contents:
//! - [`ChannelAdapter`] — the shared seam (§7.2), implemented by
//!   in-core channels directly and by [`BridgeClient`] over the wire.
//! - [`TelegramAdapter`] — the trait's first in-core implementation,
//!   a thin wrapper over the existing `telegram` free functions that
//!   reads the SAME `StoredChannel` file the legacy registry reads.
//! - [`BridgeClient`] — the §3.6 wire skeleton: hello, actions with
//!   mandatory `echo` verification, and drain-based event polling
//!   (SSE is the primary binding; drain is the §3.6 fallback this
//!   skeleton uses until a supervisor lands in P1).
//!
//! Interpretation notes (Worker 1's model shapes govern):
//! - The design's trait sketch carries `address` on the action
//!   request, not on the action itself — Worker 1's
//!   [`ChannelAction`] variants hold only params and
//!   [`ActionRequest`] is `{action_id, action, address?}`. The
//!   trait's `act` therefore takes `address: Option<ChannelAddress>`
//!   beside the action: the two halves of an `ActionRequest`.
//! - The design's `connect(&AccountConfig)` type does not exist in
//!   the model layer; P0 adapters are single-account, so `connect` /
//!   `disconnect` / `test` / `subscribe` take the `account_id` the
//!   design's other methods already use (`"default"` today).

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, RwLock},
    time::Duration,
};

use async_trait::async_trait;
use serde_json::json;

use crate::server::state::{now_iso, ChannelError};

use super::{
    load_stored_channel_from,
    model::{
        builtin_capabilities, ActionRequest, ActionResponse, ActionStatus, ChannelAction,
        ChannelAddress, ChannelCapabilities, ChannelManifest, ChannelMessage, ChannelWorld,
        ConversationKind, EventEnvelope, EventKind, HelloResponse, LoginFlow, ManifestKind,
        ManifestRuntime, ManifestTransport, MessageContent,
    },
    telegram, StoredChannel,
};

// ---------------------------------------------------------------------------
// §7.2 The shared seam
// ---------------------------------------------------------------------------

/// The channel account's own identity, returned by
/// [`ChannelAdapter::test`] (minimal per the P0 spec: the stable
/// platform id plus a display label when the platform gives one).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountInfo {
    pub platform_user_id: String,
    pub display_name: Option<String>,
}

/// The runner's ingestion point (§7.2): adapters push
/// [`EventEnvelope`]s into the sink; the subscription ends when the
/// sink's receiving end is dropped (push then fails) or the adapter
/// returns from `subscribe`. A clonable wrapper over an mpsc sender
/// so several adapter tasks can share one ingestion channel.
#[derive(Clone)]
pub struct EventSink {
    tx: tokio::sync::mpsc::Sender<EventEnvelope>,
}

impl EventSink {
    pub fn new(tx: tokio::sync::mpsc::Sender<EventEnvelope>) -> Self {
        Self { tx }
    }

    /// Push one event. `Err` means the consumer is gone — adapters
    /// treat that as a clean end of the subscription.
    pub async fn push(&self, ev: EventEnvelope) -> Result<(), ChannelError> {
        self.tx
            .send(ev)
            .await
            .map_err(|_| ChannelError::new(500, "event sink closed"))
    }

    /// Whether the receiving end has been dropped.
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

/// One channel behind the BBP seam (§7.2). In-core channels
/// implement this directly in Rust; external bridges are reached
/// through [`BridgeClient`], which implements the same trait over
/// the §3.6 wire binding — consumers cannot tell them apart.
#[async_trait]
pub trait ChannelAdapter: Send + Sync {
    /// The channel's manifest (§8): the same struct a bridge's
    /// `bridge.json` deserializes into. Capabilities are read from
    /// here (`manifest().capabilities`), never hard-coded per caller.
    fn manifest(&self) -> &ChannelManifest;

    /// Establish (or verify) the connection for one account. For
    /// in-core adapters in P0 this is a live credential verification;
    /// persisting credentials stays the legacy registry's job (see
    /// [`TelegramAdapter`]).
    async fn connect(&self, account_id: &str) -> Result<(), ChannelError>;

    /// End the connection for one account.
    async fn disconnect(&self, account_id: &str) -> Result<(), ChannelError>;

    /// Live self-test: verify the account's credential against the
    /// platform and return its identity.
    async fn test(&self, account_id: &str) -> Result<AccountInfo, ChannelError>;

    /// Stream events for one account into `sink` until the sink
    /// closes or the adapter fails. Polling adapters run their poll
    /// loop inside this method (§7.2).
    async fn subscribe(&self, account_id: &str, sink: EventSink) -> Result<(), ChannelError>;

    /// Issue one §3.4 action and return its §3.5 response envelope.
    /// Actions are never fire-and-forget at this seam: an action the
    /// channel cannot perform returns `ActionStatus::Unsupported`
    /// (retcode 4001), a failed one `ActionStatus::Failed` — the
    /// caller (dual-stack send) decides whether to fall back.
    async fn act(
        &self,
        address: Option<ChannelAddress>,
        action: ChannelAction,
    ) -> ActionResponse;

    /// Start a §6 login session. Login sessions are P6: the default
    /// implementation says so explicitly, and adapters opt in by
    /// overriding once the login-session API lands.
    async fn login_session(&self, _flow_id: &str) -> Result<(), ChannelError> {
        Err(ChannelError::new(
            501,
            "login sessions are not supported by this adapter yet",
        ))
    }
}

/// A registered channel, either in-core or behind a bridge (§7.2).
#[derive(Clone)]
pub enum ChannelHandle {
    InCore(Arc<dyn ChannelAdapter>),
    Bridge(Arc<BridgeClient>),
}

impl ChannelHandle {
    /// The handle viewed through the shared trait — for `Bridge`
    /// this is the `BridgeClient`'s wire implementation.
    pub fn as_adapter(&self) -> &dyn ChannelAdapter {
        match self {
            ChannelHandle::InCore(adapter) => &**adapter,
            ChannelHandle::Bridge(client) => &**client as &dyn ChannelAdapter,
        }
    }

    pub fn manifest(&self) -> &ChannelManifest {
        self.as_adapter().manifest()
    }

    pub fn capabilities(&self) -> ChannelCapabilities {
        self.manifest().capabilities.clone()
    }

    pub async fn act(
        &self,
        address: Option<ChannelAddress>,
        action: ChannelAction,
    ) -> ActionResponse {
        self.as_adapter().act(address, action).await
    }
}

/// Registry v2 (§7.2): channel id → [`ChannelHandle`]. Lives
/// ALONGSIDE the legacy `FileChannelRegistry` (held separately on
/// `AppState`); the old registry's behavior is not modified. New
/// paths consult this registry first and fall back to legacy.
#[derive(Default)]
pub struct AdapterRegistry {
    handles: RwLock<HashMap<String, ChannelHandle>>,
}

impl AdapterRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register an in-core adapter under a channel id (replacing
    /// any handle previously registered under the same id).
    pub fn register_adapter(&self, id: impl Into<String>, adapter: Arc<dyn ChannelAdapter>) {
        if let Ok(mut map) = self.handles.write() {
            map.insert(id.into(), ChannelHandle::InCore(adapter));
        }
    }

    /// Register an external bridge client under a channel id.
    pub fn register_bridge(&self, id: impl Into<String>, client: Arc<BridgeClient>) {
        if let Ok(mut map) = self.handles.write() {
            map.insert(id.into(), ChannelHandle::Bridge(client));
        }
    }

    /// Remove the handle for a channel id (additive, P1: the bridge
    /// supervisor drops a bridge that fails its health checks so the
    /// runner stops ingesting from it and a later tick can re-adopt
    /// or respawn it). Returns true when a handle was present.
    /// Callers fall back to the legacy path for unregistered ids, so
    /// unregistering never breaks the dual-stack send.
    pub fn unregister(&self, id: &str) -> bool {
        self.handles
            .write()
            .map(|mut map| map.remove(id).is_some())
            .unwrap_or(false)
    }

    /// The handle for a channel id, or `None` when this registry
    /// has no adapter for it (callers then use the legacy path).
    pub fn adapter(&self, id: &str) -> Option<ChannelHandle> {
        self.handles
            .read()
            .ok()
            .and_then(|map| map.get(id).cloned())
    }

    /// The declared capabilities for a channel id (§5), or `None`
    /// for an unregistered id.
    pub fn capabilities(&self, id: &str) -> Option<ChannelCapabilities> {
        self.adapter(id).map(|h| h.capabilities())
    }

    /// The manifest for a channel id (§8), or `None` for an
    /// unregistered id.
    pub fn manifest(&self, id: &str) -> Option<ChannelManifest> {
        self.adapter(id).map(|h| h.manifest().clone())
    }

    /// All registered channel ids (sorted, for stable listings).
    pub fn ids(&self) -> Vec<String> {
        self.handles
            .read()
            .map(|map| {
                let mut ids: Vec<String> = map.keys().cloned().collect();
                ids.sort();
                ids
            })
            .unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// TelegramAdapter — the trait's first in-core implementation
// ---------------------------------------------------------------------------

/// In-core Telegram adapter: a thin trait wrapper over the existing
/// `telegram` free functions.
///
/// Credential resolution mirrors `FileChannelRegistry` EXACTLY:
/// constructed with the same `base_dir` (the Dias home dir —
/// `FileChannelRegistry::new()` is `with_base_dir(dias_home_dir())`)
/// and the same API base (`telegram::API_BASE`, which
/// `with_base_dir` passes for Telegram). The stored token is loaded
/// from the SAME `StoredChannel` file
/// (`<base_dir>/channels/telegram.json`, legacy
/// `<base_dir>/channels.json` fallback) via
/// [`load_stored_channel_from`] **at call time** — connect, test,
/// subscribe and act each re-read it, never caching at
/// construction — because the legacy path re-reads it per call and
/// reconnect-rotation must keep working identically.
pub struct TelegramAdapter {
    base_dir: PathBuf,
    api_base: String,
    manifest: ChannelManifest,
}

impl TelegramAdapter {
    pub fn new(base_dir: PathBuf, api_base: String) -> Self {
        Self {
            base_dir,
            api_base,
            manifest: telegram_manifest(),
        }
    }

    /// Load the stored Telegram credential at call time (see the
    /// type docs). Same error shape as the registry's `stored_token`.
    fn stored(&self) -> Result<StoredChannel, ChannelError> {
        load_stored_channel_from(&self.base_dir, "telegram").ok_or_else(|| {
            ChannelError::bad_request("Telegram chưa được kết nối — hãy connect trước")
        })
    }

    fn token(&self) -> Result<String, ChannelError> {
        Ok(self.stored()?.token)
    }
}

/// The builtin manifest for Telegram (§8: in-core channels expose
/// the same descriptor from Rust constants), capabilities from the
/// §5.2 table via [`builtin_capabilities`].
fn telegram_manifest() -> ChannelManifest {
    ChannelManifest {
        manifest_version: 1,
        id: "telegram".to_string(),
        display_name: "Telegram".to_string(),
        kind: ManifestKind::Builtin,
        version: env!("CARGO_PKG_VERSION").to_string(),
        protocol_versions: vec![1],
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
        capabilities: builtin_capabilities("telegram")
            .expect("telegram has a builtin capability table"),
        login_flows: vec![LoginFlow {
            id: "token".to_string(),
            label_i18n: "loginFlow.tokenTitle".to_string(),
            steps: vec!["user_input:token".to_string()],
        }],
        actions: ["message.send", "message.edit", "message.delete"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        events: ["message.created"].iter().map(|s| s.to_string()).collect(),
        pacing: None,
    }
}

#[async_trait]
impl ChannelAdapter for TelegramAdapter {
    fn manifest(&self) -> &ChannelManifest {
        &self.manifest
    }

    /// Verify the stored credential live (`getMe`). Credential
    /// PERSISTENCE stays the legacy registry's job in P0: `connect`
    /// on the legacy path is what writes the token file; this
    /// adapter only ever reads it.
    async fn connect(&self, _account_id: &str) -> Result<(), ChannelError> {
        let token = self.token()?;
        telegram::verify_token(&self.api_base, &token)
            .await
            .map_err(ChannelError::upstream)?;
        Ok(())
    }

    /// No-op in P0: disconnecting (credential removal) stays the
    /// legacy registry's job, exactly like persistence — the adapter
    /// holds no per-account state to tear down.
    async fn disconnect(&self, _account_id: &str) -> Result<(), ChannelError> {
        Ok(())
    }

    async fn test(&self, _account_id: &str) -> Result<AccountInfo, ChannelError> {
        let token = self.token()?;
        let identity = telegram::verify_token(&self.api_base, &token)
            .await
            .map_err(ChannelError::upstream)?;
        let display_name = identity
            .username
            .map(|u| format!("@{u}"))
            .or_else(|| {
                if identity.first_name.is_empty() {
                    None
                } else {
                    Some(identity.first_name.clone())
                }
            });
        Ok(AccountInfo {
            platform_user_id: identity.id.to_string(),
            display_name,
        })
    }

    /// Poll loop over `telegram::get_updates` with an internal
    /// cursor (the newest update id seen, mirroring the runner's
    /// cursor handling). Each inbound message converts via
    /// [`ChannelMessage::from_inbound`] and is pushed as a
    /// `message.created` envelope with
    /// `event_id = "telegram:<update_id>"`.
    ///
    /// Conversation-kind heuristic (P0, documented): a chat id
    /// starting with `-` is a group, anything else a DM —
    /// `get_updates`' normalized `InboundMessage` has already lost
    /// the platform chat type, so the adapter cannot do better
    /// until it parses updates natively.
    ///
    /// Photo download is NOT done here (the legacy poll path
    /// resolves `image_file_id`s while it holds the token; this
    /// skeleton forwards what `get_updates` yields). A poll error
    /// ends the subscription with that error; the sink closing
    /// ends it cleanly.
    async fn subscribe(&self, _account_id: &str, sink: EventSink) -> Result<(), ChannelError> {
        let token = self.token()?;
        let mut cursor: Option<String> = None;
        loop {
            if sink.is_closed() {
                return Ok(());
            }
            let msgs = telegram::get_updates(&self.api_base, &token, cursor.as_deref(), None)
                .await
                .map_err(ChannelError::upstream)?;
            for msg in &msgs {
                if let Ok(id) = msg.id.parse::<i64>() {
                    let advance = match &cursor {
                        Some(cur) => cur.parse::<i64>().map(|c| id > c).unwrap_or(true),
                        None => true,
                    };
                    if advance {
                        cursor = Some(msg.id.clone());
                    }
                }
                let kind = if msg.chat_id.starts_with('-') {
                    ConversationKind::Group
                } else {
                    ConversationKind::Direct
                };
                let channel_msg = ChannelMessage::from_inbound("telegram", kind, msg);
                let mut envelope = EventEnvelope::new(
                    format!("telegram:{}", msg.id),
                    if channel_msg.ts.is_empty() {
                        now_iso()
                    } else {
                        channel_msg.ts.clone()
                    },
                    "telegram",
                    "default",
                    EventKind::MessageCreated,
                );
                envelope.address = Some(channel_msg.address.clone());
                envelope.actor = Some(channel_msg.author.clone());
                envelope.message = Some(channel_msg);
                if sink.push(envelope).await.is_err() {
                    return Ok(());
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn act(
        &self,
        address: Option<ChannelAddress>,
        action: ChannelAction,
    ) -> ActionResponse {
        // In-process actions have no caller-minted id; the response
        // still needs an `echo`, so one is minted here (the wire
        // path's correlation contract, §3.5).
        let echo = uuid::Uuid::new_v4().to_string();
        let Some(address) = address else {
            // Every P0 Telegram action is conversation-scoped.
            return ActionResponse::failed(echo, 4004, "missing address for telegram action");
        };
        let token = match self.token() {
            Ok(t) => t,
            Err(e) => return ActionResponse::failed(echo, 5001, e.message),
        };
        let chat_id = address.conversation_id.as_str();
        match action {
            ChannelAction::MessageSend { content } => {
                match telegram::send_text(&self.api_base, &token, chat_id, &content.plain_text())
                    .await
                {
                    Ok(id) => {
                        ActionResponse::ok(echo, json!({ "message_id": id.to_string() }))
                    }
                    Err(e) => ActionResponse::failed(echo, 2001, e),
                }
            }
            ChannelAction::MessageEdit {
                message_id,
                content,
            } => {
                let Ok(mid) = message_id.parse::<i64>() else {
                    return ActionResponse::failed(
                        echo,
                        2001,
                        format!("invalid telegram message_id: {message_id}"),
                    );
                };
                match telegram::edit_message(
                    &self.api_base,
                    &token,
                    chat_id,
                    mid,
                    &content.plain_text(),
                )
                .await
                {
                    Ok(id) => {
                        ActionResponse::ok(echo, json!({ "message_id": id.to_string() }))
                    }
                    Err(e) => ActionResponse::failed(echo, 2001, e),
                }
            }
            ChannelAction::MessageDelete { message_id, .. } => {
                let Ok(mid) = message_id.parse::<i64>() else {
                    return ActionResponse::failed(
                        echo,
                        2001,
                        format!("invalid telegram message_id: {message_id}"),
                    );
                };
                match telegram::delete_message(&self.api_base, &token, chat_id, mid).await {
                    Ok(()) => ActionResponse::ok(echo, json!({})),
                    Err(e) => ActionResponse::failed(echo, 2001, e),
                }
            }
            // TypingStart/Stop included: telegram.rs has no
            // sendChatAction wrapper, and adding one is out of P0
            // scope — `unsupported` (4001) is the spec-honest answer.
            _ => ActionResponse::unsupported(echo),
        }
    }
}

// ---------------------------------------------------------------------------
// BridgeClient — the §3.6 wire skeleton
// ---------------------------------------------------------------------------

/// Client for an external BBP bridge, implementing
/// [`ChannelAdapter`] over the §3.6 HTTP binding. P0 skeleton: the
/// supervisor that spawns/adopts bridges lands in P1; this client
/// is constructed with an already-known base URL + manifest.
///
/// Event subscription uses the drain fallback
/// (`GET /bbp/v1/events/drain?after=<cursor>`): SSE
/// (`GET /bbp/v1/events`) is the primary binding in the design,
/// but drain needs no stream machinery and exercises the same
/// envelope; the cursor is the last delivered `event_id`.
pub struct BridgeClient {
    bridge_id: String,
    base_url: String,
    token: Option<String>,
    manifest: ChannelManifest,
    http: reqwest::Client,
}

impl BridgeClient {
    pub fn new(
        bridge_id: impl Into<String>,
        base_url: impl Into<String>,
        token: Option<String>,
        manifest: ChannelManifest,
    ) -> Self {
        let base_url = base_url.into();
        Self {
            bridge_id: bridge_id.into(),
            base_url: base_url.trim_end_matches('/').to_string(),
            token,
            manifest,
            http: reqwest::Client::new(),
        }
    }

    pub fn bridge_id(&self) -> &str {
        &self.bridge_id
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    /// Attach the per-boot bridge token (§9.2/§9.3) when one is set.
    fn with_token(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.token {
            Some(token) => req.header("X-Bridge-Token", token),
            None => req,
        }
    }

    /// `GET /bbp/v1/hello` (§3.7) — also the supervisor-to-come's
    /// health/liveness probe, hence an inherent method beside the
    /// trait surface. Hello carries no account PII by construction.
    pub async fn hello(&self) -> Result<HelloResponse, ChannelError> {
        let resp = self
            .with_token(self.http.get(self.url("/bbp/v1/hello")))
            .send()
            .await
            .map_err(|e| ChannelError::upstream(format!("bridge hello failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(ChannelError::upstream(format!(
                "bridge hello returned HTTP {}",
                resp.status().as_u16()
            )));
        }
        resp.json::<HelloResponse>()
            .await
            .map_err(|e| ChannelError::upstream(format!("bridge hello parse failed: {e}")))
    }
}

#[async_trait]
impl ChannelAdapter for BridgeClient {
    fn manifest(&self) -> &ChannelManifest {
        &self.manifest
    }

    /// A bridge's process/login lifecycle belongs to the bridge +
    /// supervisor; `connect` here is the authed liveness probe
    /// (`account.status`) that proves the bridge answers actions.
    async fn connect(&self, _account_id: &str) -> Result<(), ChannelError> {
        let resp = self.act(None, ChannelAction::AccountStatus).await;
        match resp.status {
            ActionStatus::Ok => Ok(()),
            _ => Err(ChannelError::upstream(
                resp.data
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("bridge account.status failed")
                    .to_string(),
            )),
        }
    }

    /// `account.logout` over the wire. A bridge that does not
    /// implement logout (`unsupported`) has nothing to tear down —
    /// that is a successful disconnect for this skeleton.
    async fn disconnect(&self, _account_id: &str) -> Result<(), ChannelError> {
        let resp = self.act(None, ChannelAction::AccountLogout).await;
        match resp.status {
            ActionStatus::Ok | ActionStatus::Unsupported => Ok(()),
            ActionStatus::Failed => Err(ChannelError::upstream(
                resp.data
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("bridge account.logout failed")
                    .to_string(),
            )),
        }
    }

    async fn test(&self, _account_id: &str) -> Result<AccountInfo, ChannelError> {
        let resp = self.act(None, ChannelAction::AccountStatus).await;
        if resp.status != ActionStatus::Ok {
            return Err(ChannelError::upstream(
                resp.data
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("bridge account.status failed")
                    .to_string(),
            ));
        }
        // §3.4: account.status returns {login_state, account: Actor?}.
        let account = resp.data.get("account");
        Ok(AccountInfo {
            platform_user_id: account
                .and_then(|a| a.get("platform_user_id"))
                .and_then(|v| v.as_str())
                .unwrap_or(&self.bridge_id)
                .to_string(),
            display_name: account
                .and_then(|a| a.get("display_name"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
        })
    }

    /// Drain-polling subscription (§3.6 fallback): repeatedly
    /// `GET /bbp/v1/events/drain?after=<cursor>`, push every event
    /// to the sink, advance the cursor to the last `event_id`,
    /// pause ~1 s when the bridge has nothing new. Transport errors
    /// are retried after the same pause (a bridge restarting under
    /// the supervisor must not kill the subscription); the loop
    /// exits when the sink closes.
    async fn subscribe(&self, _account_id: &str, sink: EventSink) -> Result<(), ChannelError> {
        let mut cursor: Option<String> = None;
        loop {
            if sink.is_closed() {
                return Ok(());
            }
            let mut req = self.with_token(self.http.get(self.url("/bbp/v1/events/drain")));
            if let Some(after) = &cursor {
                req = req.query(&[("after", after.as_str())]);
            }
            let events = match req.send().await {
                Ok(resp) if resp.status().is_success() => {
                    resp.json::<Vec<EventEnvelope>>().await.ok()
                }
                _ => None,
            };
            match events {
                Some(events) => {
                    if events.is_empty() {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                    for ev in events {
                        cursor = Some(ev.event_id.clone());
                        if sink.push(ev).await.is_err() {
                            return Ok(());
                        }
                    }
                }
                None => {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }

    /// `POST /bbp/v1/actions` (§3.4/§3.5/§3.6). The response is
    /// trusted ONLY when its `echo` matches the `action_id` minted
    /// here (UUID via the codebase's `uuid` dependency, as the
    /// design's §3.5 prescribes): a mismatch, a non-success HTTP
    /// status, or an unparseable body all become a `failed`
    /// response in the 1xxxx transport band instead of the body.
    async fn act(
        &self,
        address: Option<ChannelAddress>,
        action: ChannelAction,
    ) -> ActionResponse {
        let action_id = uuid::Uuid::new_v4().to_string();
        let mut request = ActionRequest::new(action_id.clone(), action);
        if let Some(address) = address {
            request = request.with_address(address);
        }
        let resp = self
            .with_token(self.http.post(self.url("/bbp/v1/actions")))
            .json(&request)
            .send()
            .await;
        let resp = match resp {
            Ok(r) => r,
            Err(e) => {
                return ActionResponse::failed(
                    action_id,
                    1001,
                    format!("bridge action transport failed: {e}"),
                )
            }
        };
        if !resp.status().is_success() {
            return ActionResponse::failed(
                action_id,
                1001,
                format!(
                    "bridge action returned HTTP {}",
                    resp.status().as_u16()
                ),
            );
        }
        let parsed = resp.json::<ActionResponse>().await;
        match parsed {
            Ok(body) if body.echo == action_id => body,
            Ok(_) => ActionResponse::failed(
                action_id,
                1002,
                "bridge response echo does not match the sent action_id",
            ),
            Err(e) => ActionResponse::failed(
                action_id,
                1001,
                format!("bridge action response parse failed: {e}"),
            ),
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
    use crate::server::channels::model::{LoginState, MessageSegment};

    /// Seed `<base>/channels/telegram.json` the way a legacy
    /// `connect` would have written it.
    fn seed_telegram_token(base: &std::path::Path) {
        let dir = base.join("channels");
        std::fs::create_dir_all(&dir).expect("channels dir");
        std::fs::write(
            dir.join("telegram.json"),
            r#"{"token":"123456:TESTTOKEN","bot_username":"testbot","connected_at":"2026-10-21T00:00:00"}"#,
        )
        .expect("write telegram.json");
    }

    fn telegram_adapter(base: &std::path::Path, api_base: &str) -> TelegramAdapter {
        TelegramAdapter::new(base.to_path_buf(), api_base.to_string())
    }

    // -- AdapterRegistry ------------------------------------------------

    #[test]
    fn registry_register_and_lookup() {
        let dir = tempfile::tempdir().expect("tempdir");
        let registry = AdapterRegistry::new();
        assert!(registry.adapter("telegram").is_none());
        assert!(registry.capabilities("telegram").is_none());
        assert!(registry.manifest("telegram").is_none());

        registry.register_adapter(
            "telegram",
            Arc::new(telegram_adapter(dir.path(), "http://127.0.0.1:1")),
        );
        let caps = registry
            .capabilities("telegram")
            .expect("telegram capabilities");
        assert_eq!(caps.max_text_len, Some(4096));
        assert_eq!(
            caps,
            builtin_capabilities("telegram").expect("builtin table")
        );
        let manifest = registry.manifest("telegram").expect("telegram manifest");
        assert_eq!(manifest.id, "telegram");
        assert_eq!(manifest.kind, ManifestKind::Builtin);
        assert_eq!(registry.ids(), vec!["telegram".to_string()]);

        // Unknown id → None everywhere.
        assert!(registry.adapter("no-such-channel").is_none());
        assert!(registry.capabilities("no-such-channel").is_none());
        assert!(registry.manifest("no-such-channel").is_none());
    }

    #[test]
    fn registry_unregister_removes_handle() {
        let registry = AdapterRegistry::new();
        registry.register_bridge(
            "zalo-personal",
            Arc::new(bridge_client("http://127.0.0.1:1")),
        );
        assert!(registry.adapter("zalo-personal").is_some());
        assert!(registry.unregister("zalo-personal"));
        assert!(registry.adapter("zalo-personal").is_none());
        // Second removal and unknown ids are honest no-ops.
        assert!(!registry.unregister("zalo-personal"));
        assert!(!registry.unregister("no-such-channel"));
    }

    // -- TelegramAdapter against the channels mock server ----------------

    #[tokio::test]
    async fn telegram_test_returns_mock_identity() {
        let (base, _handle) = mock_server(
            200,
            r#"{"ok":true,"result":{"id":1,"first_name":"T","username":"testbot"}}"#,
        )
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        seed_telegram_token(dir.path());
        let adapter = telegram_adapter(dir.path(), &base);
        let info = adapter.test("default").await.expect("test");
        assert_eq!(info.platform_user_id, "1");
        assert_eq!(info.display_name.as_deref(), Some("@testbot"));
    }

    #[tokio::test]
    async fn telegram_act_send_returns_mock_message_id() {
        let (base, handle) = mock_server(
            200,
            r#"{"ok":true,"result":{"message_id":99}}"#,
        )
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        seed_telegram_token(dir.path());
        let adapter = telegram_adapter(dir.path(), &base);
        let resp = adapter
            .act(
                Some(ChannelAddress::new(
                    "telegram",
                    "default",
                    "4242",
                    ConversationKind::Direct,
                )),
                ChannelAction::MessageSend {
                    content: MessageContent::text("hello"),
                },
            )
            .await;
        assert_eq!(resp.status, ActionStatus::Ok);
        assert_eq!(resp.data["message_id"], "99");
        let reqs = handle.await.expect("server task");
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].contains("sendMessage"), "req: {}", reqs[0]);
        assert!(reqs[0].contains(r#""text":"hello""#), "req: {}", reqs[0]);
    }

    #[tokio::test]
    async fn telegram_act_typing_is_unsupported_4001() {
        let dir = tempfile::tempdir().expect("tempdir");
        seed_telegram_token(dir.path());
        // No mock server at all: typing must be answered locally.
        let adapter = telegram_adapter(dir.path(), "http://127.0.0.1:1");
        let resp = adapter
            .act(
                Some(ChannelAddress::new(
                    "telegram",
                    "default",
                    "4242",
                    ConversationKind::Direct,
                )),
                ChannelAction::TypingStart,
            )
            .await;
        assert_eq!(resp.status, ActionStatus::Unsupported);
        assert_eq!(resp.retcode, 4001);
    }

    #[tokio::test]
    async fn telegram_subscribe_delivers_mock_update() {
        let (base, _handle) = mock_server_n(
            200,
            r#"{"ok":true,"result":[{"update_id":77,"message":{"message_id":1,"from":{"id":2,"first_name":"B"},"chat":{"id":5},"date":1,"text":"ping"}}]}"#,
            8,
        )
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        seed_telegram_token(dir.path());
        let adapter = telegram_adapter(dir.path(), &base);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<EventEnvelope>(16);
        let subscribe = tokio::spawn(async move {
            adapter.subscribe("default", EventSink::new(tx)).await
        });
        let envelope = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("envelope arrives in time")
            .expect("envelope present");
        assert_eq!(envelope.kind, EventKind::MessageCreated);
        assert_eq!(envelope.event_id, "telegram:77");
        assert_eq!(envelope.channel_id, "telegram");
        let message = envelope.message.expect("message payload");
        assert_eq!(message.content.plain_text(), "ping");
        assert_eq!(message.address.conversation_id, "5");
        assert_eq!(message.address.conversation_kind, ConversationKind::Direct);
        // Dropping the sink ends the subscription cleanly.
        drop(rx);
        let result = tokio::time::timeout(Duration::from_secs(10), subscribe)
            .await
            .expect("subscribe ends in time")
            .expect("subscribe task");
        assert!(result.is_ok(), "subscribe result: {result:?}");
    }

    // -- BridgeClient against a test HTTP server --------------------------

    fn bridge_manifest(id: &str) -> ChannelManifest {
        ChannelManifest {
            manifest_version: 1,
            id: id.to_string(),
            display_name: "Test Bridge".to_string(),
            kind: ManifestKind::Bridge,
            version: "0.1.0".to_string(),
            protocol_versions: vec![1],
            world: ChannelWorld::Personal,
            unofficial: true,
            runtime: ManifestRuntime {
                kind: "test".to_string(),
                asset: None,
                entry: None,
            },
            transport: ManifestTransport {
                transport_type: "http".to_string(),
                bind: Some("127.0.0.1".to_string()),
                default_port: None,
            },
            state_dir: "test_bridge".to_string(),
            config_schema: json!({ "type": "object", "properties": {} }),
            secrets: Vec::new(),
            capabilities: builtin_capabilities("telegram").expect("caps"),
            login_flows: Vec::new(),
            actions: ["message.send", "account.status", "account.logout"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            events: ["message.created"].iter().map(|s| s.to_string()).collect(),
            pacing: None,
        }
    }

    /// Minimal BBP bridge served by a std thread: hello, actions
    /// (echoing the observed action_id verbatim — or a WRONG one
    /// when `wrong_echo`), and a one-envelope drain. Records every
    /// action_id it observes.
    fn start_bridge_server(
        wrong_echo: bool,
    ) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind bridge");
        let addr = listener.local_addr().expect("bridge addr");
        let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = observed.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut sock) = stream else { continue };
                let seen = seen.clone();
                std::thread::spawn(move || {
                    let mut req: Vec<u8> = Vec::new();
                    let mut buf = vec![0u8; 8192];
                    let header_end = loop {
                        match sock.read(&mut buf) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => {
                                req.extend_from_slice(&buf[..n]);
                                if let Some(pos) =
                                    req.windows(4).position(|w| w == b"\r\n\r\n")
                                {
                                    break pos + 4;
                                }
                            }
                        }
                    };
                    let headers = String::from_utf8_lossy(&req[..header_end]).into_owned();
                    let content_len = headers
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    while req.len() < header_end + content_len {
                        match sock.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => req.extend_from_slice(&buf[..n]),
                        }
                    }
                    let text = String::from_utf8_lossy(&req).into_owned();
                    let request_line = text.lines().next().unwrap_or("").to_string();
                    let body: String = if request_line.starts_with("GET /bbp/v1/hello") {
                        json!({
                            "bridge_id": "test-bridge",
                            "bridge_version": "0.1.0",
                            "protocol_versions": [1],
                            "instance_id": "inst-1",
                            "manifest_version": 1,
                            "login_state": "connected",
                            "capabilities_hash": "abc123",
                        })
                        .to_string()
                    } else if request_line.starts_with("POST /bbp/v1/actions") {
                        let payload = text
                            .split("\r\n\r\n")
                            .nth(1)
                            .unwrap_or("")
                            .to_string();
                        let parsed: serde_json::Value =
                            serde_json::from_str(&payload).unwrap_or(json!({}));
                        let action_id =
                            parsed["action_id"].as_str().unwrap_or("").to_string();
                        seen.lock().expect("observed lock").push(action_id.clone());
                        let data = if parsed["action"] == "account.status" {
                            json!({
                                "login_state": "connected",
                                "account": {
                                    "platform_user_id": "u-42",
                                    "display_name": "Bridge Bot",
                                },
                            })
                        } else {
                            json!({ "message_id": "m-99" })
                        };
                        json!({
                            "status": "ok",
                            "retcode": 0,
                            "data": data,
                            "echo": if wrong_echo { "wrong-echo" } else { &action_id },
                        })
                        .to_string()
                    } else if request_line.starts_with("GET /bbp/v1/events/drain") {
                        json!([{
                            "protocol": "bbp",
                            "version": 1,
                            "type": "event",
                            "event_id": "ev-1",
                            "ts": "2026-10-27T15:04:05Z",
                            "channel_id": "test-bridge",
                            "account_id": "default",
                            "kind": "message.created",
                        }])
                        .to_string()
                    } else {
                        "{}".to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes());
                });
            }
        });
        (format!("http://{addr}"), observed)
    }

    fn bridge_client(base: &str) -> BridgeClient {
        BridgeClient::new(
            "test-bridge",
            base,
            Some("test-token".to_string()),
            bridge_manifest("test-bridge"),
        )
    }

    #[tokio::test]
    async fn bridge_hello_parses() {
        let (base, _observed) = start_bridge_server(false);
        let client = bridge_client(&base);
        let hello = client.hello().await.expect("hello");
        assert_eq!(hello.bridge_id, "test-bridge");
        assert_eq!(hello.bridge_version, "0.1.0");
        assert_eq!(hello.protocol_versions, vec![1]);
        assert_eq!(hello.login_state, LoginState::Connected);
        assert_eq!(hello.capabilities_hash, "abc123");
    }

    #[tokio::test]
    async fn bridge_act_send_ok_and_echo_matches_observed() {
        let (base, observed) = start_bridge_server(false);
        let client = bridge_client(&base);
        let resp = client
            .act(
                Some(ChannelAddress::new(
                    "test-bridge",
                    "default",
                    "conv-1",
                    ConversationKind::Direct,
                )),
                ChannelAction::MessageSend {
                    content: MessageContent(vec![MessageSegment::Text {
                        text: "hi".to_string(),
                    }]),
                },
            )
            .await;
        assert_eq!(resp.status, ActionStatus::Ok);
        assert_eq!(resp.data["message_id"], "m-99");
        // The action_id the SERVER observed is the one echoed back.
        let observed = observed.lock().expect("observed lock").clone();
        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0], resp.echo);
        assert!(!resp.echo.is_empty());
    }

    #[tokio::test]
    async fn bridge_act_wrong_echo_is_failed() {
        let (base, _observed) = start_bridge_server(true);
        let client = bridge_client(&base);
        let resp = client
            .act(
                None,
                ChannelAction::MessageSend {
                    content: MessageContent::text("hi"),
                },
            )
            .await;
        assert_eq!(resp.status, ActionStatus::Failed);
        // Transport band (1xxxx): the body was not trusted.
        assert!((1000..2000).contains(&resp.retcode), "retcode: {}", resp.retcode);
    }

    #[tokio::test]
    async fn bridge_test_uses_account_status() {
        let (base, _observed) = start_bridge_server(false);
        let client = bridge_client(&base);
        let info = client.test("default").await.expect("test");
        assert_eq!(info.platform_user_id, "u-42");
        assert_eq!(info.display_name.as_deref(), Some("Bridge Bot"));
    }

    #[tokio::test]
    async fn bridge_subscribe_drain_delivers_envelope() {
        let (base, _observed) = start_bridge_server(false);
        let client = Arc::new(bridge_client(&base));
        let (tx, mut rx) = tokio::sync::mpsc::channel::<EventEnvelope>(16);
        let client2 = client.clone();
        let subscribe = tokio::spawn(async move {
            client2.subscribe("default", EventSink::new(tx)).await
        });
        let envelope = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("envelope arrives in time")
            .expect("envelope present");
        assert_eq!(envelope.event_id, "ev-1");
        assert_eq!(envelope.kind, EventKind::MessageCreated);
        assert_eq!(envelope.channel_id, "test-bridge");
        drop(rx);
        subscribe.abort();
    }
}
