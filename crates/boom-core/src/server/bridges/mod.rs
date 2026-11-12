//! Bridge supervision in boom-core (design: `bridge-protocol-design.md`
//! §9, §10.2 step 2; Amendment A — additive only).
//!
//! P2 generalization: the spawn/adopt/health/restart machinery is
//! driven by a per-bridge [`BridgeSpec`] derived from the channel's
//! [`ChannelManifest`] (see [`bridge_specs`]). Two specs are
//! registered: `zalo-personal` (the P1 original — its runtime
//! behavior is unchanged) and `whatsapp-personal` (which adds the
//! risk-acknowledgement gate: its handle is registered only while
//! the stored channel carries a bot binding AND
//! `risk_acknowledged: true`, and the acknowledgement is conveyed
//! to the bridge as `account.ack_risk` once per bridge instance).
//!
//! P5 addition: a THIRD spec, `facebook-personal`, is supervised
//! DISCOVERY-ONLY (see [`supervised_specs`]). Its bridge process is
//! owned by the MCP manager (it is the MCP stdio server, gaining a
//! BBP listener in-process per design §10.3), so the supervisor
//! never spawns, kills or restarts it — it only adopts it through
//! its endpoint file, and only while its hello reports a connected
//! login (no appState ⇒ no handle, no events, no log spam). The
//! spawn-capable pair above is behaviorally unchanged.
//! [`BridgeSupervisor`] owns the lifecycle seam for one BBP bridge
//! channel (P1's `ZaloSupervisor`, kept as a type alias):
//!
//! - **Health**: while a `Bridge` handle for `zalo-personal` is
//!   registered in registry v2, each tick probes `BridgeClient::hello`
//!   (2 s timeout). Three consecutive failures unregister the handle
//!   (logged once, at the transition) so the runner stops ingesting
//!   from a dead bridge; the send path then falls back to legacy,
//!   exactly like any unregistered id.
//! - **Adoption**: an externally spawned BBP bridge (e.g. the one the
//!   Tauri launcher starts, whose supervision stays untouched —
//!   Amendment A) announces itself through
//!   `$BOOM_HOME/zalo_personal/bbp-endpoint.json` (§9.2 mechanism 2:
//!   `{port, instance_id, token}`, 0600, written by the bridge at
//!   boot). The supervisor registers it ONLY when the live hello's
//!   `instance_id` matches the file's. A pre-BBP legacy bridge (only
//!   `$BOOM_HOME/.zalo_bridge_id` + `/status`) is recognized and
//!   logged once as status-only — it has no BBP surface and is never
//!   registered. Adopted bridges are NEVER killed or restarted.
//! - **Spawn**: only when nothing is registered, adoption is
//!   impossible (no endpoint file, no legacy listener), a stored
//!   channel config for `zalo-personal` exists, and a bridge program
//!   resolves in the Tauri launcher's order. Our own child is reaped
//!   when it exits and respawned under the §9.4 backoff (5 → 15 →
//!   30 → 60 s, max 5 restarts per rolling 10 min, then parked).
//!
//! Deferred from §9.4 (deliberately, P1 scope): SSE heartbeat
//! staleness tracking (health here is the hello poll + child liveness
//! only — the runner's drain subscription is the event path, and a
//! stalled-but-hello-answering bridge is a P2 concern), and surfacing
//! health states through `GET /api/channels` (the UI keeps reading
//! the legacy status surface in P1).
//!
//! All state transitions are logged through `state.api_log` exactly
//! once per transition — never per tick.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::server::{
    channels::{
        adapter::{BridgeClient, ChannelAdapter, ChannelHandle},
        load_stored_channel_from, risk_acknowledged_from, stored_channel_file_exists_from,
        model::{ActionStatus, ChannelAction, ChannelManifest, LoginState},
    },
    state::{boom_home_dir, AppState},
};

/// The Zalo bridge channel id (the only BBP bridge in P1).
pub const ZALO_CHANNEL_ID: &str = "zalo-personal";
/// The WhatsApp bridge channel id (added in P2).
pub const WHATSAPP_CHANNEL_ID: &str = "whatsapp-personal";
/// The Facebook Personal bridge channel id (added in P5,
/// discovery-only: the process is owned by the MCP manager).
pub const FACEBOOK_CHANNEL_ID: &str = "facebook-personal";
/// Supervisor tick cadence (§9.4: hello poll every 10 s).
const TICK_SECS: u64 = 10;
/// Per-probe hello timeout.
const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
/// Consecutive hello failures before a registration is dropped.
const HEALTH_FAILURE_LIMIT: u32 = 3;
/// §9.4 restart backoff ladder (seconds), capped at the last value.
const BACKOFF_SECS: &[u64] = &[5, 15, 30, 60];
/// §9.4: max restarts per rolling window before the bridge parks.
const MAX_RESTARTS: usize = 5;
/// §9.4: the rolling restart window (10 min).
const RESTART_WINDOW: Duration = Duration::from_secs(600);
/// How long to wait for the spawned bridge's stdout token line.
const TOKEN_LINE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long to poll hello after a spawn before giving up.
const SPAWN_HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// The per-bridge supervision spec (P2): everything the shared
/// spawn/adopt/health/restart machinery needs to know about one
/// bridge channel, derived from its [`ChannelManifest`] plus the
/// spawn-resolution facts the manifest does not carry (dev-script
/// path, token stdout line names, legacy instance file).
#[derive(Debug, Clone)]
pub struct BridgeSpec {
    /// Registry channel id, e.g. `zalo-personal`.
    pub channel_id: &'static str,
    /// The channel's builtin manifest (state_dir, default port,
    /// binary asset name all read from it).
    pub manifest: ChannelManifest,
    /// Dev-checkout script, relative to the repo root.
    pub dev_script_rel: &'static str,
    /// Stdout line prefixes that carry the per-boot token.
    pub token_prefixes: &'static [&'static str],
    /// Env var that overrides the bridge port, when the bridge
    /// honors one.
    pub port_env: Option<&'static str>,
    /// Extra env keys (beyond BOOM_HOME/PATH/proxies) passed to a
    /// spawned child.
    pub spawn_env_keys: &'static [&'static str],
    /// Legacy (pre-BBP) instance-id file under `$BOOM_HOME`, for
    /// status-only adoption of a pre-BBP bridge. `None` = the
    /// channel has no legacy surface; adoption is endpoint-file
    /// only.
    pub legacy_instance_file: Option<&'static str>,
    /// Whether registration is gated on the stored channel's risk
    /// acknowledgement (+ bot binding) and the ack must be conveyed
    /// to the bridge (`account.ack_risk`) once per instance.
    pub requires_risk_ack: bool,
    /// Spawn gating: `true` = spawn only when a token-bearing
    /// stored config exists (P1 Zalo semantics, via
    /// [`stored_channel_config_exists`]); `false` = any stored
    /// config entry (even pre-credential, e.g. the file the
    /// risk-ack route creates) counts.
    pub spawn_needs_token_config: bool,
    /// P5: `true` = the bridge process is spawned and owned
    /// EXTERNALLY (Facebook Personal: the MCP manager owns the
    /// stdio process that also hosts the BBP listener, §10.3). The
    /// supervisor DISCOVERS such a bridge through its endpoint
    /// file only: it never spawns, kills or restarts it, and it
    /// registers the handle only while the bridge's hello reports
    /// `login_state: connected` (no appState ⇒ no handle). `false`
    /// for the core-spawned pair (Zalo/WhatsApp), whose behavior is
    /// unchanged.
    pub externally_spawned: bool,
}

impl BridgeSpec {
    fn default_port(&self) -> u16 {
        self.manifest.transport.default_port.unwrap_or(0)
    }
    fn binary_name(&self) -> String {
        let asset = self
            .manifest
            .runtime
            .asset
            .clone()
            .unwrap_or_else(|| self.channel_id.to_string());
        if cfg!(target_os = "windows") {
            format!("{asset}.exe")
        } else {
            asset
        }
    }
}

/// The Zalo Personal spec — P1 behavior, byte-identical: legacy
/// token line name (the generalized one accepted too), the
/// `$BOOM_HOME/.zalo_bridge_id` legacy adoption incl. the pre-BBP
/// status-only path, port 17890, token-config spawn gate.
pub fn zalo_spec() -> BridgeSpec {
    BridgeSpec {
        channel_id: ZALO_CHANNEL_ID,
        manifest: ChannelManifest::builtin_zalo_personal(),
        dev_script_rel: "channels/zalo-node/server.js",
        token_prefixes: &["BOOM_ZALO_BRIDGE_TOKEN=", "BOOM_BRIDGE_TOKEN="],
        port_env: Some("BOOM_ZALO_BRIDGE_PORT"),
        spawn_env_keys: &["BOOM_ZALO_BRIDGE_PORT"],
        legacy_instance_file: Some(".zalo_bridge_id"),
        requires_risk_ack: false,
        spawn_needs_token_config: true,
        externally_spawned: false,
    }
}

/// The WhatsApp Personal spec (P2): generalized token line only,
/// adoption via `$BOOM_HOME/whatsapp_personal/bbp-endpoint.json`
/// ONLY (no legacy surface), port 17891, risk-ack gated
/// registration.
pub fn whatsapp_spec() -> BridgeSpec {
    BridgeSpec {
        channel_id: WHATSAPP_CHANNEL_ID,
        manifest: ChannelManifest::builtin_whatsapp_personal(),
        dev_script_rel: "channels/whatsapp-node/server.js",
        token_prefixes: &["BOOM_BRIDGE_TOKEN="],
        port_env: Some("BOOM_WHATSAPP_BRIDGE_PORT"),
        spawn_env_keys: &["BOOM_WHATSAPP_BRIDGE_PORT"],
        legacy_instance_file: None,
        requires_risk_ack: true,
        spawn_needs_token_config: false,
        externally_spawned: false,
    }
}

/// The Facebook Personal spec (P5): DISCOVERY-ONLY. The bridge
/// process is the MCP stdio server (owned by the MCP manager /
/// desktop, spawned from `mcp.json`); its BBP listener binds an
/// ephemeral port and announces itself ONLY through
/// `$BOOM_HOME/facebook_personal/bbp-endpoint.json` (§10.3) — so
/// there is no port env, no token stdout line (stdout is the MCP
/// protocol), no legacy surface and no risk-ack gate. Adoption is
/// the Zalo shape (endpoint file + hello instance match + token)
/// plus one FB-specific condition: hello must report a connected
/// login (see [`BridgeSpec::externally_spawned`]).
pub fn facebook_spec() -> BridgeSpec {
    BridgeSpec {
        channel_id: FACEBOOK_CHANNEL_ID,
        manifest: ChannelManifest::builtin_facebook_personal(),
        dev_script_rel: "channels/facebook-personal/dist/server.js",
        token_prefixes: &[],
        port_env: None,
        spawn_env_keys: &[],
        legacy_instance_file: None,
        requires_risk_ack: false,
        spawn_needs_token_config: false,
        externally_spawned: true,
    }
}

/// Every CORE-SPAWNED bridge spec, in supervision order (the P1/P2
/// pair; their spawn/adopt/health/restart behavior is unchanged).
pub fn bridge_specs() -> Vec<BridgeSpec> {
    vec![zalo_spec(), whatsapp_spec()]
}

/// Every SUPERVISED bridge spec, in supervision order: the
/// core-spawned pair plus the discovery-only Facebook Personal
/// spec (P5). This is the registry [`spawn_supervisors`] runs.
pub fn supervised_specs() -> Vec<BridgeSpec> {
    let mut specs = bridge_specs();
    specs.push(facebook_spec());
    specs
}

/// Start one supervisor task per supervised bridge spec (P2/P5).
/// Called ONLY from the real serve paths, beside
/// `channel_runner::spawn`.
pub fn spawn_supervisors(state: AppState) -> Vec<tokio::task::JoinHandle<()>> {
    supervised_specs()
        .into_iter()
        .map(|spec| {
            let state = state.clone();
            let boom_home = boom_home_dir();
            tokio::spawn(async move {
                let mut supervisor = BridgeSupervisor::new_for_spec(spec, state, boom_home);
                loop {
                    supervisor.tick().await;
                    tokio::time::sleep(Duration::from_secs(TICK_SECS)).await;
                }
            })
        })
        .collect()
}

/// `$BOOM_HOME/zalo_personal/bbp-endpoint.json` (§9.2 mechanism 2),
/// written by the bridge at boot (0600, atomic). The token is the
/// bridge's per-boot secret — it is handed to `BridgeClient` only,
/// never logged.
#[derive(Debug, Deserialize)]
struct EndpointFile {
    port: u16,
    instance_id: String,
    #[serde(default)]
    token: Option<String>,
}

/// A resolved bridge program, in the Tauri launcher's order.
#[derive(Debug, Clone, PartialEq, Eq)]
enum BridgeProgram {
    /// Standalone SEA binary (sibling of the current exe, or the
    /// provisioned `$BOOM_HOME/bin/` copy).
    Binary(PathBuf),
    /// Dev checkout: `node channels/zalo-node/server.js`.
    DevScript { node: String, script: PathBuf },
}

impl BridgeProgram {
    fn describe(&self) -> String {
        match self {
            BridgeProgram::Binary(path) => path.display().to_string(),
            BridgeProgram::DevScript { node, script } => {
                format!("{node} {}", script.display())
            }
        }
    }
}

/// Whether a stored channel config exists for `id`, resolved EXACTLY
/// the way `FileChannelRegistry::load_channel` resolves it — same
/// helper, same paths (`channels/<id>.json`, legacy `channels.json`
/// fallback), same non-empty-token requirement. The supervisor may
/// only spawn a bridge the owner has actually configured.
pub(crate) fn stored_channel_config_exists(boom_home: &Path, id: &str) -> bool {
    load_stored_channel_from(boom_home, id).is_some()
}

/// Resolve the bridge program in the Tauri launcher's order
/// (`boom-desktop/src-tauri/src/lib.rs` `spawn_zalo_bridge`):
/// bundled sibling of the current exe → `$BOOM_HOME/bin/` copy →
/// dev `node <spec.dev_script_rel>`.
pub(crate) fn resolve_bridge_program_for(
    boom_home: &Path,
    spec: &BridgeSpec,
) -> Option<BridgeProgram> {
    let exe_name = spec.binary_name();
    // 1. Bundled, next to the current executable.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join(&exe_name);
            if candidate.is_file() {
                return Some(BridgeProgram::Binary(candidate));
            }
        }
    }
    // 2. Provisioned copy under $BOOM_HOME/bin/.
    let candidate = boom_home.join("bin").join(exe_name);
    if candidate.is_file() {
        return Some(BridgeProgram::Binary(candidate));
    }
    // 3. Dev script (repo checkouts / platforms without a binary).
    if let Some(script) = find_dev_script(spec) {
        if let Some(node) = find_node() {
            return Some(BridgeProgram::DevScript { node, script });
        }
    }
    None
}

/// The Zalo resolution (P1 signature, kept for existing callers).
pub(crate) fn resolve_bridge_program(boom_home: &Path) -> Option<BridgeProgram> {
    resolve_bridge_program_for(boom_home, &zalo_spec())
}

/// Locate the spec's dev script the way the Tauri launcher does
/// (walk up from the executable), extended with a cwd walk
/// mirroring `default_skills_dir`'s candidate order.
fn find_dev_script(spec: &BridgeSpec) -> Option<PathBuf> {
    let rel = spec.dev_script_rel;
    // Manual installs: the script tree next to the executable
    // (`<spec.dev_script_rel>` minus its `channels/` prefix).
    let fallback_rel = rel.strip_prefix("channels/").unwrap_or(rel);
    let mut starts: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            starts.push(dir.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        starts.push(cwd);
    }
    for start in &starts {
        let mut dir = start.clone();
        for _ in 0..8 {
            let candidate = dir.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
            if !dir.pop() {
                break;
            }
        }
        // Manual installs: the script tree next to the executable.
        let candidate = start.join(fallback_rel);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// `node` on PATH (mirrors the launcher's `find_node` probe).
fn find_node() -> Option<String> {
    let ok = std::process::Command::new("node")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    ok.then(|| "node".to_string())
}

/// P1's name for the supervisor, kept as an alias: in P1 the
/// supervisor managed only `zalo-personal`; P2 generalized it to
/// [`BridgeSupervisor`] driven by a [`BridgeSpec`].
pub type ZaloSupervisor = BridgeSupervisor;

/// The bridge supervisor: one instance per spec per process,
/// ticking every [`TICK_SECS`] seconds (see [`spawn_supervisors`];
/// [`BridgeSupervisor::spawn`] keeps the P1 Zalo-only entry point).
pub struct BridgeSupervisor {
    state: AppState,
    boom_home: PathBuf,
    /// The per-bridge spec driving this instance (P2).
    spec: BridgeSpec,
    /// Bridge port: the spec's port env var or the manifest
    /// default, exactly like the bridge and the Tauri launcher
    /// resolve it.
    port: u16,
    manifest: ChannelManifest,
    http: reqwest::Client,
    /// Our own spawned child (never an adopted bridge).
    child: Option<tokio::process::Child>,
    /// Per-boot token captured from our child's stdout.
    child_token: Option<String>,
    /// Instance id of the currently adopted bridge, when the live
    /// registration came from the endpoint file.
    adopted_instance: Option<String>,
    /// Whether we have ever spawned a child (restart accounting:
    /// the first spawn is not a restart).
    had_child_once: bool,
    /// Consecutive hello failures against the live registration.
    failures: u32,
    /// Position on the §9.4 backoff ladder.
    backoff_idx: usize,
    /// Do not attempt a spawn before this instant.
    next_spawn_after: Option<Instant>,
    /// Restart timestamps inside the rolling window.
    restart_times: VecDeque<Instant>,
    /// Parked after too many restarts (§9.4): no more spawns, one
    /// error log (already emitted when parking happened).
    parked: bool,
    /// One-shot log guards (never log per tick).
    legacy_logged: bool,
    mismatch_logged_for: Option<String>,
    spawn_unavailable_logged: bool,
    /// Instance id the risk acknowledgement was conveyed to
    /// (risk-ack specs only): `account.ack_risk` is sent ONCE per
    /// bridge instance — a new instance id re-sends, the same one
    /// never does.
    ack_sent_for_instance: Option<String>,
    /// Our spawned child answered hello but registration was gated
    /// (risk-ack specs): retry registration on later ticks instead
    /// of spawning a second bridge.
    deferred_registration: bool,
    /// One-shot guard for the registration-gate log line, keyed by
    /// the bridge instance it was logged for.
    gate_logged_for: Option<String>,
}

impl BridgeSupervisor {
    /// Start the ZALO supervisor as a detached tokio task ticking
    /// every 10 s (P1 entry point). The serve paths use
    /// [`spawn_supervisors`], which starts one task per spec.
    /// Called ONLY from the real serve paths (beside
    /// `channel_runner::spawn`) — never from `AppState` construction,
    /// so tests and embedders get no background supervision.
    pub fn spawn(state: AppState) -> tokio::task::JoinHandle<()> {
        let boom_home = boom_home_dir();
        tokio::spawn(async move {
            let mut supervisor = Self::new(state, boom_home);
            loop {
                supervisor.tick().await;
                tokio::time::sleep(Duration::from_secs(TICK_SECS)).await;
            }
        })
    }

    pub(crate) fn new(state: AppState, boom_home: PathBuf) -> Self {
        Self::new_for_spec(zalo_spec(), state, boom_home)
    }

    pub(crate) fn new_with_port(state: AppState, boom_home: PathBuf, port: u16) -> Self {
        Self::new_for_spec_with_port(zalo_spec(), state, boom_home, port)
    }

    pub(crate) fn new_for_spec(spec: BridgeSpec, state: AppState, boom_home: PathBuf) -> Self {
        let port = spec
            .port_env
            .and_then(|key| std::env::var(key).ok())
            .and_then(|s| s.trim().parse::<u16>().ok())
            .unwrap_or_else(|| spec.default_port());
        Self::new_for_spec_with_port(spec, state, boom_home, port)
    }

    pub(crate) fn new_for_spec_with_port(
        spec: BridgeSpec,
        state: AppState,
        boom_home: PathBuf,
        port: u16,
    ) -> Self {
        let manifest = spec.manifest.clone();
        Self {
            state,
            boom_home,
            spec,
            port,
            manifest,
            http: reqwest::Client::new(),
            child: None,
            child_token: None,
            adopted_instance: None,
            had_child_once: false,
            failures: 0,
            backoff_idx: 0,
            next_spawn_after: None,
            restart_times: VecDeque::new(),
            parked: false,
            legacy_logged: false,
            mismatch_logged_for: None,
            spawn_unavailable_logged: false,
            ack_sent_for_instance: None,
            deferred_registration: false,
            gate_logged_for: None,
        }
    }

    fn channel_id(&self) -> &'static str {
        self.spec.channel_id
    }

    /// The registration gate (risk-ack specs only; always open for
    /// Zalo — its P1 rule is unchanged): the stored channel must
    /// carry a bot binding (`bot_id` + `auto_reply`, resolved
    /// exactly like the runner resolves it) AND an in-effect risk
    /// acknowledgement.
    fn registration_gate_open(&self) -> bool {
        if !self.spec.requires_risk_ack {
            return true;
        }
        risk_acknowledged_from(&self.boom_home, self.spec.channel_id)
            && self
                .state
                .channels
                .auto_reply_binding(self.spec.channel_id)
                .is_some()
    }

    /// Why the registration gate is closed (for the one-shot log).
    fn gate_block_reason(&self) -> &'static str {
        if !risk_acknowledged_from(&self.boom_home, self.spec.channel_id) {
            "risk_ack_required"
        } else {
            "bot binding required (bot_id + auto_reply)"
        }
    }

    fn log_gate_block_once(&mut self, instance_id: &str) {
        if self.gate_logged_for.as_deref() == Some(instance_id) {
            return;
        }
        self.gate_logged_for = Some(instance_id.to_string());
        self.state.api_log(format!(
            "bridge supervisor: {} bridge (instance {instance_id}) is up but NOT \
             registered — {}",
            self.spec.channel_id,
            self.gate_block_reason()
        ));
    }

    /// Register a hello-verified bridge client in registry v2 and,
    /// for risk-ack specs, convey the stored risk acknowledgement
    /// to this bridge instance (`account.ack_risk`, once per
    /// instance id).
    async fn register_bridge(&mut self, client: Arc<BridgeClient>, instance_id: &str) {
        self.state
            .channel_adapters
            .register_bridge(self.spec.channel_id, client.clone());
        self.failures = 0;
        self.backoff_idx = 0;
        if self.spec.requires_risk_ack {
            self.convey_risk_ack(&client, instance_id).await;
        }
    }

    /// Send `account.ack_risk {acknowledged: true}` to one bridge
    /// instance, at most once per instance id. A failed send is
    /// logged and NOT marked sent (a later registration of the same
    /// instance may retry); a successful one is never repeated for
    /// that instance.
    async fn convey_risk_ack(&mut self, client: &Arc<BridgeClient>, instance_id: &str) {
        if self.ack_sent_for_instance.as_deref() == Some(instance_id) {
            return;
        }
        if !risk_acknowledged_from(&self.boom_home, self.spec.channel_id) {
            return;
        }
        let response = client
            .act(None, ChannelAction::AccountAckRisk { acknowledged: true })
            .await;
        if response.status == ActionStatus::Ok {
            self.ack_sent_for_instance = Some(instance_id.to_string());
            self.state.api_log(format!(
                "bridge supervisor: conveyed risk acknowledgement to {} bridge \
                 (instance {instance_id})",
                self.spec.channel_id
            ));
        } else {
            self.state.api_log(format!(
                "bridge supervisor: {} bridge (instance {instance_id}) did not accept \
                 account.ack_risk (status {:?}, retcode {}) — will retry on next \
                 registration",
                self.spec.channel_id, response.status, response.retcode
            ));
        }
    }

    fn endpoint_path(&self) -> PathBuf {
        self.boom_home
            .join(&self.manifest.state_dir)
            .join("bbp-endpoint.json")
    }

    fn read_endpoint_file(&self) -> Option<EndpointFile> {
        let raw = std::fs::read_to_string(self.endpoint_path()).ok()?;
        serde_json::from_str(&raw).ok()
    }

    fn base_url(&self, port: u16) -> String {
        format!("http://127.0.0.1:{port}")
    }

    /// Reap our own child if it has exited. An exit schedules the
    /// §9.4 respawn backoff (the spawn gates in `tick` consume it);
    /// adopted bridges are never touched here — we hold no handle
    /// to them at all.
    fn reap_child(&mut self) {
        let exited = match &mut self.child {
            Some(child) => match child.try_wait() {
                Ok(Some(_status)) => true,
                Ok(None) => false,
                Err(_) => true,
            },
            None => false,
        };
        if exited {
            self.child = None;
            self.child_token = None;
            self.schedule_backoff();
        }
    }

    fn schedule_backoff(&mut self) {
        let secs = BACKOFF_SECS[self.backoff_idx.min(BACKOFF_SECS.len() - 1)];
        self.backoff_idx = (self.backoff_idx + 1).min(BACKOFF_SECS.len() - 1);
        self.next_spawn_after = Some(Instant::now() + Duration::from_secs(secs));
    }

    /// One supervision pass. Quiet by default: an idle tick (nothing
    /// registered, nothing on disk) does and logs nothing.
    pub async fn tick(&mut self) {
        let channel_id = self.spec.channel_id;
        self.reap_child();

        // 0. Deferred registration (risk-ack specs): our spawned
        // child answered hello but the gate was closed at spawn
        // time; retry now that the owner may have acked/bound.
        if self.deferred_registration && self.child.is_some() {
            if self.try_register_spawned_child().await {
                return;
            }
        }

        // 1. Health of the live registration.
        if let Some(handle) = self.state.channel_adapters.adapter(channel_id) {
            if let ChannelHandle::Bridge(client) = handle {
                let healthy = matches!(
                    tokio::time::timeout(HELLO_TIMEOUT, client.hello()).await,
                    Ok(Ok(_))
                );
                if healthy {
                    self.failures = 0;
                } else {
                    self.failures += 1;
                    if self.failures >= HEALTH_FAILURE_LIMIT {
                        self.state.channel_adapters.unregister(channel_id);
                        self.state.api_log(format!(
                            "bridge supervisor: {channel_id} bridge failed \
                             {HEALTH_FAILURE_LIMIT} consecutive health checks — unregistered"
                        ));
                        self.failures = 0;
                        self.adopted_instance = None;
                        // If the dead bridge was our child and it has
                        // exited, `reap_child` has already scheduled
                        // the respawn backoff; a still-running but
                        // unresponsive child is left alone this tick
                        // and the spawn gates refuse a second spawn
                        // while it lives.
                    }
                }
            }
            // Registered (ours or not): nothing else to do this tick.
            return;
        }

        // 2. Adoption of an externally spawned BBP bridge.
        if self.try_adopt().await {
            return;
        }
        // An endpoint file exists but adoption failed (bridge still
        // booting, or an instance mismatch): an external owner holds
        // this state dir — never spawn over it.
        if self.endpoint_path().is_file() {
            return;
        }

        // 2b. Externally-spawned bridges (P5, facebook-personal):
        // the process is owned by the MCP manager — the supervisor
        // never spawns one, and with no endpoint file there is
        // nothing to discover. Quiet no-op (no stored config, no
        // appState and a stopped MCP server all land here silently).
        // Core-spawned specs never take this branch.
        if self.spec.externally_spawned {
            return;
        }

        // 3. Pre-BBP legacy bridge: status-only, never registered.
        // Only specs with a legacy surface (Zalo) take this path;
        // WhatsApp adoption is endpoint-file only.
        if self.spec.legacy_instance_file.is_some() && self.legacy_bridge_present().await {
            if !self.legacy_logged {
                self.state.api_log(format!(
                    "bridge supervisor: legacy (pre-BBP) {channel_id} bridge detected \
                     on port {} — status-only, not registered (no BBP surface)",
                    self.port
                ));
                self.legacy_logged = true;
            }
            return;
        }

        // 4. Spawn gates (§9.2/§9.4).
        if self.parked {
            return;
        }
        if self.child.is_some() {
            // Our child is alive but unregistered (still coming up
            // or unresponsive): never run two bridges.
            return;
        }
        if let Some(until) = self.next_spawn_after {
            if Instant::now() < until {
                return;
            }
        }
        let configured = if self.spec.spawn_needs_token_config {
            stored_channel_config_exists(&self.boom_home, channel_id)
        } else {
            stored_channel_file_exists_from(&self.boom_home, channel_id)
        };
        if !configured {
            // The owner never configured this channel: stay quiet.
            return;
        }
        let Some(program) = resolve_bridge_program_for(&self.boom_home, &self.spec) else {
            if !self.spawn_unavailable_logged {
                self.state.api_log(format!(
                    "bridge supervisor: {channel_id} is configured but no bridge \
                     binary or dev script could be resolved — not spawning"
                ));
                self.spawn_unavailable_logged = true;
            }
            return;
        };
        self.spawn_unavailable_logged = false;
        // Restart accounting (§9.4): only respawns count.
        if self.had_child_once {
            let now = Instant::now();
            while let Some(front) = self.restart_times.front() {
                if now.duration_since(*front) > RESTART_WINDOW {
                    self.restart_times.pop_front();
                } else {
                    break;
                }
            }
            if self.restart_times.len() >= MAX_RESTARTS {
                self.parked = true;
                self.state.api_log(format!(
                    "bridge supervisor: {channel_id} bridge restarted {MAX_RESTARTS} \
                     times in 10 minutes — parked in error, no further restarts"
                ));
                return;
            }
        }
        self.attempt_spawn(program).await;
    }

    /// Try to adopt the bridge described by the endpoint file.
    /// Registers ONLY when the live hello's `instance_id` matches
    /// the file's (§9.2). Returns true when a registration happened.
    async fn try_adopt(&mut self) -> bool {
        let Some(endpoint) = self.read_endpoint_file() else {
            return false;
        };
        let token = endpoint.token.clone().filter(|t| !t.trim().is_empty());
        let client = Arc::new(BridgeClient::new(
            self.spec.channel_id,
            self.base_url(endpoint.port),
            token,
            self.manifest.clone(),
        ));
        let hello = tokio::time::timeout(HELLO_TIMEOUT, client.hello()).await;
        match hello {
            Ok(Ok(hello)) if hello.instance_id == endpoint.instance_id => {
                if self.spec.externally_spawned && hello.login_state != LoginState::Connected {
                    // P5 (facebook-personal): the bridge process is
                    // up but has no live session (no appState, or
                    // still logging in) — no handle, no events, and
                    // quiet: a later tick adopts it once the hello
                    // reports `connected`. Core-spawned specs keep
                    // their P1/P2 rule (register on hello match).
                    return false;
                }
                if !self.registration_gate_open() {
                    // Risk-ack specs: a hello-verified bridge is
                    // still NOT registered until the owner has acked
                    // the risk and bound a bot. The external owner
                    // holds this state dir — never spawn over it.
                    self.log_gate_block_once(&endpoint.instance_id);
                    return true;
                }
                let instance_id = endpoint.instance_id.clone();
                self.register_bridge(client, &instance_id).await;
                self.adopted_instance = Some(instance_id.clone());
                self.state.api_log(format!(
                    "bridge supervisor: adopted {} bridge at 127.0.0.1:{} \
                     (instance {})",
                    self.spec.channel_id, endpoint.port, instance_id
                ));
                true
            }
            Ok(Ok(hello)) => {
                // A different bridge instance owns the port than the
                // file claims (stale file / squatter): do not adopt,
                // and say so once per claimed instance.
                if self.mismatch_logged_for.as_deref() != Some(endpoint.instance_id.as_str()) {
                    self.state.api_log(format!(
                        "bridge supervisor: not adopting {} bridge at \
                         127.0.0.1:{} — hello instance {} does not match endpoint file \
                         instance {}",
                        self.spec.channel_id, endpoint.port, hello.instance_id,
                        endpoint.instance_id
                    ));
                    self.mismatch_logged_for = Some(endpoint.instance_id.clone());
                }
                false
            }
            // Not answering (yet): quiet — the owner may still be
            // booting it; the next tick retries.
            _ => false,
        }
    }

    /// Register our spawned child after a deferred gate (risk-ack
    /// specs): re-probe hello with the child's captured token; on
    /// success and an open gate, register + convey the ack. Returns
    /// true when a registration happened.
    async fn try_register_spawned_child(&mut self) -> bool {
        let Some(token) = self.child_token.clone() else {
            return false;
        };
        let client = Arc::new(BridgeClient::new(
            self.spec.channel_id,
            self.base_url(self.port),
            Some(token),
            self.manifest.clone(),
        ));
        let hello = tokio::time::timeout(HELLO_TIMEOUT, client.hello()).await;
        let Ok(Ok(hello)) = hello else {
            return false;
        };
        if !self.registration_gate_open() {
            self.log_gate_block_once(&hello.instance_id);
            return false;
        }
        let instance_id = hello.instance_id.clone();
        self.register_bridge(client, &instance_id).await;
        self.deferred_registration = false;
        self.next_spawn_after = None;
        self.state.api_log(format!(
            "bridge supervisor: registered spawned {} bridge (instance {instance_id}) \
             after the registration gate opened",
            self.spec.channel_id
        ));
        true
    }

    /// True when a pre-BBP legacy bridge answers `/status` on the
    /// manifest port with the instance id recorded in the spec's
    /// legacy instance file (`$BOOM_HOME/.zalo_bridge_id` for
    /// Zalo). reqwest sends a port-inclusive
    /// Host header, satisfying the bridge's Host guard (§9.2 step
    /// zero: the guard itself is not weakened).
    async fn legacy_bridge_present(&self) -> bool {
        let Some(name) = self.spec.legacy_instance_file else {
            return false;
        };
        let Ok(raw) = std::fs::read_to_string(self.boom_home.join(name)) else {
            return false;
        };
        let expected = raw.trim();
        if expected.is_empty() {
            return false;
        }
        let url = format!("{}/status", self.base_url(self.port));
        let resp = tokio::time::timeout(HELLO_TIMEOUT, self.http.get(url).send()).await;
        let Ok(Ok(resp)) = resp else { return false };
        if !resp.status().is_success() {
            return false;
        }
        let body: serde_json::Value = match resp.json().await {
            Ok(v) => v,
            Err(_) => return false,
        };
        body.get("instance_id").and_then(|v| v.as_str()) == Some(expected)
    }

    /// Spawn the bridge, capture its per-boot token from stdout,
    /// wait for hello, and register it. Any failure kills our child
    /// and schedules the §9.4 backoff.
    async fn attempt_spawn(&mut self, program: BridgeProgram) {
        let channel_id = self.spec.channel_id;
        let is_restart = self.had_child_once;
        // The bridge keeps its session state under
        // $BOOM_HOME/<state_dir>/ (0700-class dir, files 0600 — the
        // bridge enforces modes); make sure the dir exists.
        let _ = std::fs::create_dir_all(self.boom_home.join(&self.manifest.state_dir));

        let mut cmd = match &program {
            BridgeProgram::Binary(path) => tokio::process::Command::new(path),
            BridgeProgram::DevScript { node, script } => {
                let mut cmd = tokio::process::Command::new(node);
                cmd.arg(script);
                cmd
            }
        };
        // Scrubbed, explicit env (§9.2) instead of inherit-everything:
        // BOOM_HOME + PATH + proxy variables when present, plus the
        // bridge's own port override when the owner set one.
        cmd.env_clear();
        cmd.env("BOOM_HOME", &self.boom_home);
        if let Ok(path) = std::env::var("PATH") {
            cmd.env("PATH", path);
        }
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "http_proxy",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
            "NO_PROXY",
            "no_proxy",
        ]
        .into_iter()
        .chain(self.spec.spawn_env_keys.iter().copied())
        {
            if let Ok(value) = std::env::var(key) {
                cmd.env(key, value);
            }
        }
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        crate::tools::hide_console_window(&mut cmd);

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                self.state.api_log(format!(
                    "bridge supervisor: failed to spawn {channel_id} bridge \
                     ({}): {e}",
                    program.describe()
                ));
                self.schedule_backoff();
                return;
            }
        };
        self.had_child_once = true;
        if is_restart {
            self.restart_times.push_back(Instant::now());
        }
        let stdout = child.stdout.take();
        self.child = Some(child);

        let token = match stdout {
            Some(stdout) => capture_token(stdout, self.spec.token_prefixes).await,
            None => None,
        };
        let Some(token) = token else {
            self.state.api_log(format!(
                "bridge supervisor: {channel_id} bridge printed no token line \
                 within {}s — killing it and backing off",
                TOKEN_LINE_TIMEOUT.as_secs()
            ));
            self.kill_child().await;
            self.schedule_backoff();
            return;
        };
        self.child_token = Some(token.clone());

        let client = Arc::new(BridgeClient::new(
            channel_id,
            self.base_url(self.port),
            Some(token),
            self.manifest.clone(),
        ));
        if let Some(hello) = poll_hello(&client, SPAWN_HELLO_TIMEOUT).await {
            if !self.registration_gate_open() {
                // Risk-ack specs: the bridge is up (leave it
                // running) but must not be registered yet; later
                // ticks retry via `try_register_spawned_child`.
                self.deferred_registration = true;
                self.log_gate_block_once(&hello.instance_id);
                return;
            }
            let instance_id = hello.instance_id.clone();
            self.register_bridge(client, &instance_id).await;
            self.next_spawn_after = None;
            self.state.api_log(format!(
                "bridge supervisor: spawned {channel_id} bridge ({}) on \
                 127.0.0.1:{} and registered it",
                program.describe(),
                self.port
            ));
        } else {
            self.state.api_log(format!(
                "bridge supervisor: spawned {channel_id} bridge did not answer \
                 hello within {}s — killing it and backing off",
                SPAWN_HELLO_TIMEOUT.as_secs()
            ));
            self.kill_child().await;
            self.schedule_backoff();
        }
    }

    /// Kill and reap OUR child (never an adopted bridge — we hold no
    /// handle to one).
    async fn kill_child(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        self.child_token = None;
    }
}

/// Read stdout lines until one of the spec's per-boot token lines
/// (`BOOM_ZALO_BRIDGE_TOKEN=<hex>` — the legacy name the Zalo bridge
/// keeps per §10.1; the generalized `BOOM_BRIDGE_TOKEN=` is the
/// WhatsApp line, also accepted for Zalo). On success the remaining
/// stdout is drained by a background task so a chatty bridge can
/// never block on a full pipe.
async fn capture_token(
    stdout: tokio::process::ChildStdout,
    prefixes: &[&str],
) -> Option<String> {
    let prefixes: Vec<String> = prefixes.iter().map(|s| s.to_string()).collect();
    let mut lines = BufReader::new(stdout).lines();
    let captured = tokio::time::timeout(TOKEN_LINE_TIMEOUT, async {
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => {
                    let token = prefixes
                        .iter()
                        .find_map(|prefix| line.strip_prefix(prefix.as_str()))
                        .map(|t| t.trim().to_string())
                        .filter(|t| !t.is_empty());
                    if let Some(token) = token {
                        return Some(token);
                    }
                }
                _ => return None,
            }
        }
    })
    .await;
    match captured {
        Ok(Some(token)) => {
            tokio::spawn(async move {
                let mut lines = lines;
                while matches!(lines.next_line().await, Ok(Some(_))) {}
            });
            Some(token)
        }
        _ => None,
    }
}

/// Poll `hello` until it succeeds or the budget runs out (a freshly
/// spawned bridge needs a moment to bind + boot). Returns the hello
/// response (the caller needs its `instance_id` for the risk-ack
/// conveyance), or `None` when the budget ran out.
async fn poll_hello(
    client: &BridgeClient,
    budget: Duration,
) -> Option<crate::server::channels::model::HelloResponse> {
    let deadline = Instant::now() + budget;
    loop {
        if let Ok(Ok(hello)) = tokio::time::timeout(HELLO_TIMEOUT, client.hello()).await {
            return Some(hello);
        }
        if Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::VecDeque,
        io::{Read, Write},
        sync::Mutex,
    };

    use crate::server::{
        channels::{adapter::AdapterRegistry, FileChannelRegistry},
        defaults::{
            EmptyToolRegistry, GithubUpdater, MemoryStorage, NoHarness, StaticProviderRegistry,
        },
        state::TurnLocks,
    };

    fn make_state(boom_home: &Path) -> AppState {
        AppState {
            harness: Arc::new(NoHarness),
            tools: Arc::new(EmptyToolRegistry),
            providers: Arc::new(StaticProviderRegistry::default()),
            storage: Arc::new(MemoryStorage::new()),
            updater: Arc::new(GithubUpdater::new("test")),
            channels: Arc::new(FileChannelRegistry::with_base_dir(boom_home.to_path_buf())),
            channel_adapters: Arc::new(AdapterRegistry::new()),
            version: "test".to_string(),
            start: Instant::now(),
            skills_dir: None,
            log: Arc::new(Mutex::new(VecDeque::new())),
            turn: Arc::new(TurnLocks::new()),
            daemon_wired: false,
            api_port: 18080,
            instance_id: "test-instance".to_string(),
            mcp: boom_mcp::McpManager::new(),
            tickets: Arc::new(crate::server::tickets::TicketStore::in_memory()),
        }
    }

    /// Minimal fake BBP bridge on an ephemeral port (the adapter.rs
    /// test-server pattern): hello with a fixed instance id, a
    /// `/status` carrying the same id (the legacy surface), and an
    /// empty drain. Returns (base_url, port).
    fn start_fake_bridge(instance_id: &str) -> (String, u16) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind fake bridge");
        let addr = listener.local_addr().expect("fake bridge addr");
        let instance_id = instance_id.to_string();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut sock) = stream else { continue };
                let instance_id = instance_id.clone();
                std::thread::spawn(move || {
                    let mut buf = vec![0u8; 8192];
                    let Ok(n) = sock.read(&mut buf) else { return };
                    let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let request_line = text.lines().next().unwrap_or("").to_string();
                    let body = if request_line.starts_with("GET /bbp/v1/hello") {
                        serde_json::json!({
                            "bridge_id": "zalo-personal",
                            "bridge_version": "0.1.0",
                            "protocol_versions": [1],
                            "instance_id": instance_id,
                            "manifest_version": 1,
                            "login_state": "connected",
                            "capabilities_hash": "abc123",
                        })
                        .to_string()
                    } else if request_line.starts_with("GET /status") {
                        serde_json::json!({ "instance_id": instance_id }).to_string()
                    } else if request_line.starts_with("GET /bbp/v1/events/drain") {
                        "[]".to_string()
                    } else {
                        "{}".to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes());
                });
            }
        });
        (format!("http://{addr}"), addr.port())
    }

    fn write_endpoint_file(boom_home: &Path, port: u16, instance_id: &str) {
        let dir = boom_home.join("zalo_personal");
        std::fs::create_dir_all(&dir).expect("state dir");
        std::fs::write(
            dir.join("bbp-endpoint.json"),
            serde_json::json!({
                "port": port,
                "instance_id": instance_id,
                "token": "endpoint-token",
            })
            .to_string(),
        )
        .expect("write endpoint file");
    }

    #[tokio::test]
    async fn tick_adopts_bridge_from_endpoint_file() {
        let (_base, port) = start_fake_bridge("inst-adopt");
        let dir = tempfile::tempdir().expect("tempdir");
        write_endpoint_file(dir.path(), port, "inst-adopt");
        let state = make_state(dir.path());
        let mut supervisor = ZaloSupervisor::new(state.clone(), dir.path().to_path_buf());

        supervisor.tick().await;

        let handle = state
            .channel_adapters
            .adapter(ZALO_CHANNEL_ID)
            .expect("zalo-personal registered after adoption");
        assert!(
            matches!(handle, ChannelHandle::Bridge(_)),
            "adopted handle must be a Bridge"
        );
        assert_eq!(
            supervisor.adopted_instance.as_deref(),
            Some("inst-adopt")
        );
        // A second tick is a health check against the live bridge:
        // still registered, no failure recorded.
        supervisor.tick().await;
        assert!(state.channel_adapters.adapter(ZALO_CHANNEL_ID).is_some());
        assert_eq!(supervisor.failures, 0);
    }

    #[tokio::test]
    async fn tick_does_not_adopt_on_instance_mismatch() {
        let (_base, port) = start_fake_bridge("inst-real");
        let dir = tempfile::tempdir().expect("tempdir");
        // The file claims a different instance than the live bridge.
        write_endpoint_file(dir.path(), port, "inst-stale");
        let state = make_state(dir.path());
        let mut supervisor = ZaloSupervisor::new(state.clone(), dir.path().to_path_buf());

        supervisor.tick().await;

        assert!(state.channel_adapters.adapter(ZALO_CHANNEL_ID).is_none());
        assert!(supervisor.adopted_instance.is_none());
    }

    #[tokio::test]
    async fn tick_is_quiet_when_nothing_on_disk() {
        // No endpoint file, no .zalo_bridge_id, no stored channel
        // config: the tick must be a quiet no-op — in particular no
        // spawn attempt (a spawn would resolve the dev script in this
        // repo checkout and actually launch a bridge).
        let dir = tempfile::tempdir().expect("tempdir");
        let state = make_state(dir.path());
        let mut supervisor = ZaloSupervisor::new(state.clone(), dir.path().to_path_buf());

        supervisor.tick().await;

        assert!(state.channel_adapters.adapter(ZALO_CHANNEL_ID).is_none());
        assert!(supervisor.child.is_none(), "no spawn without a stored config");
        assert!(!supervisor.parked);
    }

    #[tokio::test]
    async fn tick_unregisters_after_three_consecutive_health_failures() {
        // A registered client pointing at a port where nothing
        // listens: every hello fails immediately (connection refused).
        let dead = std::net::TcpListener::bind("127.0.0.1:0").expect("bind probe");
        let dead_port = dead.local_addr().expect("probe addr").port();
        drop(dead);

        let dir = tempfile::tempdir().expect("tempdir");
        let state = make_state(dir.path());
        state.channel_adapters.register_bridge(
            ZALO_CHANNEL_ID,
            Arc::new(BridgeClient::new(
                ZALO_CHANNEL_ID,
                format!("http://127.0.0.1:{dead_port}"),
                Some("tok".to_string()),
                ChannelManifest::builtin_zalo_personal(),
            )),
        );
        let mut supervisor = ZaloSupervisor::new(state.clone(), dir.path().to_path_buf());

        supervisor.tick().await;
        assert!(
            state.channel_adapters.adapter(ZALO_CHANNEL_ID).is_some(),
            "one failure must not unregister"
        );
        supervisor.tick().await;
        assert!(state.channel_adapters.adapter(ZALO_CHANNEL_ID).is_some());
        supervisor.tick().await;
        assert!(
            state.channel_adapters.adapter(ZALO_CHANNEL_ID).is_none(),
            "three consecutive failures must unregister"
        );
    }

    #[tokio::test]
    async fn tick_treats_legacy_bridge_as_status_only() {
        // Pre-BBP bridge: only .zalo_bridge_id + /status, no endpoint
        // file. It must NOT be registered (no BBP surface) and the
        // supervisor must not spawn over its port.
        let (_base, port) = start_fake_bridge("legacy-1");
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join(".zalo_bridge_id"), "legacy-1\n").expect("id file");
        let state = make_state(dir.path());
        let mut supervisor =
            ZaloSupervisor::new_with_port(state.clone(), dir.path().to_path_buf(), port);

        supervisor.tick().await;

        assert!(state.channel_adapters.adapter(ZALO_CHANNEL_ID).is_none());
        assert!(supervisor.legacy_logged, "legacy detection is logged once");
        assert!(supervisor.child.is_none(), "never spawn over a legacy bridge");
    }

    #[test]
    fn builtin_manifest_matches_bridge_json_capabilities() {
        // The bridge ships the SAME declaration as bridge.json (§8);
        // its capabilities object is generated from the same Rust
        // table, so the two must serialize identically.
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../channels/zalo-node/bridge.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("bridge.json must exist at {}: {e}", path.display()));
        let bridge_json: serde_json::Value =
            serde_json::from_str(&raw).expect("bridge.json parses");
        let manifest = ChannelManifest::builtin_zalo_personal();
        assert_eq!(bridge_json["id"], "zalo-personal");
        assert_eq!(
            serde_json::to_value(&manifest.capabilities).expect("caps serialize"),
            bridge_json["capabilities"],
            "builtin_zalo_personal() capabilities must equal bridge.json's"
        );
    }

    #[test]
    fn stored_config_check_mirrors_load_channel() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(!stored_channel_config_exists(dir.path(), ZALO_CHANNEL_ID));
        let channels_dir = dir.path().join("channels");
        std::fs::create_dir_all(&channels_dir).expect("channels dir");
        // A file without a token does not count (load_channel's
        // exact semantics: a non-empty token is required).
        std::fs::write(
            channels_dir.join("zalo-personal.json"),
            r#"{"token":"","auto_reply":true,"bot_id":"bot1"}"#,
        )
        .expect("write config");
        assert!(!stored_channel_config_exists(dir.path(), ZALO_CHANNEL_ID));
        std::fs::write(
            channels_dir.join("zalo-personal.json"),
            r#"{"token":"configured","auto_reply":true,"bot_id":"bot1"}"#,
        )
        .expect("write config");
        assert!(stored_channel_config_exists(dir.path(), ZALO_CHANNEL_ID));
    }

    // -- P2: two-spec generalization + WhatsApp risk-ack gate ---------

    #[test]
    fn bridge_specs_cover_zalo_and_whatsapp() {
        let specs = bridge_specs();
        assert_eq!(specs.len(), 2, "exactly two bridge specs registered");
        let zalo = &specs[0];
        assert_eq!(zalo.channel_id, "zalo-personal");
        assert_eq!(zalo.default_port(), 17890);
        assert_eq!(zalo.manifest.state_dir, "zalo_personal");
        assert_eq!(zalo.dev_script_rel, "channels/zalo-node/server.js");
        assert!(zalo.binary_name().starts_with("zalo-node-bridge"));
        assert_eq!(
            zalo.token_prefixes,
            &["BOOM_ZALO_BRIDGE_TOKEN=", "BOOM_BRIDGE_TOKEN="]
        );
        assert_eq!(zalo.legacy_instance_file, Some(".zalo_bridge_id"));
        assert!(!zalo.requires_risk_ack);
        assert!(zalo.spawn_needs_token_config);

        let whatsapp = &specs[1];
        assert_eq!(whatsapp.channel_id, "whatsapp-personal");
        assert_eq!(whatsapp.default_port(), 17891);
        assert_eq!(whatsapp.manifest.state_dir, "whatsapp_personal");
        assert_eq!(
            whatsapp.dev_script_rel,
            "channels/whatsapp-node/server.js"
        );
        assert!(whatsapp.binary_name().starts_with("whatsapp-node-bridge"));
        assert_eq!(whatsapp.token_prefixes, &["BOOM_BRIDGE_TOKEN="]);
        // WhatsApp adoption is endpoint-file ONLY: no legacy surface.
        assert_eq!(whatsapp.legacy_instance_file, None);
        assert!(whatsapp.requires_risk_ack);
        assert!(!whatsapp.spawn_needs_token_config);
        assert_eq!(
            whatsapp.manifest.id,
            ChannelManifest::builtin_whatsapp_personal().id
        );
    }

    #[test]
    fn builtin_whatsapp_manifest_matches_bridge_json_capabilities() {
        // Same drift guard as Zalo's: the bridge ships the SAME
        // declaration as bridge.json; capabilities must serialize
        // identically to the builtin manifest's.
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../channels/whatsapp-node/bridge.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("bridge.json must exist at {}: {e}", path.display()));
        let bridge_json: serde_json::Value =
            serde_json::from_str(&raw).expect("bridge.json parses");
        let manifest = ChannelManifest::builtin_whatsapp_personal();
        assert_eq!(bridge_json["id"], "whatsapp-personal");
        assert_eq!(
            serde_json::to_value(&manifest.capabilities).expect("caps serialize"),
            bridge_json["capabilities"],
            "builtin_whatsapp_personal() capabilities must equal bridge.json's"
        );
    }

    fn write_endpoint_file_for(
        boom_home: &Path,
        state_dir: &str,
        port: u16,
        instance_id: &str,
    ) {
        let dir = boom_home.join(state_dir);
        std::fs::create_dir_all(&dir).expect("state dir");
        std::fs::write(
            dir.join("bbp-endpoint.json"),
            serde_json::json!({
                "port": port,
                "instance_id": instance_id,
                "token": "endpoint-token",
            })
            .to_string(),
        )
        .expect("write endpoint file");
    }

    fn write_whatsapp_config(boom_home: &Path, risk_acknowledged: bool, binding: bool) {
        let dir = boom_home.join("channels");
        std::fs::create_dir_all(&dir).expect("channels dir");
        let mut value = serde_json::json!({
            "token": "whatsapp-personal-configured",
            "connected_at": "2026-10-28T00:00:00",
        });
        if binding {
            value["bot_id"] = serde_json::json!("bot1");
            value["auto_reply"] = serde_json::json!(true);
        }
        if risk_acknowledged {
            value["risk_acknowledged"] = serde_json::json!(true);
            value["risk_acknowledged_at"] = serde_json::json!("2026-10-28T00:00:00");
        }
        std::fs::write(dir.join("whatsapp-personal.json"), value.to_string())
            .expect("write whatsapp config");
    }

    /// Fake BBP bridge that also records every raw action request
    /// and answers `ok` echoing the observed `action_id`.
    fn start_recording_bridge(
        instance_id: &str,
    ) -> (u16, Arc<Mutex<Vec<String>>>) {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind fake bridge");
        let port = listener.local_addr().expect("fake bridge addr").port();
        let actions = Arc::new(Mutex::new(Vec::new()));
        let recorded = actions.clone();
        let instance_id = instance_id.to_string();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut sock) = stream else { continue };
                let recorded = recorded.clone();
                let instance_id = instance_id.clone();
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
                    let body = if request_line.starts_with("GET /bbp/v1/hello") {
                        serde_json::json!({
                            "bridge_id": "whatsapp-personal",
                            "bridge_version": "0.1.0",
                            "protocol_versions": [1],
                            "instance_id": instance_id,
                            "manifest_version": 1,
                            "login_state": "connected",
                            "capabilities_hash": "abc123",
                        })
                        .to_string()
                    } else if request_line.starts_with("POST /bbp/v1/actions") {
                        recorded
                            .lock()
                            .expect("actions lock")
                            .push(text.clone());
                        let payload = text.split("\r\n\r\n").nth(1).unwrap_or("");
                        let parsed: serde_json::Value =
                            serde_json::from_str(payload).unwrap_or(serde_json::json!({}));
                        let action_id =
                            parsed["action_id"].as_str().unwrap_or("").to_string();
                        serde_json::json!({
                            "status": "ok",
                            "retcode": 0,
                            "data": {},
                            "echo": action_id,
                        })
                        .to_string()
                    } else {
                        "{}".to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes());
                });
            }
        });
        (port, actions)
    }

    #[tokio::test]
    async fn tick_adopts_whatsapp_and_conveys_risk_ack_once() {
        let (port, actions) = start_recording_bridge("wa-1");
        let dir = tempfile::tempdir().expect("tempdir");
        write_endpoint_file_for(dir.path(), "whatsapp_personal", port, "wa-1");
        write_whatsapp_config(dir.path(), true, true);
        let state = make_state(dir.path());
        let mut supervisor = BridgeSupervisor::new_for_spec(
            whatsapp_spec(),
            state.clone(),
            dir.path().to_path_buf(),
        );

        supervisor.tick().await;

        let handle = state
            .channel_adapters
            .adapter(WHATSAPP_CHANNEL_ID)
            .expect("whatsapp-personal registered after gated adoption");
        assert!(matches!(handle, ChannelHandle::Bridge(_)));
        assert_eq!(supervisor.adopted_instance.as_deref(), Some("wa-1"));
        // The ack was conveyed exactly once, as account.ack_risk.
        {
            let recorded = actions.lock().expect("actions lock");
            assert_eq!(recorded.len(), 1, "actions: {recorded:?}");
            assert!(recorded[0].contains("account.ack_risk"), "action: {}", recorded[0]);
            assert!(
                recorded[0].contains("\"acknowledged\":true"),
                "action: {}",
                recorded[0]
            );
        }
        assert_eq!(
            supervisor.ack_sent_for_instance.as_deref(),
            Some("wa-1")
        );
        // A second tick is a health check: no re-registration, no
        // second ack for the same instance.
        supervisor.tick().await;
        assert!(state.channel_adapters.adapter(WHATSAPP_CHANNEL_ID).is_some());
        assert_eq!(actions.lock().expect("actions lock").len(), 1);
        // Per-spec isolation: Zalo was never touched.
        assert!(state.channel_adapters.adapter(ZALO_CHANNEL_ID).is_none());
    }

    #[tokio::test]
    async fn tick_does_not_register_whatsapp_without_risk_ack() {
        let (port, actions) = start_recording_bridge("wa-2");
        let dir = tempfile::tempdir().expect("tempdir");
        write_endpoint_file_for(dir.path(), "whatsapp_personal", port, "wa-2");
        // Binding present, acknowledgement missing.
        write_whatsapp_config(dir.path(), false, true);
        let state = make_state(dir.path());
        let mut supervisor = BridgeSupervisor::new_for_spec(
            whatsapp_spec(),
            state.clone(),
            dir.path().to_path_buf(),
        );

        supervisor.tick().await;

        assert!(state.channel_adapters.adapter(WHATSAPP_CHANNEL_ID).is_none());
        assert!(supervisor.adopted_instance.is_none());
        assert!(supervisor.ack_sent_for_instance.is_none());
        assert_eq!(
            supervisor.gate_logged_for.as_deref(),
            Some("wa-2"),
            "the gate block is logged once per instance"
        );
        assert!(actions.lock().expect("actions lock").is_empty());
    }

    #[tokio::test]
    async fn tick_does_not_register_whatsapp_without_binding() {
        let (port, _actions) = start_recording_bridge("wa-3");
        let dir = tempfile::tempdir().expect("tempdir");
        write_endpoint_file_for(dir.path(), "whatsapp_personal", port, "wa-3");
        // Acknowledgement present, binding missing.
        write_whatsapp_config(dir.path(), true, false);
        let state = make_state(dir.path());
        let mut supervisor = BridgeSupervisor::new_for_spec(
            whatsapp_spec(),
            state.clone(),
            dir.path().to_path_buf(),
        );

        supervisor.tick().await;

        assert!(state.channel_adapters.adapter(WHATSAPP_CHANNEL_ID).is_none());
        assert!(supervisor.ack_sent_for_instance.is_none());
    }

    #[tokio::test]
    async fn tick_does_not_adopt_whatsapp_on_stale_instance() {
        let (port, _actions) = start_recording_bridge("wa-live");
        let dir = tempfile::tempdir().expect("tempdir");
        // The endpoint file claims a stale instance id.
        write_endpoint_file_for(dir.path(), "whatsapp_personal", port, "wa-stale");
        write_whatsapp_config(dir.path(), true, true);
        let state = make_state(dir.path());
        let mut supervisor = BridgeSupervisor::new_for_spec(
            whatsapp_spec(),
            state.clone(),
            dir.path().to_path_buf(),
        );

        supervisor.tick().await;

        assert!(state.channel_adapters.adapter(WHATSAPP_CHANNEL_ID).is_none());
        assert!(supervisor.adopted_instance.is_none());
        assert_eq!(
            supervisor.mismatch_logged_for.as_deref(),
            Some("wa-stale")
        );
    }

    #[tokio::test]
    async fn tick_ignores_whatsapp_legacy_style_file() {
        // WhatsApp has NO legacy surface: a `.whatsapp_bridge_id`
        // file + a /status answer must not register anything (and
        // must not be treated as a legacy bridge either) — adoption
        // is endpoint-file only.
        let (_base, port) = start_fake_bridge("wa-legacy");
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join(".whatsapp_bridge_id"), "wa-legacy\n")
            .expect("id file");
        let state = make_state(dir.path());
        let mut supervisor = BridgeSupervisor::new_for_spec_with_port(
            whatsapp_spec(),
            state.clone(),
            dir.path().to_path_buf(),
            port,
        );

        supervisor.tick().await;

        assert!(state.channel_adapters.adapter(WHATSAPP_CHANNEL_ID).is_none());
        assert!(!supervisor.legacy_logged, "no legacy path for whatsapp");
        assert!(supervisor.child.is_none(), "no stored config, no spawn");
    }

    #[tokio::test]
    async fn supervisors_keep_per_bridge_state_isolated() {
        let (_zbase, zport) = start_fake_bridge("z-iso");
        let (wport, _wactions) = start_recording_bridge("w-iso");
        let dir = tempfile::tempdir().expect("tempdir");
        write_endpoint_file(dir.path(), zport, "z-iso");
        write_endpoint_file_for(dir.path(), "whatsapp_personal", wport, "w-iso");
        write_whatsapp_config(dir.path(), true, true);
        let state = make_state(dir.path());
        let mut zalo_sup = ZaloSupervisor::new(state.clone(), dir.path().to_path_buf());
        let mut whatsapp_sup = BridgeSupervisor::new_for_spec(
            whatsapp_spec(),
            state.clone(),
            dir.path().to_path_buf(),
        );

        zalo_sup.tick().await;
        whatsapp_sup.tick().await;

        assert!(state.channel_adapters.adapter(ZALO_CHANNEL_ID).is_some());
        assert!(state.channel_adapters.adapter(WHATSAPP_CHANNEL_ID).is_some());
        assert_eq!(zalo_sup.adopted_instance.as_deref(), Some("z-iso"));
        assert_eq!(whatsapp_sup.adopted_instance.as_deref(), Some("w-iso"));
        // Health ticks stay per-spec: both still healthy, no failures.
        zalo_sup.tick().await;
        whatsapp_sup.tick().await;
        assert_eq!(zalo_sup.failures, 0);
        assert_eq!(whatsapp_sup.failures, 0);
        assert!(state.channel_adapters.adapter(ZALO_CHANNEL_ID).is_some());
        assert!(state.channel_adapters.adapter(WHATSAPP_CHANNEL_ID).is_some());
    }

    // -- P5: facebook-personal, the discovery-only third bridge ------

    #[test]
    fn supervised_specs_cover_three_bridges_with_facebook_discovery_only() {
        // The spawn-capable registry is unchanged (the P2 test above
        // still pins it at exactly two); supervision adds FB third.
        let specs = supervised_specs();
        assert_eq!(specs.len(), 3, "three supervised bridge specs");
        assert_eq!(specs[0].channel_id, "zalo-personal");
        assert_eq!(specs[1].channel_id, "whatsapp-personal");

        let facebook = &specs[2];
        assert_eq!(facebook.channel_id, FACEBOOK_CHANNEL_ID);
        assert_eq!(facebook.channel_id, "facebook-personal");
        assert_eq!(facebook.manifest.state_dir, "facebook_personal");
        // Ephemeral BBP listener (§10.3): no fixed port at all.
        assert_eq!(facebook.manifest.transport.default_port, None);
        assert_eq!(facebook.default_port(), 0);
        assert_eq!(
            facebook.dev_script_rel,
            "channels/facebook-personal/dist/server.js"
        );
        assert!(facebook
            .binary_name()
            .starts_with("facebook-personal-bridge"));
        // Stdout belongs to the MCP protocol: no token line, no
        // port env, no legacy surface, NO risk-ack gate.
        assert!(facebook.token_prefixes.is_empty());
        assert_eq!(facebook.port_env, None);
        assert_eq!(facebook.legacy_instance_file, None);
        assert!(!facebook.requires_risk_ack);
        // The defining P5 property: externally spawned, discovery
        // only — the core never spawns this bridge.
        assert!(facebook.externally_spawned);
        assert!(!specs[0].externally_spawned);
        assert!(!specs[1].externally_spawned);
        assert_eq!(
            facebook.manifest.id,
            ChannelManifest::builtin_facebook_personal().id
        );
        assert_eq!(
            facebook.manifest.capabilities,
            crate::server::channels::model::builtin_capabilities("facebook-personal")
                .expect("facebook-personal has a builtin capability table")
        );
    }

    #[test]
    fn builtin_facebook_manifest_matches_bridge_json_capabilities() {
        // Same drift guard as Zalo's and WhatsApp's: the bridge
        // ships the SAME declaration as bridge.json; capabilities
        // must serialize identically to the builtin manifest's.
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../channels/facebook-personal/bridge.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("bridge.json must exist at {}: {e}", path.display()));
        let bridge_json: serde_json::Value =
            serde_json::from_str(&raw).expect("bridge.json parses");
        let manifest = ChannelManifest::builtin_facebook_personal();
        assert_eq!(bridge_json["id"], "facebook-personal");
        assert_eq!(
            serde_json::to_value(&manifest.capabilities).expect("caps serialize"),
            bridge_json["capabilities"],
            "builtin_facebook_personal() capabilities must equal bridge.json's"
        );
    }

    /// Minimal fake FB BBP bridge: hello with a fixed instance id
    /// and a configurable login_state, an empty drain. (The FB
    /// bridge's hello carries bridge_id "facebook-personal".)
    fn start_fake_facebook_bridge(instance_id: &str, login_state: &str) -> (String, u16) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind fake bridge");
        let addr = listener.local_addr().expect("fake bridge addr");
        let instance_id = instance_id.to_string();
        let login_state = login_state.to_string();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut sock) = stream else { continue };
                let instance_id = instance_id.clone();
                let login_state = login_state.clone();
                std::thread::spawn(move || {
                    let mut buf = vec![0u8; 8192];
                    let Ok(n) = sock.read(&mut buf) else { return };
                    let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let request_line = text.lines().next().unwrap_or("").to_string();
                    let body = if request_line.starts_with("GET /bbp/v1/hello") {
                        serde_json::json!({
                            "bridge_id": "facebook-personal",
                            "bridge_version": "0.1.0",
                            "protocol_versions": [1],
                            "instance_id": instance_id,
                            "manifest_version": 1,
                            "login_state": login_state,
                            "capabilities_hash": "abc123",
                        })
                        .to_string()
                    } else if request_line.starts_with("GET /bbp/v1/events/drain") {
                        "[]".to_string()
                    } else {
                        "{}".to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes());
                });
            }
        });
        (format!("http://{addr}"), addr.port())
    }

    #[tokio::test]
    async fn tick_adopts_facebook_bridge_from_endpoint_file() {
        let (_base, port) = start_fake_facebook_bridge("fb-1", "connected");
        let dir = tempfile::tempdir().expect("tempdir");
        write_endpoint_file_for(dir.path(), "facebook_personal", port, "fb-1");
        // No stored channel config and NO risk acknowledgement:
        // FB adoption has no gate beyond endpoint + hello + token.
        let state = make_state(dir.path());
        let mut supervisor = BridgeSupervisor::new_for_spec(
            facebook_spec(),
            state.clone(),
            dir.path().to_path_buf(),
        );

        supervisor.tick().await;

        let handle = state
            .channel_adapters
            .adapter(FACEBOOK_CHANNEL_ID)
            .expect("facebook-personal registered after adoption");
        assert!(
            matches!(handle, ChannelHandle::Bridge(_)),
            "adopted handle must be a Bridge"
        );
        assert_eq!(supervisor.adopted_instance.as_deref(), Some("fb-1"));
        // Per-spec isolation: the other two bridges were not touched.
        assert!(state.channel_adapters.adapter(ZALO_CHANNEL_ID).is_none());
        assert!(state.channel_adapters.adapter(WHATSAPP_CHANNEL_ID).is_none());
        // A second tick is a health check: still registered, healthy.
        supervisor.tick().await;
        assert!(state.channel_adapters.adapter(FACEBOOK_CHANNEL_ID).is_some());
        assert_eq!(supervisor.failures, 0);
    }

    #[tokio::test]
    async fn tick_does_not_adopt_facebook_without_connected_login() {
        // Bridge process up (MCP server running) but no appState:
        // hello reports logged_out ⇒ NO handle, no registration —
        // and the tick stays quiet (no spawn, no parking).
        let (_base, port) = start_fake_facebook_bridge("fb-2", "logged_out");
        let dir = tempfile::tempdir().expect("tempdir");
        write_endpoint_file_for(dir.path(), "facebook_personal", port, "fb-2");
        let state = make_state(dir.path());
        let mut supervisor = BridgeSupervisor::new_for_spec(
            facebook_spec(),
            state.clone(),
            dir.path().to_path_buf(),
        );

        supervisor.tick().await;

        assert!(state.channel_adapters.adapter(FACEBOOK_CHANNEL_ID).is_none());
        assert!(supervisor.adopted_instance.is_none());
        assert!(supervisor.child.is_none(), "discovery-only: never spawn");
        assert!(!supervisor.parked);
    }

    #[tokio::test]
    async fn tick_facebook_absent_is_quiet_and_never_spawns() {
        // Bridge not running: no endpoint file. Even WITH a stored
        // facebook-personal config (which for a core-spawned spec
        // would pass the spawn gate), the FB supervisor must do
        // nothing — the MCP manager owns the process.
        let dir = tempfile::tempdir().expect("tempdir");
        let channels_dir = dir.path().join("channels");
        std::fs::create_dir_all(&channels_dir).expect("channels dir");
        std::fs::write(
            channels_dir.join("facebook-personal.json"),
            r#"{"token":"facebook-personal-configured","auto_reply":true,"bot_id":"bot1"}"#,
        )
        .expect("write config");
        let state = make_state(dir.path());
        let mut supervisor = BridgeSupervisor::new_for_spec(
            facebook_spec(),
            state.clone(),
            dir.path().to_path_buf(),
        );

        supervisor.tick().await;

        assert!(state.channel_adapters.adapter(FACEBOOK_CHANNEL_ID).is_none());
        assert!(
            supervisor.child.is_none(),
            "externally-spawned bridge must never be spawned by the core"
        );
        assert!(!supervisor.parked);
    }

    #[tokio::test]
    async fn tick_does_not_adopt_facebook_on_instance_mismatch() {
        let (_base, port) = start_fake_facebook_bridge("fb-live", "connected");
        let dir = tempfile::tempdir().expect("tempdir");
        write_endpoint_file_for(dir.path(), "facebook_personal", port, "fb-stale");
        let state = make_state(dir.path());
        let mut supervisor = BridgeSupervisor::new_for_spec(
            facebook_spec(),
            state.clone(),
            dir.path().to_path_buf(),
        );

        supervisor.tick().await;

        assert!(state.channel_adapters.adapter(FACEBOOK_CHANNEL_ID).is_none());
        assert!(supervisor.adopted_instance.is_none());
        assert_eq!(
            supervisor.mismatch_logged_for.as_deref(),
            Some("fb-stale")
        );
    }
}
