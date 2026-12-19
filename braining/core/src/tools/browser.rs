//! Browser automation tools (`browser_*`): a real headless Chromium
//! driven through a persistent Node sidecar
//! (`tools/browser-sidecar/server.mjs` in the repo; JSON-RPC 2.0 over
//! stdio, one JSON object per line — the pattern proven by the
//! Facebook bridge and the MCP client).
//!
//! Dias's fetch-based web tools cannot execute JS or interact with a
//! page; these tools close that gap. Since Bot Browser v2 the sidecar
//! runs a **per-bot pool**: every bot owns a persistent browser
//! profile on disk (`$DIAS_HOME/bots/<bot_id>/browser/profile/` — a
//! real Chromium user-data-dir driven as a Playwright persistent
//! context), while live Chromium resources — one process per live
//! bot — are rented from the pool and released as bots go idle
//! (hot → warm → cold tiers, LRU eviction under RAM-derived caps).
//! Closing or evicting a bot never loses its logins; the profile on
//! disk restores them on its next open. A derived `storage-state.json`
//! snapshot is still written next to the profile (it feeds the
//! saved-session awareness below and the sidecar's session-cookie
//! restore), but the profile — not the snapshot — is the truth.
//!
//! * `browser_open {url, bot_id?}` — navigate (http/https only), return a snapshot
//!   (the result also carries the [`BROWSER_HONESTY_RULE`] directive as
//!   a `rules` field — see the constant for why)
//! * `browser_snapshot {bot_id?}` — `{title, url, text, elements[]}`; elements
//!   are the visible interactive elements with refs `e1…eN`
//! * `browser_click {ref, bot_id?}` — click a snapshot ref, return a fresh snapshot
//! * `browser_scroll {direction?, amount?, bot_id?}` — scroll the current page
//!   (down/up/top/bottom, optional pixel amount), return a fresh snapshot
//! * `browser_type {ref, text, submit?, bot_id?}` — fill a field (real
//!   `fill`, so React forms see the input events), optionally press Enter;
//!   or `{fields: [{ref, text}…], submit?, bot_id?}` — batch-fill up to
//!   12 fields in one call with per-field results (a `<select>` resolves
//!   its text as an option label/value via `selectOption`)
//! * `browser_close {bot_id?}` — cool that bot fully (its profile and
//!   logins stay on disk; the sidecar stays alive)
//! * `browser_status {}` — the pool's bots, tiers, shards and caps
//! * `browser_request_help {reason, bot_id?}` — flag the bot's browser
//!   as needing the user (login wall, 2FA); the user helps from the
//!   live view (server routes `/api/browser/view*`)
//! * `browser_fill_saved_login {host?, bot_id?}` — fill the current
//!   page's login form from the user's saved-login vault (below);
//!   gated by the approval policy (it spends a stored password)
//!
//! Live view (v2): while a bot's page is being watched, the sidecar
//! streams JPEG frames as unsolicited JSON-RPC *notifications*
//! (`{"method":"frame","params":{bot_id, jpeg_base64, width,
//! height}}`). [`BrowserManager`] routes them onto a broadcast
//! channel — see [`BrowserManager::subscribe_frames`] — and the
//! server layer serves them over `GET /api/browser/view`. Viewer
//! input, control (take/release) and help flow back through the
//! manager's `send_input` / `set_control` / `set_help` wrappers.
//! While the user holds control, the sidecar refuses bot actions
//! with `CONTROL_HELD:` errors.
//!
//! Saved logins: the user stores per-host credentials through the
//! server routes (`/api/browser/logins`); they live in the encrypted
//! secret store under the account `browser_login:<host>` (JSON
//! `{username, password}`), with a password-free index at
//! `$DIAS_HOME/browser-logins.json` for listing. Passwords are never
//! returned by any route, tool result, error or log; the only way
//! out of the vault is `fill_login` into the bot's own page.
//!
//! Action permissions: `$DIAS_HOME/browser-permissions.json` may map
//! `visit` / `submit` / `download` / `fill_login` to `"allow"` or
//! `"deny"` (missing file or key = allow; the file is re-read on
//! every action, so edits apply immediately). This module enforces
//! `visit` (in `browser_open`), `submit` (in `browser_type` with
//! `submit=true`) and `fill_login` (in `browser_fill_saved_login`);
//! `download` is enforced inside the sidecar, which reads the same
//! file. A denial is an error naming the rule and the file to edit.
//!
//! `bot_id` resolution: inside a bot turn, the turn's bot from the
//! `BOT_FACTORY_CONTEXT` task-local ALWAYS wins — an explicit
//! `bot_id` argument that differs from it is refused, because the
//! argument is model-supplied text and must never let one bot drive
//! another bot's logged-in profile. Outside a turn (programmatic /
//! server callers), the explicit argument wins, else `"default"`.
//!
//! Lifecycle (mirroring [`dias_mcp::client::McpManager`]): the sidecar is
//! spawned lazily on first use and kept alive; a dead sidecar is
//! respawned once and the failed call retried once; a second failure
//! surfaces as an error. Spawning problems (no Node, no sidecar
//! script) are configuration errors and are reported immediately with
//! what exactly is missing — they are never retried or papered over.
//!
//! Resolution orders:
//! * node: `$DIAS_HOME/bin/node` (the portable runtime from
//!   [`dias_mcp::node_runtime`]) → `node` on PATH
//! * script: the manager's explicit override (tests) →
//!   `$DIAS_BROWSER_SIDECAR` → next to the current executable
//!   (`<exe-dir>/tools/browser-sidecar/server.mjs`, then
//!   `<exe-dir>/browser-sidecar/server.mjs`) → the repo checkout
//!   (`<crate>/../../tools/browser-sidecar/server.mjs`, dev/tests)
//! * Chromium: resolved inside the sidecar (see its README):
//!   `$DIAS_CHROMIUM_PATH` → Playwright cache (headless-shell builds
//!   preferred) → system Chrome/Chromium
//!
//! Limits: one page per bot, no uploads; persisted state is the
//! bot's full Chromium profile (cookies, localStorage, IndexedDB
//! and service-worker state all persist in its user-data-dir);
//! refs are only valid until the next snapshot or navigation.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine as _;
use futures_util::{stream::unfold, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{broadcast, oneshot, Mutex};

use dias_mcp::node_runtime;

use super::{opt_bool, opt_str, req_str, schema_of, ssrf_check_url, Tool, ToolError};
use crate::connectors::secret_store;
use crate::groups::bot_factory::BOT_FACTORY_CONTEXT;
use crate::server::state::dias_home_dir;

/// One live-view frame streamed by the sidecar while a bot's page is
/// being watched. Mirrors the `frame` notification's params exactly.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserFrame {
    pub bot_id: String,
    pub jpeg_base64: String,
    pub width: u64,
    pub height: u64,
}

/// How long one sidecar call may run. The sidecar's own navigation
/// timeout is 60s; this leaves room for the settle + snapshot after it.
const CALL_TIMEOUT: Duration = Duration::from_secs(90);

/// Q4 (A-GAP-6): the message a 90s sidecar silence becomes for the
/// model — method + correlation id + next step, not a bare "timeout
/// after 90 seconds". Pure so tests can assert on it without
/// waiting out a real 90s timeout.
fn rpc_timeout_message(method: &str, id: u64) -> String {
    format!(
        "browser_{method} timed out after {} seconds (correlation_id=browser-rpc-{id}) — the sidecar did not answer in time; the page may still be loading, or the action may still run on the sidecar after this error. Take a fresh browser_snapshot before retrying, or try a different approach",
        CALL_TIMEOUT.as_secs()
    )
}

// ---------------------------------------------------------------------------
// Sidecar process (one JSON-RPC request in flight at a time)
// ---------------------------------------------------------------------------

/// Why an rpc failed, distinguishing a dead process (worth one respawn
/// + retry) from a JSON-RPC error the sidecar reported (a real answer
/// — never retried).
enum CallError {
    Transport(String),
    Remote(ToolError),
}

/// Pending RPC waiters, keyed by request id. Shared between the
/// caller side ([`Sidecar::rpc`]) and the stdout reader task.
type PendingMap = Arc<std::sync::Mutex<HashMap<u64, oneshot::Sender<Value>>>>;

struct Sidecar {
    /// Behind a std Mutex so liveness can be probed through a shared
    /// `Arc<Sidecar>` while RPCs are in flight (the manager no longer
    /// holds its slot lock across a call — see [`BrowserManager`]).
    child: std::sync::Mutex<tokio::process::Child>,
    stdin: Arc<Mutex<tokio::process::ChildStdin>>,
    pending: PendingMap,
    next_id: AtomicU64,
    /// Owns the process's stdout: dispatches responses to waiters and
    /// `frame` notifications to the manager's broadcast channel — so
    /// frames keep draining even while no RPC is in flight (a user
    /// may watch a bot for minutes between two tool calls). Aborted
    /// when the sidecar struct is dropped (i.e. on respawn, once the
    /// last in-flight call on it has finished).
    reader: tokio::task::JoinHandle<()>,
}

impl Drop for Sidecar {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl Sidecar {
    async fn rpc(&self, method: &str, params: Value) -> Result<Value, CallError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let mut line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .map_err(|e| CallError::Transport(format!("failed to encode request: {e}")))?;
        line.push('\n');
        {
            let mut stdin = self.stdin.lock().await;
            if let Err(e) = stdin.write_all(line.as_bytes()).await {
                self.pending.lock().unwrap().remove(&id);
                return Err(CallError::Transport(format!(
                    "failed to write to sidecar: {e}"
                )));
            }
        }
        let msg = match tokio::time::timeout(CALL_TIMEOUT, rx).await {
            Ok(Ok(msg)) => msg,
            // The reader task drops every waiter when stdout closes.
            Ok(Err(_)) => {
                return Err(CallError::Transport(
                    "sidecar closed stdout unexpectedly".to_string(),
                ))
            }
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                // Q4 (A-GAP-6): the old message was just "timeout
                // after 90 seconds" — no method, no step, no
                // next-step guidance, and the sidecar's code word
                // never survived. Name the method, carry the
                // correlation id (the same id the sidecar's
                // CALL_TIMEOUT and recycle records use, so a timeout
                // digest entry can be joined to them), and tell the
                // model what to do next.
                return Err(CallError::Remote(ToolError::Other(
                    rpc_timeout_message(method, id),
                )));
            }
        };
        if let Some(err) = msg.get("error") {
            let message = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown sidecar error")
                .to_string();
            let code = err
                .get("data")
                .and_then(|d| d.get("code"))
                .and_then(Value::as_str)
                .unwrap_or("");
            // Q4 (A-GAP-6): core used to drop the sidecar's
            // data.code — the model only ever saw the message text,
            // so a timeout that arrived as a bare message lost its
            // code word. Keep the code at the front of the message
            // (the sidecar's own convention) unless the message
            // already leads with it, and carry the correlation id
            // when the sidecar attached one.
            let correlation_id = err
                .get("data")
                .and_then(|d| d.get("correlation_id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let with_code = if !code.is_empty() && !message.starts_with(code) {
                format!("{code}: {message}")
            } else {
                message
            };
            let with_id = if !correlation_id.is_empty() && !with_code.contains(correlation_id) {
                format!("{with_code} (correlation_id={correlation_id})")
            } else {
                with_code
            };
            // CHROMIUM_NOT_FOUND's message already says exactly
            // what was looked for where; other errors get the
            // tool's prefix for context.
            return Err(CallError::Remote(if code == "CHROMIUM_NOT_FOUND" {
                ToolError::Other(format!("browser automation unavailable: {with_id}"))
            } else {
                ToolError::Other(format!("browser: {with_id}"))
            }));
        }
        Ok(msg.get("result").cloned().unwrap_or(Value::Null))
    }

    fn is_alive(&self) -> bool {
        matches!(self.child.lock().unwrap().try_wait(), Ok(None))
    }
}

/// The stdout reader loop: JSON-RPC responses (lines WITH an `id`)
/// go to their waiter; notifications (lines WITHOUT an `id`) named
/// `frame` go to the live-view broadcast channel; anything else
/// (stray logs, unknown notifications) is skipped.
async fn run_stdout_reader(
    stdout: tokio::process::ChildStdout,
    pending: PendingMap,
    frames: broadcast::Sender<BrowserFrame>,
) {
    let mut reader = BufReader::new(stdout);
    let mut buf = String::new();
    loop {
        buf.clear();
        match reader.read_line(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let msg: Value = match serde_json::from_str(&buf) {
            Ok(m) => m,
            Err(_) => continue, // not JSON — stray log line; skip
        };
        if let Some(id) = msg.get("id").and_then(Value::as_u64) {
            if msg.get("result").is_some() || msg.get("error").is_some() {
                if let Some(tx) = pending.lock().unwrap().remove(&id) {
                    let _ = tx.send(msg);
                }
            }
            continue;
        }
        if msg.get("method").and_then(Value::as_str) == Some("frame") {
            if let Some(params) = msg.get("params") {
                if let Ok(frame) = serde_json::from_value::<BrowserFrame>(params.clone()) {
                    // No subscribers is fine — frames for unwatched
                    // bots are dropped here, at the source.
                    let _ = frames.send(frame);
                }
            }
        }
    }
    // Stdout closed: fail every in-flight RPC by dropping its waiter.
    pending.lock().unwrap().clear();
}

// ---------------------------------------------------------------------------
// Resolution: node binary and sidecar script
// ---------------------------------------------------------------------------

/// Bundled portable Node first (`$DIAS_HOME/bin/node`), then PATH.
fn resolve_node() -> Result<PathBuf, ToolError> {
    if let Some(exe) = node_runtime::node_exe_path() {
        return Ok(exe);
    }
    let on_path = std::env::var_os("PATH").map_or(false, |paths| {
        std::env::split_paths(&paths).any(|dir| {
            dir.join("node").is_file() || dir.join("node.exe").is_file()
        })
    });
    if on_path {
        return Ok(PathBuf::from("node"));
    }
    Err(ToolError::Other(
        "browser automation needs Node.js, but no Node runtime was found \
         (not bundled under $DIAS_HOME/bin/node and not on PATH). \
         Install Node.js once — Settings → Tools → MCP → \"Install Node.js\" \
         downloads the portable runtime — then retry."
            .to_string(),
    ))
}

/// Locate `server.mjs`: explicit override (tests) → `$DIAS_BROWSER_SIDECAR`
/// → next to the current executable → the repo checkout (dev/tests).
fn resolve_sidecar_script(override_path: &Option<PathBuf>) -> Result<PathBuf, ToolError> {
    if let Some(p) = override_path {
        if p.is_file() {
            return Ok(p.clone());
        }
        return Err(ToolError::Other(format!(
            "browser sidecar script not found at {} (test override)",
            p.display()
        )));
    }
    if let Ok(env_path) = std::env::var("DIAS_BROWSER_SIDECAR") {
        if !env_path.trim().is_empty() {
            let p = PathBuf::from(&env_path);
            if p.is_file() {
                return Ok(p);
            }
            return Err(ToolError::Other(format!(
                "browser sidecar not found: DIAS_BROWSER_SIDECAR points at {env_path}, \
                 which does not exist"
            )));
        }
    }
    let mut tried: Vec<String> = vec!["$DIAS_BROWSER_SIDECAR".to_string()];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for rel in [
                "tools/browser-sidecar/server.mjs",
                "browser-sidecar/server.mjs",
            ] {
                let p = dir.join(rel);
                tried.push(p.display().to_string());
                if p.is_file() {
                    return Ok(p);
                }
            }
        }
    }
    let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tools/browser-sidecar/server.mjs");
    tried.push(dev.display().to_string());
    if dev.is_file() {
        return Ok(dev);
    }
    Err(ToolError::Other(format!(
        "browser sidecar (server.mjs) not found — looked at: {}. \
         Set DIAS_BROWSER_SIDECAR to the sidecar's server.mjs path.",
        tried.join(", ")
    )))
}

async fn spawn_sidecar(
    override_path: &Option<PathBuf>,
    frames: broadcast::Sender<BrowserFrame>,
) -> Result<Sidecar, ToolError> {
    let script = resolve_sidecar_script(override_path)?;
    let node = resolve_node()?;
    let mut cmd = Command::new(&node);
    super::hide_console_window(&mut cmd);
    cmd.arg(&script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = script.parent() {
        // playwright-core resolves relative to the script's own dir;
        // running there keeps that true regardless of our cwd.
        cmd.current_dir(dir);
    }
    // Pool configuration is pass-through only: an operator may set
    // DIAS_BROWSER_* in the server environment; the sidecar derives
    // its own defaults from total RAM when they are absent. There is
    // deliberately no second settings surface here.
    for key in [
        "DIAS_BROWSER_HOT_CAP",
        "DIAS_BROWSER_WARM_CAP",
        "DIAS_BROWSER_HOT_IDLE_MS",
        "DIAS_BROWSER_WARM_IDLE_MS",
        "DIAS_BROWSER_SWEEP_MS",
        "DIAS_BROWSER_MAX_PAGES",
    ] {
        if let Ok(v) = std::env::var(key) {
            cmd.env(key, v);
        }
    }
    // Per-bot profiles live under the same home the Rust side uses
    // ($DIAS_HOME, else ~/.dias) — say so explicitly instead of
    // relying on environment inheritance alone.
    cmd.env("DIAS_HOME", dias_home_dir());
    // Egress proxy, explicit for the same reason: a GUI-launched
    // Dias has no shell env, so inheritance alone loses a proxy
    // configured in Dias's own settings. `local_proxy_url` starts
    // the core's credential-free CONNECT relay when the upstream
    // proxy needs preemptive auth (Chromium cannot answer 407
    // challenges with credentials in the URL); the sidecar prefers
    // DIAS_EGRESS_PROXY over the raw env vars. The standard vars
    // are also forwarded (resolved value) so any other network code
    // inside the sidecar process sees the same egress.
    if let Some(local) = crate::egress::local_proxy_url().await {
        cmd.env("DIAS_EGRESS_PROXY", &local);
        for key in ["https_proxy", "HTTPS_PROXY", "http_proxy", "HTTP_PROXY"] {
            cmd.env(key, &local);
        }
        if let Ok(v) = std::env::var("NO_PROXY") {
            cmd.env("NO_PROXY", v);
        }
        if let Ok(v) = std::env::var("no_proxy") {
            cmd.env("no_proxy", v);
        }
    }
    let mut child = cmd.spawn().map_err(|e| {
        ToolError::Other(format!(
            "failed to spawn browser sidecar ({} {}): {e}",
            node.display(),
            script.display()
        ))
    })?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| ToolError::Other("browser sidecar: failed to open stdin".to_string()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ToolError::Other("browser sidecar: failed to open stdout".to_string()))?;
    // Drain stderr in the background so a chatty sidecar can never
    // block on a full pipe (same as the MCP client), forwarding each
    // line into the server log with the `browser-sidecar:` prefix —
    // the sidecar's timing lines (`[timing] rpc.queue_wait …`, gated
    // by DIAS_BROWSER_TIMING on its side) only exist on this stream,
    // and discarding them leaves the core blind to where browser
    // latency actually goes. Line-by-line forwarding adds no
    // backpressure beyond the drain itself.
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            let mut buf = String::new();
            loop {
                buf.clear();
                match reader.read_line(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line = buf.trim_end_matches(['\r', '\n']);
                        if !line.is_empty() {
                            eprintln!("browser-sidecar: {line}");
                        }
                    }
                }
            }
        });
    }
    let pending: PendingMap = Arc::new(std::sync::Mutex::new(HashMap::new()));
    let reader = tokio::spawn(run_stdout_reader(stdout, pending.clone(), frames));
    Ok(Sidecar {
        child: std::sync::Mutex::new(child),
        stdin: Arc::new(Mutex::new(stdin)),
        pending,
        next_id: AtomicU64::new(1),
        reader,
    })
}

// ---------------------------------------------------------------------------
// Manager: one lazily-spawned sidecar, restarted once on death
// ---------------------------------------------------------------------------

pub struct BrowserManager {
    /// The current sidecar generation, shared: callers clone the
    /// `Arc` out and run their RPC WITHOUT holding this lock, so a
    /// long bot navigation (up to the 90 s call timeout) no longer
    /// blocks unrelated calls — the live view's `view_start`, the
    /// 3 s status polls — behind it (measured: a view click waited
    /// 71.9 s behind one in-flight `open`). The sidecar's stdio
    /// protocol is id-keyed and its reader already dispatches
    /// responses and frames concurrently; pool-state serialization
    /// for state-changing calls still happens inside the sidecar's
    /// own queue, and its view/status fast lane is what actually
    /// answers those two calls early.
    slot: Mutex<Option<Arc<Sidecar>>>,
    /// Serializes check-and-spawn so two concurrent first calls
    /// cannot spawn two sidecars. Held only while spawning, never
    /// across an RPC.
    spawn_lock: Mutex<()>,
    script_override: Option<PathBuf>,
    /// Live-view frames from every sidecar generation. The channel
    /// lives on the manager (not on a sidecar) so subscriptions
    /// survive a sidecar respawn; viewing state itself does not —
    /// after a restart the view layer re-issues `view_start`.
    frames: broadcast::Sender<BrowserFrame>,
    /// Shard RSS cap overrides currently in force, per bot — the
    /// manager's ledger of what it has asked the sidecar to apply
    /// via [`Self::set_shard_cap`]. The sidecar keeps overrides in
    /// its own process memory, so a respawn silently drops them:
    /// a meeting bot's 2048 MB allowance fell back to the 600 MB
    /// stock cap and the watchdog recycled its shard mid-meeting.
    /// Every new sidecar generation gets the ledger re-applied at
    /// spawn time (see `current_or_spawn`); clearing an override
    /// removes it from the ledger, so a cleared bot is never
    /// resurrected onto a later generation.
    shard_caps: Mutex<HashMap<String, u64>>,
}

impl BrowserManager {
    pub fn new() -> Self {
        Self {
            slot: Mutex::new(None),
            spawn_lock: Mutex::new(()),
            script_override: None,
            frames: broadcast::channel(64).0,
            shard_caps: Mutex::new(HashMap::new()),
        }
    }

    /// A manager pinned to one script path (tests use this to drive a
    /// fake sidecar instead of the real one).
    pub fn with_script(script: PathBuf) -> Self {
        Self {
            slot: Mutex::new(None),
            spawn_lock: Mutex::new(()),
            script_override: Some(script),
            frames: broadcast::channel(64).0,
            shard_caps: Mutex::new(HashMap::new()),
        }
    }

    /// Subscribe to one bot's live-view frames. Frames for other
    /// bots are filtered out here; frames nobody subscribes to were
    /// already dropped at the reader. A lagging viewer skips frames
    /// (a live view wants the newest picture, not a backlog).
    pub fn subscribe_frames(
        &self,
        bot_id: &str,
    ) -> futures_core::stream::BoxStream<'static, BrowserFrame> {
        let rx = self.frames.subscribe();
        let bot = bot_id.to_string();
        unfold((rx, bot), |(mut rx, bot)| async move {
            loop {
                match rx.recv().await {
                    Ok(f) if f.bot_id == bot => return Some((f, (rx, bot))),
                    Ok(_) => continue,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        })
        .boxed()
    }

    /// Start streaming live-view frames for a bot (sidecar
    /// `view_start`).
    pub async fn view_start(&self, bot_id: &str) -> Result<Value, ToolError> {
        self.call("view_start", json!({ "bot_id": bot_id })).await
    }

    /// Set (or clear, with `None`) one bot's shard RSS cap override
    /// in the sidecar (Part B): a bot in a meeting gets a larger
    /// explicit watchdog allowance. Internal plumbing — the meeting
    /// wiring calls this; it is not a bot tool.
    ///
    /// The override is recorded in the manager's ledger BEFORE the
    /// call, so a sidecar respawn racing this call re-applies the
    /// new value to the fresh generation as well (the call then
    /// lands on whichever generation is current — the RPC is
    /// idempotent). If the call fails, the ledger entry is rolled
    /// back to its previous value: the ledger only ever names
    /// overrides a sidecar has acknowledged.
    pub async fn set_shard_cap(
        &self,
        bot_id: &str,
        cap_mb: Option<u64>,
    ) -> Result<Value, ToolError> {
        // Spawn the current generation BEFORE recording the new
        // value in the ledger: a spawn re-applies the ledger as it
        // stands, so spawning first keeps this call the one and only
        // delivery of the new value to that generation (the explicit
        // RPC below). A respawn racing in DURING the call (the call
        // retries onto a fresh generation) still re-applies the new
        // value from the ledger, because the insert happens before
        // the call. Spawn errors are ignored here — the call below
        // surfaces them.
        let _ = self.current_or_spawn().await;
        let previous = {
            let mut caps = self.shard_caps.lock().await;
            match cap_mb {
                Some(mb) => caps.insert(bot_id.to_string(), mb),
                None => caps.remove(bot_id),
            }
        };
        let result = self
            .call(
                "shard_cap",
                json!({ "bot_id": bot_id, "cap_mb": cap_mb }),
            )
            .await;
        if result.is_err() {
            let mut caps = self.shard_caps.lock().await;
            match previous {
                Some(mb) => {
                    caps.insert(bot_id.to_string(), mb);
                }
                None => {
                    caps.remove(bot_id);
                }
            }
        }
        result
    }

    /// Re-apply the ledger's shard-cap overrides to a freshly
    /// spawned sidecar generation. Best-effort and individually
    /// bounded: a healthy sidecar answers in milliseconds, and a
    /// failure here must never fail the call that triggered the
    /// spawn — the override is re-applied again at the next
    /// respawn, and `set_shard_cap`'s callers treat it as plumbing,
    /// not a gate.
    async fn reapply_shard_caps(&self, sidecar: &Sidecar) {
        let caps: Vec<(String, u64)> = {
            let caps = self.shard_caps.lock().await;
            caps.iter().map(|(bot, mb)| (bot.clone(), *mb)).collect()
        };
        for (bot_id, cap_mb) in caps {
            let _ = tokio::time::timeout(
                Duration::from_secs(10),
                sidecar.rpc(
                    "shard_cap",
                    json!({ "bot_id": bot_id, "cap_mb": cap_mb }),
                ),
            )
            .await;
        }
    }

    /// Stop streaming live-view frames for a bot.
    pub async fn view_stop(&self, bot_id: &str) -> Result<Value, ToolError> {
        self.call("view_stop", json!({ "bot_id": bot_id })).await
    }

    /// Forward one viewer input event (`{kind, ...}` — mouse, key,
    /// scroll…) to the bot's page.
    pub async fn send_input(&self, bot_id: &str, input: Value) -> Result<Value, ToolError> {
        let mut params = match input {
            Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        params.insert("bot_id".to_string(), json!(bot_id));
        self.call("input", Value::Object(params)).await
    }

    /// Give the user control of the bot's browser (`held = true`) or
    /// hand it back. While held, the sidecar refuses bot actions.
    ///
    /// Wave 6: a release may carry a hand-back `help_outcome`
    /// (`"done"` | `"skipped"`) — forwarded verbatim to the
    /// sidecar, which records it as the bot's
    /// `last_help_resolution` when a help request is pending.
    /// `None` (every pre-Wave-6 caller) sends no outcome field at
    /// all and behaves exactly as before.
    pub async fn set_control(
        &self,
        bot_id: &str,
        held: bool,
        help_outcome: Option<&str>,
    ) -> Result<Value, ToolError> {
        let mut params = json!({ "bot_id": bot_id, "held": held });
        if let Some(outcome) = help_outcome {
            params["help_outcome"] = json!(outcome);
        }
        self.call("control_set", params).await
    }

    /// Set (`Some(reason)`) or clear (`None`) the bot's
    /// help-requested flag.
    pub async fn set_help(
        &self,
        bot_id: &str,
        reason: Option<&str>,
    ) -> Result<Value, ToolError> {
        self.call(
            "help_set",
            json!({ "bot_id": bot_id, "reason": reason }),
        )
        .await
    }

    /// Fill the current page's login form from a saved login. The
    /// password travels only over this RPC to the sidecar; it is
    /// never part of any result, error or log produced here.
    pub async fn fill_login(
        &self,
        bot_id: &str,
        username: &str,
        password: &str,
    ) -> Result<Value, ToolError> {
        self.call(
            "fill_login",
            json!({ "bot_id": bot_id, "username": username, "password": password }),
        )
        .await
    }

    /// Permanently purge one bot's computer (sidecar `purge`): the
    /// live context is closed WITHOUT saving, all in-memory pool
    /// state for the bot is dropped, and its on-disk browser profile
    /// (`bots/<id>/browser/`) is deleted. Used when a bot is deleted
    /// so its saved logins cannot linger or be resurrected. Nothing
    /// else under `bots/<id>/` (memory files, downloads) is touched.
    pub async fn purge_bot(&self, bot_id: &str) -> Result<Value, ToolError> {
        let result = self.call("purge", json!({ "bot_id": bot_id })).await;
        if result.is_ok() {
            // A purged bot is gone for good: its cap override must
            // not be resurrected onto a later sidecar generation.
            self.shard_caps.lock().await.remove(bot_id);
        }
        result
    }

    /// Non-spawning peek: is a sidecar child currently alive? This
    /// NEVER spawns one — unlike [`Self::call`], which respawns a
    /// dead sidecar, this only inspects the slot. Turn-start
    /// awareness uses it so a bot that has never browsed never pays
    /// for (or keeps alive) a sidecar it does not need.
    pub async fn is_running(&self) -> bool {
        let slot = self.slot.lock().await;
        match slot.as_ref() {
            Some(s) => s.is_alive(),
            None => false,
        }
    }

    /// The live sidecar, spawning it first when the slot is empty or
    /// holds a dead process. Concurrent callers share one spawn (the
    /// spawn lock), then each holds its own `Arc` for the RPC — the
    /// slot lock itself is never held across a call.
    async fn current_or_spawn(&self) -> Result<Arc<Sidecar>, ToolError> {
        {
            let slot = self.slot.lock().await;
            if let Some(s) = slot.as_ref() {
                if s.is_alive() {
                    return Ok(s.clone());
                }
            }
        }
        let _spawn_guard = self.spawn_lock.lock().await;
        let sidecar = {
            let mut slot = self.slot.lock().await;
            if let Some(s) = slot.as_ref() {
                if s.is_alive() {
                    return Ok(s.clone());
                }
            }
            *slot = None; // drop the dead generation before replacing it
            let sidecar =
                Arc::new(spawn_sidecar(&self.script_override, self.frames.clone()).await?);
            *slot = Some(sidecar.clone());
            sidecar
        };
        // The new generation starts with an empty override map:
        // re-apply the ledger's shard caps before handing the
        // sidecar out, so no caller can slip a call in ahead of
        // them. Still under the spawn lock, so a concurrent spawner
        // cannot interleave a second generation either.
        self.reapply_shard_caps(&sidecar).await;
        Ok(sidecar)
    }

    /// Turn-start pre-warm (WS-A): ask the sidecar to launch this
    /// bot's persistent context (warm tier — no page, no navigation)
    /// so a browser call later in the turn skips the Chromium
    /// launch. Strictly opportunistic, mirroring
    /// [`Self::live_computer_addendum`]'s honesty rules:
    /// * never spawns the sidecar — a bot whose session has not
    ///   started any browser work pays nothing;
    /// * only for a bot with a saved profile on disk — a bot that
    ///   has never browsed is not speculatively given a Chromium;
    /// * failures are silent (warmup is an optimization, never a
    ///   turn error).
    /// The warmed context is an ordinary pool entry: the sidecar's
    /// idle sweep cools it warm → cold after its warm-idle window,
    /// and the pool's warm cap bounds how many can exist.
    pub async fn warm_up(&self, bot_id: &str) {
        if !self.is_running().await {
            return;
        }
        if !bot_has_computer_profile(bot_id) {
            return;
        }
        let _ = tokio::time::timeout(
            Duration::from_secs(30),
            self.call("warmup", json!({ "bot_id": bot_id })),
        )
        .await;
    }

    /// The "right now" computer addendum for one bot's turn (see
    /// [`computer_addendum_from_status`] for the composition rules).
    ///
    /// * Sidecar not running → the computer is certainly off: the
    ///   off addendum (the profile branch when the bot has saved
    ///   state on disk, the first-use branch when it does not).
    ///   No spawn happens — the peek above is the only probe.
    /// * Sidecar running → one `status` RPC (short timeout,
    ///   fail-silent) and this bot's entry — and ONLY this bot's
    ///   entry — is composed into the addendum.
    /// * Status fetch fails / times out / has an unexpected shape →
    ///   `None`: unknown state is stated as nothing, never invented.
    pub async fn live_computer_addendum(&self, bot_id: &str) -> Option<String> {
        // Disk truth (same profile check the prompt block
        // uses) decides WHICH off wording is truthful when the bot
        // turns out to be off: a bot with no saved profile has
        // nothing to "restore".
        let has_profile = bot_has_computer_profile(bot_id);
        if !self.is_running().await {
            return Some(computer_off_addendum(has_profile).to_string());
        }
        let status = tokio::time::timeout(
            Duration::from_secs(3),
            self.call("status", json!({})),
        )
        .await
        .ok()?
        .ok()?;
        computer_addendum_from_status(bot_id, &status, has_profile)
    }

    /// Run one sidecar method. Transport failures (process died, pipe
    /// broke) get exactly one respawn + retry; JSON-RPC errors and
    /// spawn/configuration errors are returned as-is. Calls run
    /// concurrently on the shared sidecar (see the slot doc): only a
    /// transport failure invalidates the slot, and only when it
    /// still holds the generation that failed — a newer generation
    /// spawned by another caller is never dropped by a stale retry.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, ToolError> {
        let mut last_transport: Option<String> = None;
        for _attempt in 0..2 {
            let sidecar = self.current_or_spawn().await?;
            match sidecar.rpc(method, params.clone()).await {
                Ok(v) => return Ok(v),
                Err(CallError::Remote(e)) => return Err(e),
                Err(CallError::Transport(msg)) => {
                    let mut slot = self.slot.lock().await;
                    if slot
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &sidecar))
                    {
                        *slot = None; // drop the dead generation before respawn
                    }
                    last_transport = Some(msg);
                }
            }
        }
        Err(ToolError::Other(format!(
            "browser sidecar died and the retry after restart failed too: {}",
            last_transport.unwrap_or_else(|| "unknown transport failure".to_string())
        )))
    }
}

impl Default for BrowserManager {
    fn default() -> Self {
        Self::new()
    }
}

/// The process-wide manager the tools — and the server's browser
/// routes (live view, control, status) — dispatch through. One
/// manager means one sidecar per process, however the call arrives.
pub fn manager() -> &'static BrowserManager {
    static MANAGER: OnceLock<BrowserManager> = OnceLock::new();
    MANAGER.get_or_init(BrowserManager::new)
}

mod navigation;
mod profiles;
mod permissions;
mod actions;
mod controls;

pub use navigation::*;
pub use profiles::*;
pub use permissions::*;
pub use actions::*;
pub use controls::*;

// ---------------------------------------------------------------------------
// Which bot a call browses as
// ---------------------------------------------------------------------------

/// The current turn's bot id, when the call runs inside a bot turn —
/// the same `BOT_FACTORY_CONTEXT` task-local the memory tools read.
pub(super) fn context_bot_id() -> Option<String> {
    BOT_FACTORY_CONTEXT
        .try_with(|ctx| ctx.requester_bot_id.clone())
        .ok()
        .filter(|s| !s.trim().is_empty())
}

/// The current turn's effective bot id (no explicit argument).
/// `web_fetch` uses exactly this identity to namespace
/// browser-rendered cache entries, so content rendered by one
/// bot's authenticated profile is never served to another bot
/// (audit A3-N1).
pub(crate) fn current_bot_id() -> String {
    // No explicit argument is ever supplied on this path, so the
    // turn-context clamp below cannot fire; the fallback is purely
    // defensive.
    resolve_bot_id(&Value::Null).unwrap_or_else(|_| "default".to_string())
}

/// Resolve the effective bot id for a browser call.
///
/// ISOLATION CLAMP (behavior change): when the call runs inside a
/// bot turn, the turn's bot is ALWAYS the effective id. The explicit
/// `bot_id` argument is model-supplied text: an argument equal to
/// the turn's bot is accepted, an argument naming a DIFFERENT bot is
/// refused with an error — a bot can only operate its own computer,
/// never silently drive another bot's logged-in profile. When no
/// turn context exists (programmatic callers such as the
/// `web_fetch` fallback and server routes), the legacy chain is
/// unchanged: explicit argument, then the shared `"default"`.
pub(crate) fn resolve_bot_id(args: &Value) -> Result<String, ToolError> {
    let from_arg = opt_str(args, "bot_id", "").trim();
    if let Some(ctx_id) = context_bot_id() {
        if !from_arg.is_empty() && from_arg != ctx_id {
            return Err(ToolError::Other(format!(
                "bot_id mismatch: this turn belongs to bot \"{ctx_id}\", but the call \
                 asked for bot \"{from_arg}\". A bot can only operate its own browser \
                 profile — call again without a bot_id argument (or with \
                 bot_id \"{ctx_id}\") to use this bot's own computer."
            )));
        }
        return Ok(ctx_id);
    }
    if !from_arg.is_empty() {
        return Ok(from_arg.to_string());
    }
    Ok("default".to_string())
}

#[cfg(test)]
mod tests;

#[cfg(all(test, unix))]
mod data_integrity_tests {
    use super::*;

    /// Bughunt 2026-11-05 lane 4: browser-logins.json (the vault
    /// index of saved-login hosts/usernames) must be written
    /// atomically (tmp+rename) at 0600, not truncate-written.
    #[cfg(unix)]
    #[tokio::test]
    async fn logins_index_write_is_atomic_and_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let old = std::env::var("DIAS_HOME").ok();
        std::env::set_var("DIAS_HOME", dir.path());
        let victim = dir.path().join("victim.json");
        std::fs::write(&victim, "ORIGINAL").unwrap();
        let target = dir.path().join("browser-logins.json");
        std::os::unix::fs::symlink(&victim, &target).unwrap();
        write_logins_index(&[("example.com".to_string(), "alice".to_string())])
            .expect("write logins index");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "ORIGINAL");
        assert!(!target.is_symlink());
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        match old {
            Some(v) => std::env::set_var("DIAS_HOME", v),
            None => std::env::remove_var("DIAS_HOME"),
        }
    }
}
