//! MCP (Model Context Protocol) client.
//!
//! Spawns MCP servers as subprocesses over stdio (JSON-RPC 2.0) and exposes
//! each server's tools as native Boom tools named `mcp_<server>_<tool>`.
//! Servers are configured in `$BOOM_HOME/mcp.json` (Claude-Desktop-style
//! `{"mcpServers": {...}}`, file mode 0600):
//!
//! ```json
//! {
//!   "mcpServers": {
//!     "github": {
//!       "command": "npx",
//!       "args": ["-y", "@modelcontextprotocol/server-github"],
//!       "env": {"GITHUB_PERSONAL_ACCESS_TOKEN": "…"},
//!       "disabled": false
//!     }
//!   }
//! }
//! ```
//!
//! Lifecycle: servers spawn lazily (first tool list/call) and stay alive;
//! a dead server is respawned on next use. [`McpManager::refresh`] (re)lists
//! every enabled server's tools into an in-memory cache that
//! [`ToolRegistry`](super::ToolRegistry) consults for `mcp_*` names, so the
//! model sees MCP tools in function definitions without any restart.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{Mutex, RwLock};

use super::{node_runtime, Tool, ToolError};
use crate::server::state::boom_home_dir;

/// How long to wait for `initialize` / `tools/list`.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a single `tools/call` may run.
const CALL_TIMEOUT: Duration = Duration::from_secs(120);

/// One configured MCP server (stdio transport).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct McpServerConfig {
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub disabled: bool,
}

/// Whole `$BOOM_HOME/mcp.json` file.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct McpConfig {
    #[serde(default)]
    pub mcp_servers: HashMap<String, McpServerConfig>,
}

/// One MCP tool, addressed as `mcp_<server>_<tool>` in Boom.
#[derive(Clone, Debug)]
pub struct McpToolDef {
    /// Boom-side name, e.g. `mcp_github_create_issue`.
    pub boom_name: String,
    /// Config key of the server, e.g. `github`.
    pub server: String,
    /// Tool name on the MCP server, e.g. `create_issue`.
    pub tool: String,
    pub description: String,
    pub input_schema: Value,
}

/// Status snapshot for the API/UI.
#[derive(Clone, Debug, Serialize)]
pub struct McpServerStatus {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    /// Env var NAMES only — values may hold secrets and never leave the backend.
    pub env_keys: Vec<String>,
    pub disabled: bool,
    pub running: bool,
    pub tool_count: usize,
    pub error: Option<String>,
}

/// `mcp_<server>_<tool>`, lowercased, non-alphanumerics → `_`.
fn boom_tool_name(server: &str, tool: &str) -> String {
    format!("mcp_{server}_{tool}")
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

/// A live server subprocess with paired JSON-RPC request/response.
struct RunningServer {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    stdout: BufReader<tokio::process::ChildStdout>,
    next_id: u64,
}

impl RunningServer {
    /// Send one JSON-RPC request and wait for the matching `id` response.
    /// Server notifications / unrelated messages are skipped.
    async fn rpc(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, ToolError> {
        self.next_id += 1;
        let id = self.next_id;
        let mut line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .map_err(|e| ToolError::Other(format!("mcp: failed to encode request: {e}")))?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| ToolError::Other(format!("mcp: failed to write to server: {e}")))?;

        loop {
            let mut buf = String::new();
            let n = tokio::time::timeout(timeout, self.stdout.read_line(&mut buf))
                .await
                .map_err(|_| ToolError::Timeout(timeout.as_secs()))?
                .map_err(|e| ToolError::Other(format!("mcp: failed to read server: {e}")))?;
            if n == 0 {
                return Err(ToolError::Other(
                    "mcp: server closed stdout unexpectedly".to_string(),
                ));
            }
            let msg: Value = match serde_json::from_str(&buf) {
                Ok(m) => m,
                Err(_) => continue, // not JSON — probably a log line; skip
            };
            if msg.get("id") != Some(&json!(id)) {
                continue; // notification or stale response
            }
            if let Some(err) = msg.get("error") {
                return Err(ToolError::Other(format!(
                    "mcp: server error: {}",
                    err.get("message").and_then(Value::as_str).unwrap_or("unknown")
                )));
            }
            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// Fire-and-forget JSON-RPC notification (no `id`, no response).
    async fn notify(&mut self, method: &str) -> Result<(), ToolError> {
        let mut line = serde_json::to_string(&json!({"jsonrpc": "2.0", "method": method}))
            .map_err(|e| ToolError::Other(format!("mcp: failed to encode notification: {e}")))?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| ToolError::Other(format!("mcp: failed to notify server: {e}")))?;
        Ok(())
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

/// Spawn the server process and run the MCP handshake.
/// Bare `node`/`npx`/`npm` commands are transparently rewritten to the
/// bundled portable runtime when installed (see [`node_runtime`]).
async fn spawn_server(cfg: &McpServerConfig) -> Result<RunningServer, ToolError> {
    if cfg.command.trim().is_empty() {
        return Err(ToolError::InvalidArgs(
            "mcp: server command is empty".to_string(),
        ));
    }
    let resolved = node_runtime::resolve_mcp_command(&cfg.command)?;
    // The bundled bin dir goes first on PATH so servers that shell out to
    // `node` find the same runtime.
    let mut cmd = Command::new(&resolved.exe);
    if !resolved.prefix_args.is_empty() {
        cmd.args(&resolved.prefix_args);
    }
    cmd.args(&cfg.args).envs(&cfg.env);
    if let Some(bin_dir) = resolved.bin_dir {
        let mut paths: Vec<PathBuf> = vec![bin_dir];
        if let Some(path) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&path));
        }
        if let Ok(joined) = std::env::join_paths(paths) {
            cmd.env("PATH", joined);
        }
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            ToolError::Other(format!("mcp: failed to spawn '{}': {e}", cfg.command))
        })?;

    let stdin = child.stdin.take().ok_or_else(|| {
        ToolError::Other("mcp: failed to open server stdin".to_string())
    })?;
    let stdout = child.stdout.take().ok_or_else(|| {
        ToolError::Other("mcp: failed to open server stdout".to_string())
    })?;
    // Drain stderr in the background so a chatty server can never block
    // on a full pipe.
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

    let mut srv = RunningServer {
        child,
        stdin,
        stdout: BufReader::new(stdout),
        next_id: 0,
    };
    srv.rpc(
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "boom", "version": env!("CARGO_PKG_VERSION")},
        }),
        HANDSHAKE_TIMEOUT,
    )
    .await
    .map_err(|e| ToolError::Other(format!("mcp: initialize failed: {e}")))?;
    srv.notify("notifications/initialized").await?;
    Ok(srv)
}

/// Owns MCP server subprocesses and their tool definitions.
pub struct McpManager {
    config_path: PathBuf,
    config: RwLock<McpConfig>,
    servers: RwLock<HashMap<String, Arc<Mutex<RunningServer>>>>,
    tools_cache: RwLock<Vec<McpToolDef>>,
    last_error: RwLock<HashMap<String, String>>,
    refresh_lock: Mutex<()>,
    node_install: RwLock<node_runtime::NodeInstallState>,
}

impl McpManager {
    /// Load `$BOOM_HOME/mcp.json` (missing/unreadable → empty config).
    pub fn new() -> Arc<Self> {
        let path = boom_home_dir().join("mcp.json");
        let config = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<McpConfig>(&t).ok())
            .unwrap_or_default();
        Arc::new(Self {
            config_path: path,
            config: RwLock::new(config),
            servers: RwLock::new(HashMap::new()),
            tools_cache: RwLock::new(Vec::new()),
            last_error: RwLock::new(HashMap::new()),
            refresh_lock: Mutex::new(()),
            node_install: RwLock::new(node_runtime::NodeInstallState::default()),
        })
    }

    /// Current config (for the API).
    pub async fn config(&self) -> McpConfig {
        self.config.read().await.clone()
    }

    /// Test-only: replace the in-memory config without touching the disk.
    #[cfg(test)]
    async fn set_config_for_test(&self, cfg: McpConfig) {
        *self.config.write().await = cfg;
    }

    /// Replace the whole config, persist it (0600), stop every server, and
    /// refresh tool definitions in the background.
    pub async fn save_config(self: &Arc<Self>, mut cfg: McpConfig) -> Result<(), ToolError> {
        // Validate: names and commands must be non-blank.
        for (name, srv) in &cfg.mcp_servers {
            if name.trim().is_empty() {
                return Err(ToolError::InvalidArgs(
                    "mcp: server name must not be blank".to_string(),
                ));
            }
            if !srv.disabled && srv.command.trim().is_empty() {
                return Err(ToolError::InvalidArgs(format!(
                    "mcp: server '{name}' needs a command"
                )));
            }
        }
        // Merge: an empty env value means "keep the stored secret".
        {
            let old = self.config.read().await;
            for (name, srv) in cfg.mcp_servers.iter_mut() {
                if let Some(prev) = old.mcp_servers.get(name) {
                    for (k, v) in srv.env.iter_mut() {
                        if v.is_empty() {
                            if let Some(kept) = prev.env.get(k) {
                                *v = kept.clone();
                            }
                        }
                    }
                    // Drop keys the client didn't send at all? No — the UI
                    // always sends the full key set, so a missing key here
                    // means "removed". Keep it simple: what's sent is final,
                    // except empty values keep old secrets (handled above).
                }
            }
        }
        let text = serde_json::to_string_pretty(&cfg)
            .map_err(|e| ToolError::Other(format!("mcp: failed to encode config: {e}")))?;
        if let Some(parent) = self.config_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| ToolError::Other(format!("mcp: failed to create config dir: {e}")))?;
        }
        std::fs::write(&self.config_path, text)
            .map_err(|e| ToolError::Other(format!("mcp: failed to write config: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                &self.config_path,
                std::fs::Permissions::from_mode(0o600),
            );
        }
        // Stop everything; servers respawn lazily with the new config.
        self.stop_all().await;
        *self.config.write().await = cfg;
        *self.last_error.write().await = HashMap::new();
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let _ = this.refresh().await;
        });
        Ok(())
    }

    /// Remove one server from the config.
    pub async fn remove_server(self: &Arc<Self>, name: &str) -> Result<bool, ToolError> {
        let mut cfg = self.config.read().await.clone();
        if cfg.mcp_servers.remove(name).is_none() {
            return Ok(false);
        }
        self.save_config(cfg).await?;
        Ok(true)
    }

    /// Kill every running server and clear the tool cache.
    async fn stop_all(&self) {
        let mut servers = self.servers.write().await;
        for (_, srv) in servers.drain() {
            let mut s = srv.lock().await;
            let _ = s.child.kill().await;
        }
        self.tools_cache.write().await.clear();
    }

    /// Ensure the named server is running (spawn + handshake if needed).
    async fn ensure_running(
        &self,
        name: &str,
        cfg: &McpServerConfig,
    ) -> Result<Arc<Mutex<RunningServer>>, ToolError> {
        // Fast path: already running.
        if let Some(srv) = self.servers.read().await.get(name) {
            if srv.lock().await.is_alive() {
                return Ok(srv.clone());
            }
        }
        // Slow path: spawn.
        let running = spawn_server(cfg).await.map_err(|e| {
            ToolError::Other(format!("mcp: server '{name}' failed to start: {e}"))
        })?;
        let arc = Arc::new(Mutex::new(running));
        self.servers.write().await.insert(name.to_string(), arc.clone());
        Ok(arc)
    }

    /// (Re)list every enabled server's tools into the cache. Failures are
    /// recorded per server; one bad server never blocks the others.
    pub async fn refresh(&self) -> Result<usize, ToolError> {
        let _guard = self.refresh_lock.lock().await;
        let cfg = self.config.read().await.clone();
        let mut defs: Vec<McpToolDef> = Vec::new();
        let mut errors: HashMap<String, String> = HashMap::new();
        let mut seen: HashMap<String, usize> = HashMap::new();

        for (name, srv_cfg) in &cfg.mcp_servers {
            if srv_cfg.disabled {
                continue;
            }
            let running = match self.ensure_running(name, srv_cfg).await {
                Ok(r) => r,
                Err(e) => {
                    errors.insert(name.clone(), e.to_string());
                    continue;
                }
            };
            let result = {
                let mut s = running.lock().await;
                s.rpc("tools/list", json!({}), HANDSHAKE_TIMEOUT).await
            };
            let result = match result {
                Ok(r) => r,
                Err(e) => {
                    errors.insert(name.clone(), e.to_string());
                    continue;
                }
            };
            let tools = result
                .get("tools")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for t in tools {
                let tool_name = t.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                if tool_name.is_empty() {
                    continue;
                }
                let mut boom_name = boom_tool_name(name, &tool_name);
                // Dedupe collisions (`mcp_a_b-c` vs `mcp_a_b_c`).
                if let Some(n) = seen.get(&boom_name) {
                    boom_name = format!("{boom_name}_{}", n + 1);
                }
                *seen.entry(boom_name.clone()).or_insert(0) += 1;
                let description = t
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let mut schema = t.get("inputSchema").cloned().unwrap_or(json!({}));
                // Guarantee a valid object schema for the model.
                if !schema.is_object() {
                    schema = json!({"type": "object"});
                } else if schema.get("type").is_none() {
                    schema["type"] = json!("object");
                }
                defs.push(McpToolDef {
                    boom_name,
                    server: name.clone(),
                    tool: tool_name.clone(),
                    description: if description.is_empty() {
                        format!("MCP tool '{tool_name}' from server '{name}'")
                    } else {
                        format!("[mcp:{name}] {description}")
                    },
                    input_schema: schema,
                });
            }
        }

        defs.sort_by(|a, b| a.boom_name.cmp(&b.boom_name));
        *self.tools_cache.write().await = defs.clone();
        *self.last_error.write().await = errors;
        Ok(defs.len())
    }

    /// Cached tool definitions (no I/O).
    pub fn cached_tools(&self) -> Vec<McpToolDef> {
        // Sync access: the cache is only written under refresh_lock.
        // Use try_read to stay sync-safe; fall back to empty on contention.
        self.tools_cache.try_read().map(|g| g.clone()).unwrap_or_default()
    }

    /// Look up one cached tool by its Boom name.
    pub fn get_tool_def(&self, boom_name: &str) -> Option<McpToolDef> {
        self.tools_cache
            .try_read()
            .ok()?
            .iter()
            .find(|d| d.boom_name == boom_name)
            .cloned()
    }

    /// Call an MCP tool, spawning its server on demand.
    pub async fn call_tool(
        &self,
        server: &str,
        tool: &str,
        args: Value,
    ) -> Result<Value, ToolError> {
        let cfg = self.config.read().await.clone();
        let srv_cfg = cfg.mcp_servers.get(server).ok_or_else(|| {
            ToolError::NotFound(format!("mcp: unknown server '{server}'"))
        })?;
        if srv_cfg.disabled {
            return Err(ToolError::Blocked(format!(
                "mcp: server '{server}' is disabled"
            )));
        }
        let running = self.ensure_running(server, srv_cfg).await?;
        let arguments = if args.is_null() { json!({}) } else { args };
        let result = {
            let mut s = running.lock().await;
            s.rpc(
                "tools/call",
                json!({"name": tool, "arguments": arguments}),
                CALL_TIMEOUT,
            )
            .await?
        };
        mcp_result_to_json(&result)
    }

    /// Per-server status for the API/UI.
    pub async fn statuses(&self) -> Vec<McpServerStatus> {
        let cfg = self.config.read().await.clone();
        let servers = self.servers.read().await;
        let errors = self.last_error.read().await;
        let cache = self.tools_cache.read().await;
        let mut out: Vec<McpServerStatus> = Vec::new();
        for (name, srv_cfg) in &cfg.mcp_servers {
            let running = match servers.get(name) {
                Some(s) => s.lock().await.is_alive(),
                None => false,
            };
            let tool_count = cache.iter().filter(|d| &d.server == name).count();
            let mut env_keys: Vec<String> = srv_cfg.env.keys().cloned().collect();
            env_keys.sort();
            out.push(McpServerStatus {
                name: name.clone(),
                command: srv_cfg.command.clone(),
                args: srv_cfg.args.clone(),
                env_keys,
                disabled: srv_cfg.disabled,
                running,
                tool_count,
                error: errors.get(name).cloned(),
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Portable Node.js runtime status (for the one-click installer UI).
    pub async fn node_status(&self) -> NodeStatus {
        let st = self.node_install.read().await;
        NodeStatus {
            installed: node_runtime::node_exe_path().is_some(),
            installing: st.installing,
            progress_pct: st.progress_pct,
            error: st.error.clone(),
            version: node_runtime::NODE_VERSION.to_string(),
        }
    }

    /// Start the one-click Node.js install in the background.
    /// Returns `false` when an install is already running.
    pub async fn install_node(self: &Arc<Self>) -> bool {
        {
            let mut st = self.node_install.write().await;
            if st.installing {
                return false;
            }
            if node_runtime::node_exe_path().is_some() {
                return true; // already installed
            }
            st.installing = true;
            st.progress_pct = Some(0.0);
            st.error = None;
        }
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let progress_this = Arc::clone(&this);
            let result = node_runtime::install_node_runtime(move |pct| {
                // Progress callback: best-effort sync write.
                if let Ok(mut st) = progress_this.node_install.try_write() {
                    st.progress_pct = Some(pct);
                }
            })
            .await;
            let mut st = this.node_install.write().await;
            st.installing = false;
            match result {
                Ok(_) => {
                    st.progress_pct = Some(100.0);
                    st.error = None;
                    // New runtime available — refresh MCP tools in case a
                    // server was waiting on node.
                    let bg = Arc::clone(&this);
                    tokio::spawn(async move {
                        let _ = bg.refresh().await;
                    });
                }
                Err(e) => {
                    st.error = Some(e.to_string());
                    st.progress_pct = None;
                }
            }
        });
        true
    }
}

/// Portable Node.js runtime status snapshot.
#[derive(Clone, Debug, serde::Serialize)]
pub struct NodeStatus {
    pub installed: bool,
    pub installing: bool,
    pub progress_pct: Option<f32>,
    pub error: Option<String>,
    pub version: String,
}

/// Convert an MCP `tools/call` result into plain JSON for the model.
fn mcp_result_to_json(result: &Value) -> Result<Value, ToolError> {
    if result.get("isError").and_then(Value::as_bool).unwrap_or(false) {
        let msg = result
            .get("content")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|i| i.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "mcp tool reported an error".to_string());
        return Err(ToolError::Other(format!("mcp: {msg}")));
    }
    let items = result
        .get("content")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut texts: Vec<String> = Vec::new();
    let mut others: Vec<Value> = Vec::new();
    for item in items {
        match item.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = item.get("text").and_then(Value::as_str) {
                    texts.push(t.to_string());
                }
            }
            // Binary blobs (image/audio) can't go back to the model as
            // text; report their presence honestly.
            Some(kind) => others.push(json!({"type": kind, "note": "binary content omitted"})),
            None => {}
        }
    }
    for o in others {
        texts.push(serde_json::to_string(&o).unwrap_or_default());
    }
    if texts.is_empty() {
        return Ok(json!({"ok": true}));
    }
    if texts.len() == 1 {
        // If the single text is JSON, hand the model parsed JSON.
        let t = texts.into_iter().next().unwrap();
        if let Ok(v) = serde_json::from_str::<Value>(&t) {
            return Ok(v);
        }
        return Ok(Value::String(t));
    }
    Ok(Value::String(texts.join("\n\n")))
}

/// A single MCP tool as a native [`Tool`].
pub struct McpTool {
    manager: Arc<McpManager>,
    def: McpToolDef,
}

impl McpTool {
    pub fn new(manager: Arc<McpManager>, def: McpToolDef) -> Self {
        Self { manager, def }
    }
}

#[async_trait::async_trait]
impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.def.boom_name
    }

    fn description(&self) -> &str {
        &self.def.description
    }

    fn schema(&self) -> Value {
        self.def.input_schema.clone()
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        self.manager
            .call_tool(&self.def.server, &self.def.tool, args)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boom_tool_name_sanitizes() {
        assert_eq!(boom_tool_name("github", "create_issue"), "mcp_github_create_issue");
        assert_eq!(boom_tool_name("My Server", "do-thing!"), "mcp_my_server_do_thing_");
    }

    #[test]
    fn config_roundtrip() {
        let cfg = McpConfig {
            mcp_servers: [(
                "demo".to_string(),
                McpServerConfig {
                    command: "npx".to_string(),
                    args: vec!["-y".to_string(), "srv".to_string()],
                    env: [("K".to_string(), "V".to_string())].into_iter().collect(),
                    disabled: false,
                },
            )]
            .into_iter()
            .collect(),
        };
        let text = serde_json::to_string(&cfg).unwrap();
        let back: McpConfig = serde_json::from_str(&text).unwrap();
        assert_eq!(back.mcp_servers["demo"].command, "npx");
        assert_eq!(back.mcp_servers["demo"].env["K"], "V");
    }

    #[test]
    fn mcp_result_text_json_parsed() {
        let r = json!({"content": [{"type": "text", "text": "{\"a\":1}"}]});
        assert_eq!(
            mcp_result_to_json(&r).unwrap(),
            json!({"a": 1}),
            "single JSON text becomes parsed JSON"
        );
    }

    #[test]
    fn mcp_result_error_becomes_tool_error() {
        let r = json!({"content": [{"type": "text", "text": "boom"}], "isError": true});
        assert!(mcp_result_to_json(&r).is_err());
    }

    #[test]
    fn mcp_result_binary_noted() {
        let r = json!({"content": [{"type": "image", "data": "abc", "mimeType": "image/png"}]});
        let v = mcp_result_to_json(&r).unwrap();
        // Single JSON text is returned parsed.
        assert_eq!(v["note"], "binary content omitted");
        assert_eq!(v["type"], "image");
    }

    /// Full stack: manager → refresh → ToolRegistry → dispatch.
    #[tokio::test]
    async fn registry_serves_mcp_tools_after_refresh() {
        let mgr = McpManager::new();
        let script = r#"python3 -c "
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    req = json.loads(line)
    rid = req.get('id')
    method = req.get('method')
    if method == 'initialize':
        res = {'result': {'protocolVersion': '2024-11-05', 'capabilities': {}, 'serverInfo': {'name': 'fake'}}}
    elif method == 'tools/list':
        res = {'result': {'tools': [{'name': 'echo', 'description': 'echoes', 'inputSchema': {'type': 'object', 'properties': {'text': {'type': 'string'}}}}]}}
    elif method == 'tools/call':
        txt = req['params']['arguments'].get('text', '')
        res = {'result': {'content': [{'type': 'text', 'text': 'echo:' + str(txt)}]}}
    else:
        res = {'result': {}}
    if rid is not None: res['id'] = rid
    res['jsonrpc'] = '2.0'
    sys.stdout.write(json.dumps(res) + '\n'); sys.stdout.flush()
""#;
        mgr.set_config_for_test(McpConfig {
            mcp_servers: [(
                "fake".to_string(),
                McpServerConfig {
                    command: "sh".to_string(),
                    args: vec!["-c".to_string(), script.to_string()],
                    env: HashMap::new(),
                    disabled: false,
                },
            )]
            .into_iter()
            .collect(),
        })
        .await;
        let n = mgr.refresh().await.expect("refresh");
        assert_eq!(n, 1);

        // Registry integration.
        let mut reg = super::super::ToolRegistry::with_builtins();
        assert!(!reg.tool_names().contains(&"mcp_fake_echo".to_string()));
        reg.set_mcp_manager(mgr.clone());
        assert!(reg.tool_names().contains(&"mcp_fake_echo".to_string()));
        let defs = reg.function_definitions();
        assert!(defs.iter().any(|d| d["name"] == "mcp_fake_echo"));

        // Dispatch through the registry hits the live subprocess.
        let out = reg
            .dispatch("mcp_fake_echo", json!({"text": "hello"}))
            .await;
        assert_eq!(out, json!("echo:hello"), "unexpected dispatch output: {out}");

        // Statuses report the running server.
        let statuses = mgr.statuses().await;
        assert_eq!(statuses.len(), 1);
        assert!(statuses[0].running);
        assert_eq!(statuses[0].tool_count, 1);
    }

    /// Spawn a fake MCP server (a tiny shell loop) and run initialize +
    /// tools/list + tools/call against it end to end.
    #[tokio::test]
    async fn fake_server_roundtrip() {
        // The fake server: reads one JSON-RPC line, answers matching ids.
        let script = r#"python3 -c "
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    req = json.loads(line)
    rid = req.get('id')
    method = req.get('method')
    if method == 'initialize':
        res = {'result': {'protocolVersion': '2024-11-05', 'capabilities': {}, 'serverInfo': {'name': 'fake'}}}
    elif method == 'tools/list':
        res = {'result': {'tools': [{'name': 'echo', 'description': 'echoes', 'inputSchema': {'type': 'object', 'properties': {'text': {'type': 'string'}}}}]}}
    elif method == 'tools/call':
        txt = req['params']['arguments'].get('text', '')
        res = {'result': {'content': [{'type': 'text', 'text': 'echo:' + str(txt)}]}}
    else:
        res = {'result': {}}
    if rid is not None: res['id'] = rid
    res['jsonrpc'] = '2.0'
    sys.stdout.write(json.dumps(res) + '\n'); sys.stdout.flush()
""#;
        let cfg = McpServerConfig {
            command: "sh".to_string(),
            args: vec!["-c".to_string(), script.to_string()],
            env: HashMap::new(),
            disabled: false,
        };
        let mut srv = spawn_server(&cfg).await.expect("spawn fake server");
        let listed = srv
            .rpc("tools/list", json!({}), Duration::from_secs(10))
            .await
            .expect("tools/list");
        assert_eq!(listed["tools"][0]["name"], "echo");
        let called = srv
            .rpc(
                "tools/call",
                json!({"name": "echo", "arguments": {"text": "hi"}}),
                Duration::from_secs(10),
            )
            .await
            .expect("tools/call");
        assert_eq!(called["content"][0]["text"], "echo:hi");
        let _ = srv.child.kill().await;
    }
}
