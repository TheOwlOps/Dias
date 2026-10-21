//! Browser automation tools (`browser_*`): a real headless Chromium
//! driven through a persistent Node sidecar
//! (`tools/browser-sidecar/server.mjs` in the repo; JSON-RPC 2.0 over
//! stdio, one JSON object per line — the pattern proven by the
//! Facebook bridge and the MCP client).
//!
//! Boom's fetch-based web tools cannot execute JS or interact with a
//! page; these tools close that gap. Since Bot Browser v2 the sidecar
//! runs a **per-bot pool**: every bot owns a persistent browser
//! profile on disk (`$BOOM_HOME/bots/<bot_id>/browser/`, storage
//! state), while live Chromium resources — a few shard processes,
//! each hosting several isolated contexts — are rented from the pool
//! and released as bots go idle (hot → warm → cold tiers, LRU
//! eviction under RAM-derived caps). Closing or evicting a bot never
//! loses its logins; the saved state restores them on its next open.
//!
//! * `browser_open {url, bot_id?}` — navigate (http/https only), return a snapshot
//! * `browser_snapshot {bot_id?}` — `{title, url, text, elements[]}`; elements
//!   are the visible interactive elements with refs `e1…eN`
//! * `browser_click {ref, bot_id?}` — click a snapshot ref, return a fresh snapshot
//! * `browser_type {ref, text, submit?, bot_id?}` — fill a field (real
//!   `fill`, so React forms see the input events), optionally press Enter
//! * `browser_close {bot_id?}` — cool that bot fully (its profile and
//!   logins stay on disk; the sidecar stays alive)
//! * `browser_status {}` — the pool's bots, tiers, shards and caps
//!
//! `bot_id` resolution (the memory tools' mechanism): the explicit
//! argument wins; otherwise the current turn's bot from the
//! `BOT_FACTORY_CONTEXT` task-local; otherwise `"default"`.
//!
//! Lifecycle (mirroring [`super::mcp::McpManager`]): the sidecar is
//! spawned lazily on first use and kept alive; a dead sidecar is
//! respawned once and the failed call retried once; a second failure
//! surfaces as an error. Spawning problems (no Node, no sidecar
//! script) are configuration errors and are reported immediately with
//! what exactly is missing — they are never retried or papered over.
//!
//! Resolution orders:
//! * node: `$BOOM_HOME/bin/node` (the portable runtime from
//!   [`super::node_runtime`]) → `node` on PATH
//! * script: the manager's explicit override (tests) →
//!   `$BOOM_BROWSER_SIDECAR` → next to the current executable
//!   (`<exe-dir>/tools/browser-sidecar/server.mjs`, then
//!   `<exe-dir>/browser-sidecar/server.mjs`) → the repo checkout
//!   (`<crate>/../../tools/browser-sidecar/server.mjs`, dev/tests)
//! * Chromium: resolved inside the sidecar (see its README):
//!   `$BOOM_CHROMIUM_PATH` → Playwright cache (headless-shell builds
//!   preferred) → system Chrome/Chromium
//!
//! v1 limits: one page per bot, no live view yet, no downloads, no
//! uploads, no screenshots; persisted state covers cookies +
//! localStorage (IndexedDB/service workers not captured); refs are
//! only valid until the next snapshot or navigation.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex;

use super::{node_runtime, opt_bool, opt_str, req_str, schema_of, Tool, ToolError};
use crate::groups::bot_factory::BOT_FACTORY_CONTEXT;
use crate::server::state::boom_home_dir;

/// How long one sidecar call may run. The sidecar's own navigation
/// timeout is 60s; this leaves room for the settle + snapshot after it.
const CALL_TIMEOUT: Duration = Duration::from_secs(90);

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

struct Sidecar {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    stdout: BufReader<tokio::process::ChildStdout>,
    next_id: u64,
}

impl Sidecar {
    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, CallError> {
        self.next_id += 1;
        let id = self.next_id;
        let mut line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .map_err(|e| CallError::Transport(format!("failed to encode request: {e}")))?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| CallError::Transport(format!("failed to write to sidecar: {e}")))?;

        loop {
            let mut buf = String::new();
            let n = tokio::time::timeout(CALL_TIMEOUT, self.stdout.read_line(&mut buf))
                .await
                .map_err(|_| {
                    CallError::Remote(ToolError::Timeout(CALL_TIMEOUT.as_secs()))
                })?
                .map_err(|e| CallError::Transport(format!("failed to read sidecar: {e}")))?;
            if n == 0 {
                return Err(CallError::Transport(
                    "sidecar closed stdout unexpectedly".to_string(),
                ));
            }
            let msg: Value = match serde_json::from_str(&buf) {
                Ok(m) => m,
                Err(_) => continue, // not JSON — stray log line; skip
            };
            if msg.get("id") != Some(&json!(id)) {
                continue; // notification or stale response
            }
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
                // CHROMIUM_NOT_FOUND's message already says exactly
                // what was looked for where; other errors get the
                // tool's prefix for context.
                return Err(CallError::Remote(if code == "CHROMIUM_NOT_FOUND" {
                    ToolError::Other(format!("browser automation unavailable: {message}"))
                } else {
                    ToolError::Other(format!("browser: {message}"))
                }));
            }
            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

// ---------------------------------------------------------------------------
// Resolution: node binary and sidecar script
// ---------------------------------------------------------------------------

/// Bundled portable Node first (`$BOOM_HOME/bin/node`), then PATH.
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
         (not bundled under $BOOM_HOME/bin/node and not on PATH). \
         Install Node.js once — Settings → Tools → MCP → \"Install Node.js\" \
         downloads the portable runtime — then retry."
            .to_string(),
    ))
}

/// Locate `server.mjs`: explicit override (tests) → `$BOOM_BROWSER_SIDECAR`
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
    if let Ok(env_path) = std::env::var("BOOM_BROWSER_SIDECAR") {
        if !env_path.trim().is_empty() {
            let p = PathBuf::from(&env_path);
            if p.is_file() {
                return Ok(p);
            }
            return Err(ToolError::Other(format!(
                "browser sidecar not found: BOOM_BROWSER_SIDECAR points at {env_path}, \
                 which does not exist"
            )));
        }
    }
    let mut tried: Vec<String> = vec!["$BOOM_BROWSER_SIDECAR".to_string()];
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
         Set BOOM_BROWSER_SIDECAR to the sidecar's server.mjs path.",
        tried.join(", ")
    )))
}

async fn spawn_sidecar(override_path: &Option<PathBuf>) -> Result<Sidecar, ToolError> {
    let script = resolve_sidecar_script(override_path)?;
    let node = resolve_node()?;
    let mut cmd = Command::new(&node);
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
    // BOOM_BROWSER_* in the server environment; the sidecar derives
    // its own defaults from total RAM when they are absent. There is
    // deliberately no second settings surface here.
    for key in [
        "BOOM_BROWSER_HOT_CAP",
        "BOOM_BROWSER_WARM_CAP",
        "BOOM_BROWSER_HOT_IDLE_MS",
        "BOOM_BROWSER_WARM_IDLE_MS",
        "BOOM_BROWSER_SWEEP_MS",
    ] {
        if let Ok(v) = std::env::var(key) {
            cmd.env(key, v);
        }
    }
    // Per-bot profiles live under the same home the Rust side uses
    // ($BOOM_HOME, else ~/.boom) — say so explicitly instead of
    // relying on environment inheritance alone.
    cmd.env("BOOM_HOME", boom_home_dir());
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
    // block on a full pipe (same as the MCP client).
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            let mut buf = String::new();
            loop {
                buf.clear();
                match reader.read_line(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        });
    }
    Ok(Sidecar {
        child,
        stdin,
        stdout: BufReader::new(stdout),
        next_id: 0,
    })
}

// ---------------------------------------------------------------------------
// Manager: one lazily-spawned sidecar, restarted once on death
// ---------------------------------------------------------------------------

pub struct BrowserManager {
    slot: Mutex<Option<Sidecar>>,
    script_override: Option<PathBuf>,
}

impl BrowserManager {
    pub fn new() -> Self {
        Self {
            slot: Mutex::new(None),
            script_override: None,
        }
    }

    /// A manager pinned to one script path (tests use this to drive a
    /// fake sidecar instead of the real one).
    pub fn with_script(script: PathBuf) -> Self {
        Self {
            slot: Mutex::new(None),
            script_override: Some(script),
        }
    }

    /// Run one sidecar method. Transport failures (process died, pipe
    /// broke) get exactly one respawn + retry; JSON-RPC errors and
    /// spawn/configuration errors are returned as-is.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, ToolError> {
        let mut last_transport: Option<String> = None;
        for _attempt in 0..2 {
            let mut slot = self.slot.lock().await;
            let needs_spawn = match slot.as_mut() {
                None => true,
                Some(s) => !s.is_alive(),
            };
            if needs_spawn {
                *slot = None;
                *slot = Some(spawn_sidecar(&self.script_override).await?);
            }
            let sidecar = slot.as_mut().expect("sidecar present after spawn");
            match sidecar.rpc(method, params.clone()).await {
                Ok(v) => return Ok(v),
                Err(CallError::Remote(e)) => return Err(e),
                Err(CallError::Transport(msg)) => {
                    *slot = None; // drop the dead child before respawn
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

/// The process-wide manager the tools dispatch through.
fn manager() -> &'static BrowserManager {
    static MANAGER: OnceLock<BrowserManager> = OnceLock::new();
    MANAGER.get_or_init(BrowserManager::new)
}

// ---------------------------------------------------------------------------
// Which bot a call browses as
// ---------------------------------------------------------------------------

/// The current turn's bot id, when the call runs inside a bot turn —
/// the same `BOT_FACTORY_CONTEXT` task-local the memory tools read.
fn context_bot_id() -> Option<String> {
    BOT_FACTORY_CONTEXT
        .try_with(|ctx| ctx.requester_bot_id.clone())
        .ok()
        .filter(|s| !s.trim().is_empty())
}

/// Resolve the effective bot id for a browser call: an explicit
/// non-empty `bot_id` argument wins; then the current turn's bot;
/// then the shared `"default"` profile.
fn resolve_bot_id(args: &Value) -> String {
    let from_arg = opt_str(args, "bot_id", "").trim();
    if !from_arg.is_empty() {
        return from_arg.to_string();
    }
    if let Some(id) = context_bot_id() {
        return id;
    }
    "default".to_string()
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

const BOT_ID_PROP: (&str, &str, &str) = (
    "bot_id",
    "string",
    "Which bot's browser/profile to use. Defaults to the bot making this call in a bot \
     conversation, else the shared \"default\" profile. Each bot's logins and cookies \
     are its own and persist across calls.",
);

pub struct BrowserOpen;
#[async_trait]
impl Tool for BrowserOpen {
    fn name(&self) -> &str {
        "browser_open"
    }
    fn description(&self) -> &str {
        "Open a URL in the bot's real headless browser (JS executes, unlike web_fetch) and return a page snapshot: \
         {title, url, text, elements}. Elements are the visible interactive elements (links, buttons, inputs…) \
         with refs like \"e3\" — pass a ref to browser_click / browser_type. Only http/https URLs. \
         Each bot has its own browser profile: its logins and cookies persist across calls and restarts, \
         and are never shared with other bots. Refs stay valid until the next snapshot or navigation."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("url", "string", "The http(s) URL to open"),
                BOT_ID_PROP,
            ],
            &["url"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let url = req_str(&args, "url")?;
        let bot_id = resolve_bot_id(&args);
        manager()
            .call("open", json!({ "url": url, "bot_id": bot_id }))
            .await
    }
}

pub struct BrowserSnapshot;
#[async_trait]
impl Tool for BrowserSnapshot {
    fn name(&self) -> &str {
        "browser_snapshot"
    }
    fn description(&self) -> &str {
        "Take a fresh snapshot of the bot's current browser page: {title, url, text, elements}. \
         If the bot's browser went idle and was released, it is restored (with its logins) at its last page. \
         Every snapshot re-assigns element refs (e1, e2, …) — refs from older snapshots stop working. \
         Fails honestly when the bot has never opened a page (call browser_open first)."
    }
    fn schema(&self) -> Value {
        schema_of(&[BOT_ID_PROP], &[])
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = resolve_bot_id(&args);
        manager()
            .call("snapshot", json!({ "bot_id": bot_id }))
            .await
    }
}

pub struct BrowserClick;
#[async_trait]
impl Tool for BrowserClick {
    fn name(&self) -> &str {
        "browser_click"
    }
    fn description(&self) -> &str {
        "Click the element with the given snapshot ref (e.g. \"e3\") on the bot's browser page, \
         wait for the page to settle, and return a fresh snapshot (with new refs). \
         If the ref is stale you get an error telling you to re-snapshot."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("ref", "string", "Element ref from the latest snapshot, e.g. \"e3\""),
                BOT_ID_PROP,
            ],
            &["ref"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let r = req_str(&args, "ref")?;
        let bot_id = resolve_bot_id(&args);
        manager()
            .call("click", json!({ "ref": r, "bot_id": bot_id }))
            .await
    }
}

pub struct BrowserType;
#[async_trait]
impl Tool for BrowserType {
    fn name(&self) -> &str {
        "browser_type"
    }
    fn description(&self) -> &str {
        "Fill the form field with the given snapshot ref with `text` (real fill: the page's input events fire, \
         so React/Vue forms register the value), replacing any existing content. With submit=true, press Enter \
         afterwards (e.g. to submit a search box). Returns a fresh snapshot. \
         The ref must point at an input, textarea, select or contenteditable element."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("ref", "string", "Element ref from the latest snapshot, e.g. \"e5\""),
                ("text", "string", "Text to fill into the field"),
                ("submit", "boolean", "Press Enter after filling (default false)"),
                BOT_ID_PROP,
            ],
            &["ref", "text"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let r = req_str(&args, "ref")?;
        let text = req_str(&args, "text")?;
        let submit = opt_bool(&args, "submit", false);
        let bot_id = resolve_bot_id(&args);
        manager()
            .call(
                "type",
                json!({ "ref": r, "text": text, "submit": submit, "bot_id": bot_id }),
            )
            .await
    }
}

pub struct BrowserClose;
#[async_trait]
impl Tool for BrowserClose {
    fn name(&self) -> &str {
        "browser_close"
    }
    fn description(&self) -> &str {
        "Release the bot's live browser (page and context close; the automation sidecar stays \
         alive for the next call). The bot's profile — logins and cookies — is saved to disk and \
         is NOT deleted: its next browser_open picks up exactly where it left off. \
         Returns {closed: true, was_open} — was_open says whether that bot had a live browser."
    }
    fn schema(&self) -> Value {
        schema_of(&[BOT_ID_PROP], &[])
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = resolve_bot_id(&args);
        manager()
            .call("close", json!({ "bot_id": bot_id }))
            .await
    }
}

pub struct BrowserStatus;
#[async_trait]
impl Tool for BrowserStatus {
    fn name(&self) -> &str {
        "browser_status"
    }
    fn description(&self) -> &str {
        "Report the browser pool's state: which bots currently hold a live browser \
         (tier hot = page open, warm = context alive), which bots have a saved profile \
         on disk (cold_bots), how many Chromium shards are running, and the pool caps. \
         Read-only; never launches a browser."
    }
    fn schema(&self) -> Value {
        schema_of(&[], &[])
    }
    async fn execute(&self, _args: Value) -> Result<Value, ToolError> {
        manager().call("status", json!({})).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake sidecar speaking the same line protocol: canned snapshot,
    /// a "flaky" method that kills the process on first sight of a
    /// marker path (so the manager's restart + retry can succeed on
    /// the second process), and a "boom" method answering with a
    /// JSON-RPC error. Written to a temp dir per test.
    const FAKE_SIDECAR: &str = r#"
import readline from "node:readline";
import fs from "node:fs";
const rl = readline.createInterface({ input: process.stdin });
rl.on("line", (line) => {
  let req;
  try { req = JSON.parse(line); } catch { return; }
  const { id, method, params } = req;
  const send = (obj) => process.stdout.write(JSON.stringify(obj) + "\n");
  if (method === "snapshot") {
    send({ jsonrpc: "2.0", id, result: {
      title: "Fake Page", url: "fake://page", text: "hello fake",
      bot_id: (params && params.bot_id) || "default",
      elements: [{ ref: "e1", tag: "button", label: "OK" }], element_count: 1 } });
  } else if (method === "status") {
    send({ jsonrpc: "2.0", id, result: {
      bots: [{ bot_id: "fake-bot", tier: "hot", has_page: true, last_url: "fake://page" }],
      cold_bots: ["old-bot"], shards: 1, caps: { hot: 2, warm: 6 },
      counts: { hot: 1, warm: 0, cold: 1, live: 1 } } });
  } else if (method === "flaky") {
    const marker = params && params.marker;
    if (!fs.existsSync(marker)) {
      fs.writeFileSync(marker, "x");
      process.exit(3); // die without answering: transport failure
    }
    send({ jsonrpc: "2.0", id, result: { ok: true, note: "second process answered" } });
  } else if (method === "boom") {
    send({ jsonrpc: "2.0", id, error: { code: -32001, message: "kaboom happened", data: { code: "FAKE_ERROR" } } });
  } else {
    send({ jsonrpc: "2.0", id, error: { code: -32601, message: "unknown method", data: { code: "METHOD_NOT_FOUND" } } });
  }
});
"#;

    fn fake_manager() -> (tempfile::TempDir, BrowserManager) {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-sidecar.mjs");
        std::fs::write(&script, FAKE_SIDECAR).unwrap();
        (dir, BrowserManager::with_script(script))
    }

    #[tokio::test]
    async fn fake_sidecar_spawn_and_snapshot_roundtrip() {
        let (_dir, mgr) = fake_manager();
        let out = mgr.call("snapshot", json!({})).await.unwrap();
        assert_eq!(out["title"], "Fake Page");
        assert_eq!(out["elements"][0]["label"], "OK");
        // Second call reuses the same live process.
        let out2 = mgr.call("snapshot", json!({})).await.unwrap();
        assert_eq!(out2["url"], "fake://page");
    }

    #[tokio::test]
    async fn dead_sidecar_is_restarted_once_and_call_retried() {
        let (dir, mgr) = fake_manager();
        let marker = dir.path().join("flaky-marker");
        let out = mgr
            .call("flaky", json!({ "marker": marker.to_string_lossy() }))
            .await
            .unwrap();
        assert_eq!(out["note"], "second process answered");
    }

    #[tokio::test]
    async fn sidecar_that_keeps_dying_surfaces_an_error() {
        let (dir, mgr) = fake_manager();
        // Marker inside a directory that does not exist: the fake's
        // writeFileSync throws, the process dies on BOTH attempts.
        let marker = dir.path().join("no-such-dir").join("marker");
        let err = mgr
            .call("flaky", json!({ "marker": marker.to_string_lossy() }))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("restart"),
            "expected the restart-exhausted error, got: {err}"
        );
    }

    #[tokio::test]
    async fn bot_id_param_is_forwarded_to_the_sidecar() {
        let (_dir, mgr) = fake_manager();
        let out = mgr
            .call("snapshot", json!({ "bot_id": "bot-xyz" }))
            .await
            .unwrap();
        assert_eq!(out["bot_id"], "bot-xyz");
        // And without the param the fake's own default shows through.
        let out = mgr.call("snapshot", json!({})).await.unwrap();
        assert_eq!(out["bot_id"], "default");
    }

    #[tokio::test]
    async fn status_call_maps_the_pool_payload_through() {
        let (_dir, mgr) = fake_manager();
        let out = mgr.call("status", json!({})).await.unwrap();
        assert_eq!(out["caps"]["hot"], 2);
        assert_eq!(out["caps"]["warm"], 6);
        assert_eq!(out["shards"], 1);
        assert_eq!(out["bots"][0]["bot_id"], "fake-bot");
        assert_eq!(out["bots"][0]["tier"], "hot");
        assert_eq!(out["cold_bots"][0], "old-bot");
        assert_eq!(out["counts"]["live"], 1);
    }

    /// Stub executor for scoping a BOT_FACTORY_CONTEXT in tests —
    /// resolve_bot_id only ever reads the context's requester id.
    struct StubExecutor;
    #[async_trait::async_trait]
    impl crate::groups::bot_factory::BotFactoryExecutor for StubExecutor {
        async fn create_bot(
            &self,
            _ctx: &crate::groups::bot_factory::BotFactoryContext,
            _req: &crate::groups::bot_factory::CreateBotRequest,
        ) -> Result<crate::groups::bot_factory::CreatedBot, String> {
            Err("stub executor never creates bots".to_string())
        }
    }

    #[tokio::test]
    async fn resolve_bot_id_prefers_arg_then_turn_context_then_default() {
        use crate::groups::bot_factory::{BotFactoryContext, BOT_FACTORY_CONTEXT};
        use std::sync::Arc;

        // Explicit argument wins, with no context at all.
        assert_eq!(resolve_bot_id(&json!({ "bot_id": "arg-bot" })), "arg-bot");
        // No argument, no turn context: the shared default profile.
        assert_eq!(resolve_bot_id(&json!({})), "default");
        // Blank argument does not count as explicit.
        assert_eq!(resolve_bot_id(&json!({ "bot_id": "  " })), "default");

        let ctx = BotFactoryContext {
            executor: Arc::new(StubExecutor),
            group_id: None,
            requester_bot_id: "ctx-bot".to_string(),
            requester_bot_name: "Ctx".to_string(),
        };
        // Inside a bot turn, the turn's bot is used.
        let resolved = BOT_FACTORY_CONTEXT
            .scope(ctx.clone(), async { resolve_bot_id(&json!({})) })
            .await;
        assert_eq!(resolved, "ctx-bot");
        // …but an explicit argument still beats the turn context.
        let resolved = BOT_FACTORY_CONTEXT
            .scope(ctx, async { resolve_bot_id(&json!({ "bot_id": "arg-bot" })) })
            .await;
        assert_eq!(resolved, "arg-bot");
    }

    #[tokio::test]
    async fn sidecar_jsonrpc_error_is_mapped_not_retried() {
        let (_dir, mgr) = fake_manager();
        let err = mgr.call("boom", json!({})).await.unwrap_err();
        assert!(
            err.to_string().contains("kaboom happened"),
            "sidecar message must survive mapping, got: {err}"
        );
    }

    #[tokio::test]
    async fn missing_script_is_an_honest_error() {
        let mgr = BrowserManager::with_script(PathBuf::from("/nonexistent/browser/server.mjs"));
        let err = mgr.call("snapshot", json!({})).await.unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("not found"), "got: {msg}");
        assert!(msg.contains("server.mjs"), "got: {msg}");
    }

    /// Real end-to-end against the actual sidecar + Chromium, as a
    /// NAMED bot (Bot Browser v2 pool): open example.com, verify the
    /// pool status lists the bot, click through, close the bot.
    /// `cargo test -p boom-core --lib browser -- --ignored`.
    /// Needs the sidecar's npm deps installed and a Chromium in the
    /// Playwright cache (or BOOM_CHROMIUM_PATH).
    #[tokio::test]
    #[ignore]
    async fn real_browser_open_example_com() {
        let reg = crate::tools::ToolRegistry::with_builtins();
        let out = reg
            .dispatch(
                "browser_open",
                json!({ "url": "https://example.com", "bot_id": "smoke-bot" }),
            )
            .await;
        assert!(out.get("error").is_none(), "browser_open failed: {out}");
        println!("SNAPSHOT: {}", serde_json::to_string_pretty(&out).unwrap());
        assert_eq!(out["url"], "https://example.com/");
        assert_eq!(out["bot_id"], "smoke-bot");
        // The current example.com body copy (the <title> is
        // "Example Domain"; the visible text is the documentation
        // notice — verified live when this test was written).
        let text = out["text"].as_str().unwrap_or("");
        println!("TEXT EXCERPT: {}", &text[..text.len().min(300)]);
        assert!(
            text.contains("documentation examples"),
            "snapshot text should contain the page body copy: {out}"
        );
        // The pool knows the smoke bot now.
        let status = reg.dispatch("browser_status", json!({})).await;
        assert!(status.get("error").is_none(), "browser_status failed: {status}");
        println!("POOL STATUS: {}", serde_json::to_string_pretty(&status).unwrap());
        assert!(
            status["bots"]
                .as_array()
                .is_some_and(|bots| bots.iter().any(|b| b["bot_id"] == "smoke-bot")),
            "pool status should list smoke-bot: {status}"
        );
        let link = out["elements"]
            .as_array()
            .and_then(|els| {
                els.iter()
                    .find(|e| e["tag"] == "a")
                    .and_then(|e| e["ref"].as_str().map(str::to_string))
            })
            .expect("example.com has a link element");
        let clicked = reg
            .dispatch(
                "browser_click",
                json!({ "ref": link, "bot_id": "smoke-bot" }),
            )
            .await;
        assert!(clicked.get("error").is_none(), "browser_click failed: {clicked}");
        println!("AFTER CLICK URL: {}", clicked["url"]);
        let closed = reg
            .dispatch("browser_close", json!({ "bot_id": "smoke-bot" }))
            .await;
        assert_eq!(closed["was_open"], true);
    }
}
