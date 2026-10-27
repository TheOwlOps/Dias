//! Bridge supervision in boom-core (design: `bridge-protocol-design.md`
//! §9, §10.2 step 2; Amendment A — additive only).
//!
//! [`ZaloSupervisor`] owns the lifecycle seam for the first BBP bridge
//! channel, `zalo-personal`:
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
        adapter::{BridgeClient, ChannelHandle},
        load_stored_channel_from,
        model::ChannelManifest,
    },
    state::{boom_home_dir, AppState},
};

/// The channel id this supervisor manages (the only BBP bridge in P1).
pub const ZALO_CHANNEL_ID: &str = "zalo-personal";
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
/// dev `node channels/zalo-node/server.js`.
pub(crate) fn resolve_bridge_program(boom_home: &Path) -> Option<BridgeProgram> {
    let exe_name = if cfg!(target_os = "windows") {
        "zalo-node-bridge.exe"
    } else {
        "zalo-node-bridge"
    };
    // 1. Bundled, next to the current executable.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join(exe_name);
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
    if let Some(script) = find_dev_script() {
        if let Some(node) = find_node() {
            return Some(BridgeProgram::DevScript { node, script });
        }
    }
    None
}

/// Locate `channels/zalo-node/server.js` the way the Tauri launcher
/// does (walk up from the executable), extended with a cwd walk
/// mirroring `default_skills_dir`'s candidate order.
fn find_dev_script() -> Option<PathBuf> {
    const REL: &str = "channels/zalo-node/server.js";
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
            let candidate = dir.join(REL);
            if candidate.is_file() {
                return Some(candidate);
            }
            if !dir.pop() {
                break;
            }
        }
        // Manual installs: the script tree next to the executable.
        let candidate = start.join("zalo-node/server.js");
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

/// The Zalo bridge supervisor: one instance per process, ticking
/// every [`TICK_SECS`] seconds from [`ZaloSupervisor::spawn`].
pub struct ZaloSupervisor {
    state: AppState,
    boom_home: PathBuf,
    /// Bridge port: `BOOM_ZALO_BRIDGE_PORT` or the manifest default,
    /// exactly like the bridge and the Tauri launcher resolve it.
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
}

impl ZaloSupervisor {
    /// Start the supervisor as a detached tokio task ticking every
    /// 10 s. Called ONLY from the real serve paths (beside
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
        let port = std::env::var("BOOM_ZALO_BRIDGE_PORT")
            .ok()
            .and_then(|s| s.trim().parse::<u16>().ok())
            .unwrap_or(17890);
        Self::new_with_port(state, boom_home, port)
    }

    pub(crate) fn new_with_port(state: AppState, boom_home: PathBuf, port: u16) -> Self {
        Self {
            state,
            boom_home,
            port,
            manifest: ChannelManifest::builtin_zalo_personal(),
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
        self.reap_child();

        // 1. Health of the live registration.
        if let Some(handle) = self.state.channel_adapters.adapter(ZALO_CHANNEL_ID) {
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
                        self.state.channel_adapters.unregister(ZALO_CHANNEL_ID);
                        self.state.api_log(format!(
                            "bridge supervisor: {ZALO_CHANNEL_ID} bridge failed \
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

        // 3. Pre-BBP legacy bridge: status-only, never registered.
        if self.legacy_bridge_present().await {
            if !self.legacy_logged {
                self.state.api_log(format!(
                    "bridge supervisor: legacy (pre-BBP) {ZALO_CHANNEL_ID} bridge detected \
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
        if !stored_channel_config_exists(&self.boom_home, ZALO_CHANNEL_ID) {
            // The owner never configured this channel: stay quiet.
            return;
        }
        let Some(program) = resolve_bridge_program(&self.boom_home) else {
            if !self.spawn_unavailable_logged {
                self.state.api_log(format!(
                    "bridge supervisor: {ZALO_CHANNEL_ID} is configured but no bridge \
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
                    "bridge supervisor: {ZALO_CHANNEL_ID} bridge restarted {MAX_RESTARTS} \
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
            ZALO_CHANNEL_ID,
            self.base_url(endpoint.port),
            token,
            self.manifest.clone(),
        ));
        let hello = tokio::time::timeout(HELLO_TIMEOUT, client.hello()).await;
        match hello {
            Ok(Ok(hello)) if hello.instance_id == endpoint.instance_id => {
                self.state
                    .channel_adapters
                    .register_bridge(ZALO_CHANNEL_ID, client);
                self.adopted_instance = Some(endpoint.instance_id.clone());
                self.failures = 0;
                self.backoff_idx = 0;
                self.state.api_log(format!(
                    "bridge supervisor: adopted {ZALO_CHANNEL_ID} bridge at 127.0.0.1:{} \
                     (instance {})",
                    endpoint.port, endpoint.instance_id
                ));
                true
            }
            Ok(Ok(hello)) => {
                // A different bridge instance owns the port than the
                // file claims (stale file / squatter): do not adopt,
                // and say so once per claimed instance.
                if self.mismatch_logged_for.as_deref() != Some(endpoint.instance_id.as_str()) {
                    self.state.api_log(format!(
                        "bridge supervisor: not adopting {ZALO_CHANNEL_ID} bridge at \
                         127.0.0.1:{} — hello instance {} does not match endpoint file \
                         instance {}",
                        endpoint.port, hello.instance_id, endpoint.instance_id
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

    /// True when a pre-BBP legacy bridge answers `/status` on the
    /// manifest port with the instance id recorded in
    /// `$BOOM_HOME/.zalo_bridge_id`. reqwest sends a port-inclusive
    /// Host header, satisfying the bridge's Host guard (§9.2 step
    /// zero: the guard itself is not weakened).
    async fn legacy_bridge_present(&self) -> bool {
        let Ok(raw) = std::fs::read_to_string(self.boom_home.join(".zalo_bridge_id")) else {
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
            "BOOM_ZALO_BRIDGE_PORT",
        ] {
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
                    "bridge supervisor: failed to spawn {ZALO_CHANNEL_ID} bridge \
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
            Some(stdout) => capture_token(stdout).await,
            None => None,
        };
        let Some(token) = token else {
            self.state.api_log(format!(
                "bridge supervisor: {ZALO_CHANNEL_ID} bridge printed no token line \
                 within {}s — killing it and backing off",
                TOKEN_LINE_TIMEOUT.as_secs()
            ));
            self.kill_child().await;
            self.schedule_backoff();
            return;
        };
        self.child_token = Some(token.clone());

        let client = Arc::new(BridgeClient::new(
            ZALO_CHANNEL_ID,
            self.base_url(self.port),
            Some(token),
            self.manifest.clone(),
        ));
        if poll_hello(&client, SPAWN_HELLO_TIMEOUT).await {
            self.state
                .channel_adapters
                .register_bridge(ZALO_CHANNEL_ID, client);
            self.failures = 0;
            self.backoff_idx = 0;
            self.next_spawn_after = None;
            self.state.api_log(format!(
                "bridge supervisor: spawned {ZALO_CHANNEL_ID} bridge ({}) on \
                 127.0.0.1:{} and registered it",
                program.describe(),
                self.port
            ));
        } else {
            self.state.api_log(format!(
                "bridge supervisor: spawned {ZALO_CHANNEL_ID} bridge did not answer \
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

/// Read stdout lines until the bridge's per-boot token line
/// (`BOOM_ZALO_BRIDGE_TOKEN=<hex>` — the legacy name the Zalo bridge
/// keeps per §10.1; the generalized `BOOM_BRIDGE_TOKEN=` is accepted
/// too). On success the remaining stdout is drained by a background
/// task so a chatty bridge can never block on a full pipe.
async fn capture_token(stdout: tokio::process::ChildStdout) -> Option<String> {
    let mut lines = BufReader::new(stdout).lines();
    let captured = tokio::time::timeout(TOKEN_LINE_TIMEOUT, async {
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => {
                    let token = line
                        .strip_prefix("BOOM_ZALO_BRIDGE_TOKEN=")
                        .or_else(|| line.strip_prefix("BOOM_BRIDGE_TOKEN="))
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
/// spawned bridge needs a moment to bind + boot).
async fn poll_hello(client: &BridgeClient, budget: Duration) -> bool {
    let deadline = Instant::now() + budget;
    loop {
        if matches!(
            tokio::time::timeout(HELLO_TIMEOUT, client.hello()).await,
            Ok(Ok(_))
        ) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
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
}
