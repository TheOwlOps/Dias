//! `cua_computer` — Native integration with **Cua** (`trycua/cua`) for
//! isolated OS VM / Docker sandbox computer use.
//!
//! Automatically speaks BOTH Cua server protocols:
//! 1. **Modern `cua-spacesd` (default in `trycua/cua-xfce:latest`, port `3211`)**:
//!    `GET /health` (204) + Streamable HTTP MCP at `POST /mcp` authenticated with
//!    `Authorization: Bearer <CUA_ENV_TOKEN>` and `Mcp-Session-Id`.
//! 2. **Legacy `cua-computer-server` (`python -m computer_server`, port `8000`)**:
//!    `GET /status` + `POST /cmd` (`{"command": ..., "params": ...}`) with
//!    optional `X-API-Key` / `X-Container-Name` headers.
//!
//! Security boundaries:
//! - Endpoint configuration lives exclusively in owner-controlled
//!   `$DIAS_HOME/cua.json` (or `$DIAS_CUA_URL`); model tool calls CANNOT supply
//!   arbitrary remote hosts (prevents SSRF pivoting).
//! - Honors the global Desktop Emergency Kill-Switch (`desktop::is_desktop_paused`).
//! - Outputs from `run_command` and `clipboard` pass through Dias's secret shield.
//! - Each bot's Docker sandbox container is namespaced (`dias-cua-<bot_id>`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::process::Command;

use super::browser::current_bot_id;
use super::desktop::{is_desktop_paused, parse_screen_coord};
use super::{hide_console_window, now_millis, opt_str, opt_u64, which_in_path, Tool, ToolError};
use crate::server::state::dias_home_dir;

pub const DEFAULT_CUA_ENDPOINT: &str = "http://127.0.0.1:3211";
pub const DEFAULT_CUA_DOCKER_IMAGE: &str = "trycua/cua-xfce:latest";
const MAX_CUA_SCREENSHOTS_PER_BOT: usize = 20;
const CUA_HTTP_TIMEOUT_SECS: u64 = 30;
const MAX_OUTPUT_CHARS: usize = 24_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CuaConfig {
    #[serde(default = "default_endpoint")]
    pub endpoint: String,
    #[serde(default = "default_image")]
    pub docker_image: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vnc_url: Option<String>,
}

fn default_endpoint() -> String {
    DEFAULT_CUA_ENDPOINT.to_string()
}

fn default_image() -> String {
    DEFAULT_CUA_DOCKER_IMAGE.to_string()
}

impl Default for CuaConfig {
    fn default() -> Self {
        Self {
            endpoint: default_endpoint(),
            docker_image: default_image(),
            container_name: None,
            api_key: None,
            vnc_url: None,
        }
    }
}

pub fn cua_config_path_at(home: &Path) -> PathBuf {
    home.join("cua.json")
}

pub fn load_cua_config_at(home: &Path) -> CuaConfig {
    let mut cfg: CuaConfig = std::fs::read_to_string(cua_config_path_at(home))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if let Ok(env_url) = std::env::var("DIAS_CUA_URL") {
        let trimmed = env_url.trim();
        if !trimmed.is_empty() {
            cfg.endpoint = trimmed.to_string();
        }
    }
    if cfg.endpoint.trim().is_empty() {
        cfg.endpoint = default_endpoint();
    }
    if cfg.docker_image.trim().is_empty() {
        cfg.docker_image = default_image();
    }
    cfg
}

pub fn save_cua_config_at(home: &Path, patch: &Value) -> Result<CuaConfig, String> {
    let obj = patch
        .as_object()
        .ok_or_else(|| "cua config payload must be a JSON object".to_string())?;
    let mut cfg = load_cua_config_at(home);
    if let Some(ep) = obj.get("endpoint").and_then(Value::as_str) {
        let t = ep.trim().trim_end_matches('/');
        if !t.starts_with("http://") && !t.starts_with("https://") {
            return Err("endpoint must start with http:// or https://".to_string());
        }
        cfg.endpoint = t.to_string();
    }
    if let Some(img) = obj.get("docker_image").and_then(Value::as_str) {
        let t = img.trim();
        if !t.is_empty() {
            cfg.docker_image = t.to_string();
        }
    }
    if let Some(v) = obj.get("container_name") {
        cfg.container_name = v
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
    }
    if let Some(v) = obj.get("api_key") {
        cfg.api_key = v
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
    }
    if let Some(v) = obj.get("vnc_url") {
        if v.is_null() {
            cfg.vnc_url = None;
        } else if let Some(s) = v.as_str() {
            let t = s.trim();
            if t.is_empty() {
                cfg.vnc_url = None;
            } else if t.starts_with("http://") || t.starts_with("https://") {
                cfg.vnc_url = Some(t.to_string());
            } else {
                return Err("vnc_url must start with http:// or https://".to_string());
            }
        }
    }
    let path = cua_config_path_at(home);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let body = serde_json::to_string_pretty(&cfg).map_err(|e| format!("encode: {e}"))?;
    std::fs::write(&path, body).map_err(|e| format!("write: {e}"))?;
    invalidate_cua_session(&cfg.endpoint);
    Ok(cfg)
}

/// Safe public view of CuaConfig for UI/API (never echoes raw `api_key`).
pub fn cua_config_public_view(cfg: &CuaConfig) -> Value {
    json!({
        "endpoint": cfg.endpoint,
        "docker_image": cfg.docker_image,
        "container_name": cfg.container_name,
        "has_api_key": cfg.api_key.as_deref().map(|s| !s.is_empty()).unwrap_or(false),
        "vnc_url": cfg.vnc_url,
    })
}

fn safe_bot_slug(bot_id: &str) -> String {
    let s: String = bot_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    if s.is_empty() { "default".to_string() } else { s }
}

fn docker_container_name(bot_id: &str) -> String {
    format!("dias-cua-{}", safe_bot_slug(bot_id))
}

fn cua_screenshot_dir(home: &Path, bot_id: &str) -> PathBuf {
    home.join("bots").join(safe_bot_slug(bot_id)).join("screenshots")
}

fn prune_cua_screenshots(dir: &Path, keep: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, SystemTime)> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("cua_") && n.ends_with(".png"))
                .unwrap_or(false)
        })
        .map(|p| {
            let mtime = std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            (p, mtime)
        })
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort_by_key(|(_, ts)| *ts);
    let drop_n = files.len() - keep;
    for (p, _) in files.into_iter().take(drop_n) {
        let _ = std::fs::remove_file(p);
    }
}

// ---------------------------------------------------------------------------
// Dual-protocol transport: cua-spacesd (/mcp) + legacy computer-server (/cmd)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CuaProtocol {
    SpacesdMcp,
    LegacyCmd,
}

#[derive(Debug, Clone, Default)]
struct CuaCachedSession {
    protocol: Option<CuaProtocol>,
    mcp_session_id: Option<String>,
}

static CUA_HTTP: LazyLock<reqwest::Client> = LazyLock::new(reqwest::Client::new);
static CUA_SESSION_CACHE: LazyLock<Mutex<HashMap<(String, String), CuaCachedSession>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn cua_cache_key(cfg: &CuaConfig) -> (String, String) {
    (
        cfg.endpoint.trim_end_matches('/').to_string(),
        cfg.api_key.clone().unwrap_or_default(),
    )
}

fn invalidate_cua_session(endpoint: &str) {
    let base = endpoint.trim_end_matches('/');
    let mut cache = CUA_SESSION_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|(ep, _), _| ep != base);
}

async fn detect_protocol(cfg: &CuaConfig) -> CuaProtocol {
    let base = cfg.endpoint.trim_end_matches('/');
    if base.ends_with("/mcp") {
        return CuaProtocol::SpacesdMcp;
    }
    let key = cua_cache_key(cfg);
    if let Some(proto) = CUA_SESSION_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .and_then(|s| s.protocol)
    {
        return proto;
    }
    let detected = if let Ok(r) = CUA_HTTP
        .get(format!("{base}/health"))
        .timeout(Duration::from_secs(3))
        .send()
        .await
    {
        if r.status().as_u16() == 204 {
            CuaProtocol::SpacesdMcp
        } else {
            CuaProtocol::LegacyCmd
        }
    } else {
        CuaProtocol::LegacyCmd
    };
    CUA_SESSION_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(key)
        .or_default()
        .protocol = Some(detected);
    detected
}

fn parse_mcp_body(raw: &str) -> Result<Value, ToolError> {
    let trimmed = raw.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Ok(v);
    }
    // SSE streamable HTTP fallback (`data: {...}`)
    for line in trimmed.lines().rev() {
        if let Some(json_part) = line.strip_prefix("data:") {
            if let Ok(v) = serde_json::from_str::<Value>(json_part.trim()) {
                return Ok(v);
            }
        }
    }
    Err(ToolError::Http(format!(
        "unparseable cua-spacesd /mcp response: {}",
        trimmed.chars().take(300).collect::<String>()
    )))
}

async fn initialize_spacesd_session(
    mcp_url: &str,
    token: &str,
    timeout: Duration,
) -> Result<Option<String>, ToolError> {
    let mut init_req = CUA_HTTP
        .post(mcp_url)
        .timeout(timeout)
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "dias", "version": "0.1" }
            }
        }));
    if !token.is_empty() {
        init_req = init_req.header("Authorization", format!("Bearer {token}"));
    }
    let init_resp = init_req.send().await.map_err(|e| {
        ToolError::Http(format!("cannot reach cua-spacesd at {mcp_url}: {e}"))
    })?;
    if !init_resp.status().is_success() {
        let st = init_resp.status();
        let body = init_resp.text().await.unwrap_or_default();
        return Err(ToolError::Http(format!(
            "cua-spacesd MCP initialize failed (HTTP {st}): {}",
            body.chars().take(300).collect::<String>()
        )));
    }
    Ok(init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(String::from))
}

/// Call one MCP tool on `cua-spacesd` (`POST <endpoint>/mcp`), reusing the cached
/// `Mcp-Session-Id` across actions and transparently re-initializing once if stale.
pub(crate) async fn call_spacesd_mcp(
    cfg: &CuaConfig,
    tool_name: &str,
    arguments: Value,
) -> Result<Value, ToolError> {
    let base = cfg.endpoint.trim_end_matches('/');
    let mcp_url = if base.ends_with("/mcp") {
        base.to_string()
    } else {
        format!("{base}/mcp")
    };
    let timeout = Duration::from_secs(CUA_HTTP_TIMEOUT_SECS);
    let token = cfg.api_key.as_deref().unwrap_or("");
    let key = cua_cache_key(cfg);

    let mut sid = CUA_SESSION_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .and_then(|s| s.mcp_session_id.clone());

    for attempt in 0..2 {
        if sid.is_none() {
            sid = initialize_spacesd_session(&mcp_url, token, timeout).await?;
            let mut cache = CUA_SESSION_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let entry = cache.entry(key.clone()).or_default();
            entry.protocol = Some(CuaProtocol::SpacesdMcp);
            entry.mcp_session_id = sid.clone();
        }

        let mut call_req = CUA_HTTP
            .post(&mcp_url)
            .timeout(timeout)
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": tool_name,
                    "arguments": arguments,
                }
            }));
        if !token.is_empty() {
            call_req = call_req.header("Authorization", format!("Bearer {token}"));
        }
        if let Some(s) = &sid {
            call_req = call_req.header("Mcp-Session-Id", s);
        }
        let call_resp = match call_req.send().await {
            Ok(r) => r,
            Err(e) if attempt == 0 => {
                invalidate_cua_session(base);
                sid = None;
                continue;
            }
            Err(e) => {
                return Err(ToolError::Http(format!(
                    "cua-spacesd MCP call '{tool_name}' failed: {e}"
                )));
            }
        };
        let st = call_resp.status();
        let body = call_resp
            .text()
            .await
            .map_err(|e| ToolError::Http(format!("cua-spacesd response read: {e}")))?;

        // Stale/expired MCP session (e.g. after VM restart): clear cache and retry once.
        if attempt == 0 && matches!(st.as_u16(), 400 | 401 | 404 | 410) {
            invalidate_cua_session(base);
            sid = None;
            continue;
        }
        if !st.is_success() {
            return Err(ToolError::Http(format!(
                "cua-spacesd '{tool_name}' HTTP {st}: {}",
                body.chars().take(400).collect::<String>()
            )));
        }
        let doc = parse_mcp_body(&body)?;
        if let Some(err) = doc.get("error") {
            return Err(ToolError::Other(format!("cua-spacesd error: {err}")));
        }
        let result = doc.get("result").cloned().unwrap_or(doc);
        if result.get("isError").and_then(Value::as_bool) == Some(true) {
            let msg = result
                .get("content")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|x| x.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("tool returned isError=true");
            return Err(ToolError::Other(format!("cua-spacesd {tool_name}: {msg}")));
        }
        return Ok(result);
    }

    Err(ToolError::Http(format!(
        "cua-spacesd MCP call '{tool_name}' failed after session retry"
    )))
}

/// Send one command to legacy `cua-computer-server` via `POST <endpoint>/cmd`.
pub(crate) async fn send_cua_cmd(
    cfg: &CuaConfig,
    command: &str,
    params: Value,
) -> Result<Value, ToolError> {
    let base = cfg.endpoint.trim_end_matches('/');
    let url = format!("{base}/cmd");

    let mut req = CUA_HTTP
        .post(&url)
        .timeout(Duration::from_secs(CUA_HTTP_TIMEOUT_SECS))
        .json(&json!({
            "command": command,
            "params": params,
        }));
    if let Some(key) = cfg.api_key.as_deref().filter(|s| !s.is_empty()) {
        req = req.header("X-API-Key", key);
    }
    if let Some(cname) = cfg.container_name.as_deref().filter(|s| !s.is_empty()) {
        req = req.header("X-Container-Name", cname);
    }

    let resp = req.send().await.map_err(|e| {
        ToolError::Http(format!(
            "cannot reach Cua server at {base} (start via action='start_sandbox' or `python -m computer_server`): {e}"
        ))
    })?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| ToolError::Http(format!("cua response read: {e}")))?;
    if !status.is_success() {
        return Err(ToolError::Http(format!(
            "cua-computer-server returned HTTP {status}: {}",
            text.chars().take(500).collect::<String>()
        )));
    }
    let parsed: Value = serde_json::from_str(&text)
        .unwrap_or_else(|_| json!({ "success": true, "raw": text }));
    if parsed.get("success").and_then(Value::as_bool) == Some(false) {
        let msg = parsed
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("cua command returned success=false");
        return Err(ToolError::Other(format!("cua {command} failed: {msg}")));
    }
    Ok(parsed)
}

/// Probe whether Cua (`cua-spacesd` `/health` or legacy `computer-server` `/status`) is reachable.
pub async fn probe_cua_status(cfg: &CuaConfig) -> Value {
    let base = cfg.endpoint.trim_end_matches('/');
    let mut reachable = false;
    let mut protocol = "unknown";
    let probe_timeout = Duration::from_secs(3);
    if let Ok(r) = CUA_HTTP.get(format!("{base}/health")).timeout(probe_timeout).send().await {
        if r.status().as_u16() == 204 || r.status().is_success() {
            reachable = true;
            protocol = "cua-spacesd/mcp";
        }
    }
    if !reachable {
        if let Ok(r) = CUA_HTTP.get(format!("{base}/status")).timeout(probe_timeout).send().await {
            if r.status().is_success() {
                reachable = true;
                protocol = "computer-server/cmd";
            }
        }
    }
    json!({
        "reachable": reachable,
        "protocol": protocol,
        "docker_available": which_docker(),
        "config": cua_config_public_view(cfg),
    })
}

fn which_docker() -> bool {
    which_in_path("docker")
}

/// Start an isolated Cua Docker sandbox (`trycua/cua-xfce:latest` by default)
/// running `cua-spacesd` on `127.0.0.1:<port>:3211` + noVNC on `127.0.0.1:<vnc_port>:6901`
/// with a freshly generated `CUA_ENV_TOKEN`.
pub async fn start_cua_docker_sandbox(
    bot_id: &str,
    image: &str,
    port: u16,
    vnc_port: u16,
) -> Result<(Value, String), ToolError> {
    if !which_docker() {
        return Err(ToolError::Other(
            "Docker CLI not found on PATH. Install Docker Desktop (or run `python -m computer_server` directly).".into(),
        ));
    }
    let cname = docker_container_name(bot_id);
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let mut rm = Command::new("docker");
    hide_console_window(&mut rm);
    let _ = rm.args(["rm", "-f", &cname]).output().await;

    let mut cmd = Command::new("docker");
    hide_console_window(&mut cmd);
    cmd.args([
        "run",
        "-d",
        "--name",
        &cname,
        "--shm-size=2g",
        "-e",
        &format!("CUA_ENV_TOKEN={token}"),
        "-p",
        &format!("127.0.0.1:{port}:3211"),
        "-p",
        &format!("127.0.0.1:{vnc_port}:6901"),
        image,
    ]);
    let out = tokio::time::timeout(Duration::from_secs(60), cmd.output())
        .await
        .map_err(|_| ToolError::Timeout(60))?
        .map_err(|e| ToolError::Other(format!("docker run failed: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(ToolError::Other(format!(
            "failed to start Cua Docker sandbox '{image}': {stderr}"
        )));
    }
    let container_id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let info = json!({
        "started": true,
        "container_name": cname,
        "container_id": container_id.chars().take(12).collect::<String>(),
        "image": image,
        "endpoint": format!("http://127.0.0.1:{port}"),
        "vnc_url": format!("http://127.0.0.1:{vnc_port}/vnc.html?autoconnect=true&resize=scale"),
    });
    Ok((info, token))
}

pub async fn stop_cua_docker_sandbox(bot_id: &str) -> Result<Value, ToolError> {
    if !which_docker() {
        return Err(ToolError::Other("Docker CLI not found on PATH.".into()));
    }
    let cname = docker_container_name(bot_id);
    let mut cmd = Command::new("docker");
    hide_console_window(&mut cmd);
    cmd.args(["rm", "-f", &cname]);
    let out = tokio::time::timeout(Duration::from_secs(20), cmd.output())
        .await
        .map_err(|_| ToolError::Timeout(20))?
        .map_err(|e| ToolError::Other(format!("docker rm failed: {e}")))?;
    Ok(json!({
        "stopped": out.status.success(),
        "container_name": cname,
    }))
}

fn extract_mcp_image_b64(res: &Value) -> Option<String> {
    let arr = res.get("content")?.as_array()?;
    for item in arr {
        if item.get("type").and_then(Value::as_str) == Some("image") {
            if let Some(d) = item.get("data").and_then(Value::as_str) {
                return Some(d.to_string());
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Tool implementation: `cua_computer`
// ---------------------------------------------------------------------------

pub struct CuaComputer;

#[async_trait]
impl Tool for CuaComputer {
    fn name(&self) -> &str {
        "cua_computer"
    }

    fn description(&self) -> &str {
        "Drive an isolated **Cua** (`trycua/cua`) OS sandbox VM or Docker container (Linux XFCE \
         `trycua/cua-xfce:latest` via `cua-spacesd` `/mcp` on port 3211, or legacy \
         `cua-computer-server` `/cmd` on port 8000) without touching the owner's host desktop. \
         Configure the endpoint in Desktop Control (`$DIAS_HOME/cua.json`) or launch a Docker \
         sandbox via `action: \"start_sandbox\"`. Actions: `status`, `start_sandbox`, \
         `stop_sandbox`, `screenshot` (with optional Vision `question`), `accessibility_tree`, \
         `click` (`button`: left|right|double), `move`, `drag`, `scroll`, `type`, `hotkey`, \
         `run_command`, `clipboard`, `open`. Obeys the global Desktop Emergency Kill-Switch."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": [
                        "status",
                        "start_sandbox",
                        "stop_sandbox",
                        "screenshot",
                        "accessibility_tree",
                        "click",
                        "move",
                        "drag",
                        "scroll",
                        "type",
                        "hotkey",
                        "run_command",
                        "clipboard",
                        "open"
                    ],
                    "description": "Cua sandbox operation to execute."
                },
                "x": { "type": "integer", "description": "Screen X coordinate (click/move/scroll)." },
                "y": { "type": "integer", "description": "Screen Y coordinate (click/move/scroll)." },
                "from_x": { "type": "integer", "description": "Drag start X." },
                "from_y": { "type": "integer", "description": "Drag start Y." },
                "to_x": { "type": "integer", "description": "Drag end X." },
                "to_y": { "type": "integer", "description": "Drag end Y." },
                "button": {
                    "type": "string",
                    "enum": ["left", "right", "double"],
                    "description": "Mouse button for action='click' (default 'left')."
                },
                "clicks": { "type": "integer", "description": "Scroll amount (default 3)." },
                "direction": {
                    "type": "string",
                    "enum": ["up", "down"],
                    "description": "Scroll direction for action='scroll' (default 'down')."
                },
                "text": { "type": "string", "description": "Text to type or write to sandbox clipboard." },
                "keys": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Key names for action='hotkey' (e.g. ['ctrl', 'c'] or ['Return'])."
                },
                "command": { "type": "string", "description": "Shell command to execute inside the Cua sandbox (action='run_command')." },
                "target": { "type": "string", "description": "URL or application name for action='open'." },
                "clipboard_action": {
                    "type": "string",
                    "enum": ["read", "write"],
                    "description": "Clipboard op for action='clipboard' (default 'read')."
                },
                "question": { "type": "string", "description": "Optional Vision prompt to analyze the captured sandbox screenshot." },
                "image": { "type": "string", "description": "Optional Docker image for action='start_sandbox' (default from cua.json)." },
                "port": { "type": "integer", "description": "Local host port for cua-spacesd in start_sandbox (default 3211)." },
                "vnc_port": { "type": "integer", "description": "Local host port for noVNC viewer in start_sandbox (default 6901)." }
            },
            "required": ["action"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let home = dias_home_dir();
        let cfg = load_cua_config_at(&home);
        let bot_id = current_bot_id();
        execute_cua_with_config(&home, &cfg, &bot_id, args).await
    }
}

pub(crate) async fn execute_cua_with_config(
    home: &Path,
    cfg: &CuaConfig,
    bot_id: &str,
    args: Value,
) -> Result<Value, ToolError> {
    let action = opt_str(&args, "action", "").trim().to_lowercase();
    if action != "status" && action != "stop_sandbox" && is_desktop_paused() {
        return Err(ToolError::Blocked(
            "desktop/Cua control is paused by the owner's Emergency Kill-Switch.".into(),
        ));
    }

    match action.as_str() {
        "status" => Ok(probe_cua_status(cfg).await),
        "start_sandbox" => {
            let image = opt_str(&args, "image", &cfg.docker_image);
            let port = opt_u64(&args, "port", 3211).clamp(1024, 65535) as u16;
            let vnc_port = opt_u64(&args, "vnc_port", 6901).clamp(1024, 65535) as u16;
            let (res, token) = start_cua_docker_sandbox(bot_id, image, port, vnc_port).await?;
            let cname = docker_container_name(bot_id);
            let _ = save_cua_config_at(
                home,
                &json!({
                    "endpoint": format!("http://127.0.0.1:{port}"),
                    "docker_image": image,
                    "container_name": cname,
                    "api_key": token,
                    "vnc_url": res.get("vnc_url").cloned().unwrap_or(Value::Null),
                }),
            );
            Ok(res)
        }
        "stop_sandbox" => {
            let res = stop_cua_docker_sandbox(bot_id).await?;
            let _ = save_cua_config_at(home, &json!({ "vnc_url": null }));
            Ok(res)
        }
        "screenshot" => {
            let proto = detect_protocol(cfg).await;
            let b64 = match proto {
                CuaProtocol::SpacesdMcp => {
                    let res = call_spacesd_mcp(cfg, "get_desktop_state", json!({})).await?;
                    extract_mcp_image_b64(&res).ok_or_else(|| {
                        ToolError::Other("cua-spacesd get_desktop_state missing image data".into())
                    })?
                }
                CuaProtocol::LegacyCmd => {
                    let res = send_cua_cmd(cfg, "screenshot", json!({})).await?;
                    res.get("image_data")
                        .or_else(|| res.get("image"))
                        .or_else(|| res.get("data"))
                        .and_then(Value::as_str)
                        .map(String::from)
                        .ok_or_else(|| {
                            ToolError::Other("cua screenshot response missing `image_data` base64".into())
                        })?
                }
            };
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(&b64)
                .map_err(|e| ToolError::Other(format!("cua screenshot base64 decode: {e}")))?;
            let dir = cua_screenshot_dir(home, bot_id);
            std::fs::create_dir_all(&dir)?;
            let out_path = dir.join(format!("cua_{}.png", now_millis()));
            std::fs::write(&out_path, &bytes)?;
            prune_cua_screenshots(&dir, MAX_CUA_SCREENSHOTS_PER_BOT);

            let mut out = json!({
                "path": out_path.display().to_string(),
                "bytes": bytes.len(),
                "format": "png",
                "endpoint": cfg.endpoint,
            });
            let question = opt_str(&args, "question", "").trim();
            if !question.is_empty() {
                let analysis =
                    super::vision::analyze_image_bytes(&bytes, "image/png", question).await?;
                out["analysis"] = Value::String(analysis);
            }
            Ok(out)
        }
        "accessibility_tree" => {
            let proto = detect_protocol(cfg).await;
            let res = match proto {
                CuaProtocol::SpacesdMcp => {
                    call_spacesd_mcp(cfg, "get_accessibility_tree", json!({})).await?
                }
                CuaProtocol::LegacyCmd => {
                    send_cua_cmd(cfg, "get_accessibility_tree", json!({})).await?
                }
            };
            let raw = serde_json::to_string(&res).unwrap_or_default();
            if raw.chars().count() > MAX_OUTPUT_CHARS {
                Ok(json!({
                    "truncated": true,
                    "tree_excerpt": raw.chars().take(MAX_OUTPUT_CHARS).collect::<String>(),
                }))
            } else {
                Ok(res)
            }
        }
        "click" => {
            let x = parse_screen_coord(&args, "x")?;
            let y = parse_screen_coord(&args, "y")?;
            let button = opt_str(&args, "button", "left").trim().to_lowercase();
            let proto = detect_protocol(cfg).await;
            let (cmd_name, res) = match proto {
                CuaProtocol::SpacesdMcp => {
                    let tool = match button.as_str() {
                        "right" => "right_click",
                        "double" => "double_click",
                        _ => "click",
                    };
                    // cua-spacesd requires `scope: "desktop"` for bare screen coordinates.
                    let mut p = json!({ "x": x, "y": y, "scope": "desktop" });
                    if tool == "click" {
                        p["button"] = json!("left");
                    }
                    (tool, call_spacesd_mcp(cfg, tool, p).await?)
                }
                CuaProtocol::LegacyCmd => {
                    let cmd = match button.as_str() {
                        "right" => "right_click",
                        "double" => "double_click",
                        _ => "left_click",
                    };
                    (cmd, send_cua_cmd(cfg, cmd, json!({ "x": x, "y": y })).await?)
                }
            };
            Ok(json!({ "ok": true, "command": cmd_name, "x": x, "y": y, "response": res }))
        }
        "move" => {
            let x = parse_screen_coord(&args, "x")?;
            let y = parse_screen_coord(&args, "y")?;
            let res = match detect_protocol(cfg).await {
                CuaProtocol::SpacesdMcp => {
                    call_spacesd_mcp(cfg, "move_cursor", json!({ "x": x, "y": y, "scope": "desktop" })).await?
                }
                CuaProtocol::LegacyCmd => {
                    send_cua_cmd(cfg, "move_cursor", json!({ "x": x, "y": y })).await?
                }
            };
            Ok(json!({ "ok": true, "x": x, "y": y, "response": res }))
        }
        "drag" => {
            let fx = parse_screen_coord(&args, "from_x")?;
            let fy = parse_screen_coord(&args, "from_y")?;
            let tx = parse_screen_coord(&args, "to_x")?;
            let ty = parse_screen_coord(&args, "to_y")?;
            let res = match detect_protocol(cfg).await {
                CuaProtocol::SpacesdMcp => {
                    call_spacesd_mcp(
                        cfg,
                        "drag",
                        json!({ "from_x": fx, "from_y": fy, "to_x": tx, "to_y": ty, "scope": "desktop" }),
                    )
                    .await?
                }
                CuaProtocol::LegacyCmd => {
                    let _ = send_cua_cmd(cfg, "move_cursor", json!({ "x": fx, "y": fy })).await?;
                    send_cua_cmd(cfg, "drag_to", json!({ "x": tx, "y": ty, "button": "left" })).await?
                }
            };
            Ok(json!({ "ok": true, "from": [fx, fy], "to": [tx, ty], "response": res }))
        }
        "scroll" => {
            let clicks = opt_u64(&args, "clicks", 3).clamp(1, 30);
            let dir = opt_str(&args, "direction", "down").trim().to_lowercase();
            let res = match detect_protocol(cfg).await {
                CuaProtocol::SpacesdMcp => {
                    let mut p = json!({ "direction": dir, "amount": clicks, "scope": "desktop" });
                    if args.get("x").is_some() && args.get("y").is_some() {
                        p["x"] = json!(parse_screen_coord(&args, "x")?);
                        p["y"] = json!(parse_screen_coord(&args, "y")?);
                    }
                    call_spacesd_mcp(cfg, "scroll", p).await?
                }
                CuaProtocol::LegacyCmd => {
                    let cmd_name = if dir == "up" { "scroll_up" } else { "scroll_down" };
                    let mut params = json!({ "clicks": clicks });
                    if args.get("x").is_some() && args.get("y").is_some() {
                        params["x"] = json!(parse_screen_coord(&args, "x")?);
                        params["y"] = json!(parse_screen_coord(&args, "y")?);
                    }
                    send_cua_cmd(cfg, cmd_name, params).await?
                }
            };
            Ok(json!({ "ok": true, "direction": dir, "clicks": clicks, "response": res }))
        }
        "type" => {
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs("action='type' requires `text`".into()))?;
            let res = match detect_protocol(cfg).await {
                CuaProtocol::SpacesdMcp => {
                    call_spacesd_mcp(cfg, "type_text", json!({ "text": text, "scope": "desktop" })).await?
                }
                CuaProtocol::LegacyCmd => {
                    send_cua_cmd(cfg, "type_text", json!({ "text": text })).await?
                }
            };
            Ok(json!({ "ok": true, "chars": text.chars().count(), "response": res }))
        }
        "hotkey" => {
            let keys: Vec<String> = args
                .get("keys")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            if keys.is_empty() {
                return Err(ToolError::InvalidArgs(
                    "action='hotkey' requires non-empty `keys` array".into(),
                ));
            }
            let res = match detect_protocol(cfg).await {
                CuaProtocol::SpacesdMcp => {
                    if keys.len() == 1 {
                        call_spacesd_mcp(cfg, "press_key", json!({ "key": keys[0], "scope": "desktop" })).await?
                    } else {
                        call_spacesd_mcp(cfg, "hotkey", json!({ "keys": keys })).await?
                    }
                }
                CuaProtocol::LegacyCmd => {
                    if keys.len() == 1 {
                        send_cua_cmd(cfg, "press_key", json!({ "key": keys[0] })).await?
                    } else {
                        send_cua_cmd(cfg, "hotkey", json!({ "keys": keys })).await?
                    }
                }
            };
            Ok(json!({ "ok": true, "keys": keys, "response": res }))
        }
        "run_command" => {
            let command = args
                .get("command")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ToolError::InvalidArgs("action='run_command' requires `command`".into()))?;
            let shield = crate::security::secret_shield::shield();
            match detect_protocol(cfg).await {
                CuaProtocol::SpacesdMcp => {
                    // cua-spacesd intentionally separates GUI driver from shell; run via `docker exec`
                    // when backed by a local managed Cua Docker container.
                    let cname = cfg
                        .container_name
                        .clone()
                        .unwrap_or_else(|| docker_container_name(bot_id));
                    if !which_docker() {
                        return Err(ToolError::Other(
                            "cua-spacesd does not expose a shell MCP tool and Docker CLI is unavailable for `docker exec`".into(),
                        ));
                    }
                    let mut cmd = Command::new("docker");
                    hide_console_window(&mut cmd);
                    cmd.args(["exec", "-u", "cua", &cname, "sh", "-c", command]);
                    let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
                        .await
                        .map_err(|_| ToolError::Timeout(30))?
                        .map_err(|e| ToolError::Other(format!("docker exec failed: {e}")))?;
                    let raw_out = String::from_utf8_lossy(&out.stdout);
                    let raw_err = String::from_utf8_lossy(&out.stderr);
                    let (stdout, _) = shield.redact(&raw_out.chars().take(MAX_OUTPUT_CHARS).collect::<String>());
                    let (stderr, _) = shield.redact(&raw_err.chars().take(MAX_OUTPUT_CHARS).collect::<String>());
                    Ok(json!({
                        "ok": out.status.success(),
                        "return_code": out.status.code().unwrap_or(-1),
                        "stdout": stdout,
                        "stderr": stderr,
                        "via": "docker_exec",
                    }))
                }
                CuaProtocol::LegacyCmd => {
                    let res = send_cua_cmd(cfg, "run_command", json!({ "command": command })).await?;
                    let raw_out = res.get("stdout").and_then(Value::as_str).unwrap_or("");
                    let raw_err = res.get("stderr").and_then(Value::as_str).unwrap_or("");
                    let (stdout, _) = shield.redact(&raw_out.chars().take(MAX_OUTPUT_CHARS).collect::<String>());
                    let (stderr, _) = shield.redact(&raw_err.chars().take(MAX_OUTPUT_CHARS).collect::<String>());
                    Ok(json!({
                        "ok": true,
                        "return_code": res.get("return_code").or_else(|| res.get("returncode")).cloned().unwrap_or(json!(0)),
                        "stdout": stdout,
                        "stderr": stderr,
                        "via": "computer_server",
                    }))
                }
            }
        }
        "clipboard" => {
            let op = opt_str(&args, "clipboard_action", "read").trim().to_lowercase();
            let proto = detect_protocol(cfg).await;
            if op == "write" {
                let text = args
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ToolError::InvalidArgs("clipboard_action='write' requires `text`".into()))?;
                let res = match proto {
                    CuaProtocol::SpacesdMcp => {
                        call_spacesd_mcp(cfg, "clipboard_write", json!({ "text": text })).await?
                    }
                    CuaProtocol::LegacyCmd => {
                        send_cua_cmd(cfg, "set_clipboard", json!({ "text": text })).await?
                    }
                };
                return Ok(json!({ "ok": true, "action": "write", "response": res }));
            }
            let raw = match proto {
                CuaProtocol::SpacesdMcp => {
                    let res = call_spacesd_mcp(cfg, "clipboard_read", json!({ "include_text": true })).await?;
                    res.get("structuredContent")
                        .and_then(|s| s.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string()
                }
                CuaProtocol::LegacyCmd => {
                    let res = send_cua_cmd(cfg, "copy_to_clipboard", json!({})).await?;
                    res.get("content")
                        .or_else(|| res.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string()
                }
            };
            let (redacted, hits) =
                crate::security::secret_shield::shield().redact(&raw.chars().take(16_000).collect::<String>());
            Ok(json!({
                "ok": true,
                "action": "read",
                "text": redacted,
                "redacted": !hits.is_empty(),
            }))
        }
        "open" => {
            let target = args
                .get("target")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ToolError::InvalidArgs("action='open' requires `target`".into()))?;
            let res = match detect_protocol(cfg).await {
                CuaProtocol::SpacesdMcp => {
                    if target.starts_with("http://") || target.starts_with("https://") {
                        call_spacesd_mcp(cfg, "launch_app", json!({ "urls": [target] })).await?
                    } else {
                        call_spacesd_mcp(cfg, "launch_app", json!({ "name": target })).await?
                    }
                }
                CuaProtocol::LegacyCmd => {
                    send_cua_cmd(cfg, "open", json!({ "target": target })).await?
                }
            };
            Ok(json!({ "ok": true, "target": target, "response": res }))
        }
        other => Err(ToolError::InvalidArgs(format!(
            "unknown cua_computer action '{other}'"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::desktop::set_desktop_paused;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Spawn a real HTTP/1.1 mock legacy `cua-computer-server` implementing `/status` and `POST /cmd`.
    async fn spawn_mock_cua_server() -> (String, std::sync::Arc<std::sync::Mutex<Vec<Value>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec_clone = recorded.clone();
        let tiny_png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let rec = rec_clone.clone();
                let png = tiny_png_b64.to_string();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let raw = String::from_utf8_lossy(&buf[..n]);
                    let first_line = raw.lines().next().unwrap_or("");
                    let body_str = raw.split("\r\n\r\n").nth(1).unwrap_or("");
                    if first_line.starts_with("GET /health") {
                        let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        let _ = sock.write_all(resp.as_bytes()).await;
                        return;
                    }
                    let reply = if first_line.starts_with("GET /status") {
                        json!({ "status": "ok", "os_type": "linux" })
                    } else {
                        let cmd_json: Value = serde_json::from_str(body_str).unwrap_or_default();
                        rec.lock().unwrap().push(cmd_json.clone());
                        match cmd_json["command"].as_str().unwrap_or("") {
                            "screenshot" => json!({ "success": true, "image_data": png }),
                            "get_accessibility_tree" => json!({
                                "success": true,
                                "tree": { "role": "Window", "name": "Cua XFCE" }
                            }),
                            "run_command" => json!({
                                "success": true,
                                "return_code": 0,
                                "stdout": "hello from cua vm\n",
                                "stderr": ""
                            }),
                            "copy_to_clipboard" => json!({
                                "success": true,
                                "content": "copied text"
                            }),
                            _ => json!({ "success": true }),
                        }
                    };
                    let body = reply.to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://{}", addr), recorded)
    }

    #[test]
    fn cua_config_roundtrip_and_redacts_api_key() {
        let dir = std::env::temp_dir().join(format!("dias-cua-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let saved = save_cua_config_at(
            &dir,
            &json!({
                "endpoint": "http://127.0.0.1:3211/",
                "docker_image": "trycua/cua-ubuntu:latest",
                "container_name": "vm-1",
                "api_key": "sk-cua-secret",
                "vnc_url": "http://127.0.0.1:6901/vnc.html?autoconnect=true&resize=scale"
            }),
        )
        .unwrap();
        assert_eq!(saved.endpoint, "http://127.0.0.1:3211");
        assert_eq!(saved.docker_image, "trycua/cua-ubuntu:latest");
        assert_eq!(saved.container_name.as_deref(), Some("vm-1"));
        assert_eq!(
            saved.vnc_url.as_deref(),
            Some("http://127.0.0.1:6901/vnc.html?autoconnect=true&resize=scale")
        );

        let pub_view = cua_config_public_view(&saved);
        assert_eq!(pub_view["has_api_key"], true);
        assert!(pub_view.get("api_key").is_none());
        assert_eq!(
            pub_view["vnc_url"],
            "http://127.0.0.1:6901/vnc.html?autoconnect=true&resize=scale"
        );

        let cleared = save_cua_config_at(&dir, &json!({ "vnc_url": null })).unwrap();
        assert!(cleared.vnc_url.is_none());

        assert!(save_cua_config_at(&dir, &json!({"endpoint": "file:///etc/passwd"})).is_err());
        assert!(save_cua_config_at(&dir, &json!({"vnc_url": "javascript:alert(1)"})).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cua_spacesd_reuses_mcp_session_and_recovers_on_stale_id() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let health_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let init_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let call_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let fail_next_call = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

        let hh = health_hits.clone();
        let ih = init_hits.clone();
        let ch = call_hits.clone();
        let fn_flag = fail_next_call.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let hh = hh.clone();
                let ih = ih.clone();
                let ch = ch.clone();
                let fn_flag = fn_flag.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let Ok(n) = sock.read(&mut buf).await else { return };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if req.starts_with("GET /health ") {
                        hh.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let _ = sock.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                        return;
                    }
                    let body_str = req.split("\r\n\r\n").nth(1).unwrap_or("{}");
                    let v: Value = serde_json::from_str(body_str).unwrap_or(json!({}));
                    let method = v["method"].as_str().unwrap_or("");
                    if method == "initialize" {
                        let seq = ih.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                        let resp_body = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26"}}"#;
                        let raw = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sid-{seq}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                            resp_body.len()
                        );
                        let _ = sock.write_all(raw.as_bytes()).await;
                    } else if method == "tools/call" {
                        if fn_flag.swap(false, std::sync::atomic::Ordering::SeqCst) {
                            let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 13\r\nConnection: close\r\n\r\nstale session").await;
                            return;
                        }
                        ch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let resp_body = r#"{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"ok"}]}}"#;
                        let raw = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                            resp_body.len()
                        );
                        let _ = sock.write_all(raw.as_bytes()).await;
                    }
                });
            }
        });

        let cfg = CuaConfig {
            endpoint: format!("http://{addr}"),
            docker_image: DEFAULT_CUA_DOCKER_IMAGE.into(),
            container_name: None,
            api_key: Some("tok".into()),
            vnc_url: None,
        };
        let dir = std::env::temp_dir().join(format!("dias-cua-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        set_desktop_paused(false);

        // 3 consecutive actions should only run 1 /health + 1 initialize!
        for _ in 0..3 {
            execute_cua_with_config(&dir, &cfg, "b", json!({"action": "click", "x": 10, "y": 20}))
                .await
                .unwrap();
        }
        assert_eq!(health_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(init_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(call_hits.load(std::sync::atomic::Ordering::SeqCst), 3);

        // Simulate VM restart (404 stale session): call must transparently re-initialize once and succeed
        fail_next_call.store(true, std::sync::atomic::Ordering::SeqCst);
        execute_cua_with_config(&dir, &cfg, "b", json!({"action": "click", "x": 30, "y": 40}))
            .await
            .unwrap();
        assert_eq!(init_hits.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(call_hits.load(std::sync::atomic::Ordering::SeqCst), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cua_computer_end_to_end_over_real_http_mock_server() {
        set_desktop_paused(false);
        let dir = std::env::temp_dir().join(format!("dias-cua-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (endpoint, recorded) = spawn_mock_cua_server().await;
        let cfg = CuaConfig {
            endpoint,
            docker_image: DEFAULT_CUA_DOCKER_IMAGE.into(),
            container_name: Some("cua-test".into()),
            api_key: Some("test-key".into()),
            vnc_url: None,
        };

        let st = execute_cua_with_config(&dir, &cfg, "bot_1", json!({"action": "status"}))
            .await
            .unwrap();
        assert_eq!(st["reachable"], true);

        let shot = execute_cua_with_config(&dir, &cfg, "bot_1", json!({"action": "screenshot"}))
            .await
            .unwrap();
        let shot_path = shot["path"].as_str().unwrap();
        let bytes = std::fs::read(shot_path).unwrap();
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

        let tree = execute_cua_with_config(&dir, &cfg, "bot_1", json!({"action": "accessibility_tree"}))
            .await
            .unwrap();
        assert_eq!(tree["tree"]["name"], "Cua XFCE");

        let ck = execute_cua_with_config(
            &dir,
            &cfg,
            "bot_1",
            json!({"action": "click", "x": 120, "y": 240, "button": "double"}),
        )
        .await
        .unwrap();
        assert_eq!(ck["command"], "double_click");

        let ty = execute_cua_with_config(&dir, &cfg, "bot_1", json!({"action": "type", "text": "ls -la"}))
            .await
            .unwrap();
        assert_eq!(ty["chars"], 6);

        let hk = execute_cua_with_config(&dir, &cfg, "bot_1", json!({"action": "hotkey", "keys": ["ctrl", "c"]}))
            .await
            .unwrap();
        assert_eq!(hk["ok"], true);

        let run = execute_cua_with_config(&dir, &cfg, "bot_1", json!({"action": "run_command", "command": "echo hi"}))
            .await
            .unwrap();
        assert_eq!(run["stdout"], "hello from cua vm\n");

        let clip = execute_cua_with_config(&dir, &cfg, "bot_1", json!({"action": "clipboard"}))
            .await
            .unwrap();
        assert_eq!(clip["text"], "copied text");

        set_desktop_paused(true);
        let blocked = execute_cua_with_config(&dir, &cfg, "bot_1", json!({"action": "click", "x": 10, "y": 10}))
            .await
            .unwrap_err();
        assert!(blocked.to_string().contains("Kill-Switch"), "err={blocked}");
        set_desktop_paused(false);

        let cmds = recorded.lock().unwrap();
        assert!(cmds.iter().any(|c| c["command"] == "double_click" && c["params"]["x"] == 120));
        assert!(cmds.iter().any(|c| c["command"] == "hotkey"));

        let _ = std::fs::remove_dir_all(&dir);
    }



    #[tokio::test]
    #[ignore = "live Docker trycua/cua-xfce:latest verification"]
    async fn live_docker_cua_xfce_sandbox_e2e() {
        set_desktop_paused(false);
        let dir = std::env::temp_dir().join(format!("dias-cua-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let boot_cfg = CuaConfig::default();
        // 1. Start real `trycua/cua-xfce:latest` container on port 13211 / noVNC 16902
        let started = execute_cua_with_config(
            &dir,
            &boot_cfg,
            "live_e2e",
            json!({ "action": "start_sandbox", "port": 13211, "vnc_port": 16902 }),
        )
        .await
        .expect("start_sandbox");
        assert_eq!(started["started"], true);
        let cfg = load_cua_config_at(&dir);

        // Wait up to 30s for X + cua-spacesd :3211/health -> 204
        let mut ready = false;
        for _ in 0..15 {
            let st = execute_cua_with_config(&dir, &cfg, "live_e2e", json!({ "action": "status" }))
                .await
                .unwrap();
            if st["reachable"] == true {
                println!("[live cua status] {st}");
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        assert!(ready, "cua-spacesd did not become ready within 30s");

        // 2. Real PNG screenshot from live Linux XFCE VM
        let shot = execute_cua_with_config(&dir, &cfg, "live_e2e", json!({ "action": "screenshot" }))
            .await
            .expect("live cua screenshot");
        let shot_path = shot["path"].as_str().unwrap();
        let bytes = std::fs::read(shot_path).unwrap();
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() > 5_000, "png len={}", bytes.len());
        println!("[live cua screenshot] {} bytes valid PNG OK", bytes.len());

        // 3. Real desktop-scoped click
        let click = execute_cua_with_config(
            &dir,
            &cfg,
            "live_e2e",
            json!({ "action": "click", "x": 120, "y": 120 }),
        )
        .await
        .expect("live cua click");
        assert_eq!(click["ok"], true);
        println!("[live cua click] OK");

        // 4. Real clipboard write -> read roundtrip inside VM
        execute_cua_with_config(
            &dir,
            &cfg,
            "live_e2e",
            json!({ "action": "clipboard", "clipboard_action": "write", "text": "dias-cua-verified-2026" }),
        )
        .await
        .expect("live cua clipboard write");
        let clip = execute_cua_with_config(
            &dir,
            &cfg,
            "live_e2e",
            json!({ "action": "clipboard", "clipboard_action": "read" }),
        )
        .await
        .expect("live cua clipboard read");
        assert_eq!(clip["text"], "dias-cua-verified-2026");
        println!("[live cua clipboard] write->read roundtrip OK");

        // 5. Real shell run_command inside VM
        let cmd_res = execute_cua_with_config(
            &dir,
            &cfg,
            "live_e2e",
            json!({ "action": "run_command", "command": "uname -s && whoami" }),
        )
        .await
        .expect("live cua run_command");
        let out = cmd_res["stdout"].as_str().unwrap_or("");
        assert!(out.contains("Linux") && out.contains("cua"), "stdout={out}");
        println!("[live cua run_command] {}", out.trim().replace('\n', " / "));

        // 6. Stop & remove container cleanly
        let stopped = execute_cua_with_config(&dir, &cfg, "live_e2e", json!({ "action": "stop_sandbox" }))
            .await
            .expect("stop_sandbox");
        assert_eq!(stopped["stopped"], true);
        println!("[live cua stop_sandbox] container cleaned up OK");

        let _ = std::fs::remove_dir_all(&dir);
    }



    #[tokio::test]
    #[ignore = "live full GUI computer-use workflow in Docker"]
    async fn live_docker_cua_full_gui_computer_use() {
        set_desktop_paused(false);
        let dir = std::env::temp_dir().join(format!("dias-cua-gui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let artifact_out = std::env::var("DIAS_CUA_ARTIFACT_DIR").ok().map(PathBuf::from);

        let boot_cfg = CuaConfig::default();
        let started = execute_cua_with_config(
            &dir,
            &boot_cfg,
            "gui_e2e",
            json!({ "action": "start_sandbox", "port": 13212, "vnc_port": 16903 }),
        )
        .await
        .expect("start_sandbox");
        assert_eq!(started["started"], true);
        let cfg = load_cua_config_at(&dir);

        let mut ready = false;
        for _ in 0..20 {
            let st = execute_cua_with_config(&dir, &cfg, "gui_e2e", json!({ "action": "status" }))
                .await
                .unwrap();
            if st["reachable"] == true {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        assert!(ready, "cua-spacesd did not become ready within 40s");

        // 1. Capture baseline desktop screenshot BEFORE launching GUI app
        let shot1 = execute_cua_with_config(&dir, &cfg, "gui_e2e", json!({ "action": "screenshot" }))
            .await
            .expect("baseline screenshot");
        let bytes1 = std::fs::read(shot1["path"].as_str().unwrap()).unwrap();
        assert!(bytes1.starts_with(b"\x89PNG\r\n\x1a\n"));
        if let Some(ref out_dir) = artifact_out {
            let _ = std::fs::create_dir_all(out_dir);
            let _ = std::fs::write(out_dir.join("cua_before.png"), &bytes1);
        }
        println!("[gui step 1] baseline screenshot {} bytes", bytes1.len());

        // 2. Launch a real X11 GUI Terminal window on DISPLAY=:1
        let open_res = execute_cua_with_config(
            &dir,
            &cfg,
            "gui_e2e",
            json!({
                "action": "run_command",
                "command": "DISPLAY=:1 nohup xfce4-terminal --geometry=80x24+80+80 >/dev/null 2>&1 &"
            }),
        )
        .await
        .expect("launch xfce4-terminal");
        assert_eq!(open_res["ok"], true);
        tokio::time::sleep(Duration::from_secs(3)).await;

        // 3. Inspect Accessibility Tree of the live desktop
        let a11y = execute_cua_with_config(
            &dir,
            &cfg,
            "gui_e2e",
            json!({ "action": "accessibility_tree" }),
        )
        .await
        .expect("accessibility_tree");
        let a11y_len = serde_json::to_string(&a11y).unwrap_or_default().len();
        println!("[gui step 3] accessibility_tree payload_chars={a11y_len}");

        // 4. Click inside the Terminal window to focus it, type a shell command via GUI keyboard, press Return
        execute_cua_with_config(
            &dir,
            &cfg,
            "gui_e2e",
            json!({ "action": "click", "x": 300, "y": 240, "button": "left" }),
        )
        .await
        .expect("click terminal");
        tokio::time::sleep(Duration::from_millis(500)).await;

        execute_cua_with_config(
            &dir,
            &cfg,
            "gui_e2e",
            json!({
                "action": "type",
                "text": "echo DIAS_CUA_GUI_VERIFIED > /tmp/gui_proof.txt && cat /tmp/gui_proof.txt"
            }),
        )
        .await
        .expect("type command via GUI keyboard");
        tokio::time::sleep(Duration::from_millis(300)).await;

        execute_cua_with_config(
            &dir,
            &cfg,
            "gui_e2e",
            json!({ "action": "hotkey", "keys": ["Return"] }),
        )
        .await
        .expect("press Return key");
        tokio::time::sleep(Duration::from_secs(1)).await;

        // 5. Exercise drag & scroll gestures
        execute_cua_with_config(
            &dir,
            &cfg,
            "gui_e2e",
            json!({ "action": "drag", "from_x": 150, "from_y": 150, "to_x": 250, "to_y": 200 }),
        )
        .await
        .expect("drag");
        execute_cua_with_config(
            &dir,
            &cfg,
            "gui_e2e",
            json!({ "action": "scroll", "x": 300, "y": 240, "direction": "down", "clicks": 2 }),
        )
        .await
        .expect("scroll");

        // 6. Capture AFTER screenshot & verify screen pixels actually changed
        let shot2 = execute_cua_with_config(&dir, &cfg, "gui_e2e", json!({ "action": "screenshot" }))
            .await
            .expect("after screenshot");
        let bytes2 = std::fs::read(shot2["path"].as_str().unwrap()).unwrap();
        assert!(bytes2.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_ne!(bytes1, bytes2, "screen image did not change after GUI interaction!");
        if let Some(ref out_dir) = artifact_out {
            let _ = std::fs::write(out_dir.join("cua_after.png"), &bytes2);
        }
        println!("[gui step 6] after screenshot {} bytes (changed from {} bytes) OK", bytes2.len(), bytes1.len());

        // 7. Verify GUI keyboard input actually executed inside xfce4-terminal and created /tmp/gui_proof.txt
        let proof = execute_cua_with_config(
            &dir,
            &cfg,
            "gui_e2e",
            json!({ "action": "run_command", "command": "cat /tmp/gui_proof.txt" }),
        )
        .await
        .expect("read gui_proof.txt");
        let proof_text = proof["stdout"].as_str().unwrap_or("").trim();
        println!("[gui step 7] /tmp/gui_proof.txt = '{proof_text}'");

        // Always stop & remove container even if proof assertion fails
        let stopped = execute_cua_with_config(&dir, &cfg, "gui_e2e", json!({ "action": "stop_sandbox" }))
            .await
            .expect("stop_sandbox");
        assert_eq!(stopped["stopped"], true);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(proof_text, "DIAS_CUA_GUI_VERIFIED", "GUI keyboard input did not execute in terminal!");
    }

    #[tokio::test]
    #[ignore = "live Docker Cua browser launch + noVNC web viewer e2e"]
    async fn live_docker_cua_browser_and_novnc_e2e() {
        set_desktop_paused(false);
        let dir = std::env::temp_dir().join(format!("dias-cua-browser-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let artifact_out = std::env::var("DIAS_CUA_ARTIFACT_DIR").ok().map(PathBuf::from);

        let boot_cfg = CuaConfig::default();
        let started = execute_cua_with_config(
            &dir,
            &boot_cfg,
            "browser_e2e",
            json!({ "action": "start_sandbox", "port": 13214, "vnc_port": 16904 }),
        )
        .await
        .expect("start_sandbox");
        assert_eq!(started["started"], true);
        let vnc_url = started["vnc_url"].as_str().unwrap_or("").to_string();
        assert_eq!(vnc_url, "http://127.0.0.1:16904/vnc.html?autoconnect=true&resize=scale");
        let cfg = load_cua_config_at(&dir);

        // 1. Wait for cua-spacesd API + noVNC web client (port 6901 starts after 5s)
        let mut ready = false;
        for _ in 0..20 {
            let st = execute_cua_with_config(&dir, &cfg, "browser_e2e", json!({ "action": "status" }))
                .await
                .unwrap();
            if st["reachable"] == true {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        assert!(ready, "cua-spacesd did not become ready within 40s");

        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(4))
            .build()
            .unwrap();
        let mut novnc_ok = false;
        let mut novnc_len = 0usize;
        for _ in 0..15 {
            if let Ok(resp) = http.get(&vnc_url).send().await {
                if resp.status().is_success() {
                    let body = resp.text().await.unwrap_or_default();
                    if body.contains("noVNC") {
                        novnc_ok = true;
                        novnc_len = body.len();
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        println!("[browser step 1] noVNC {vnc_url} reachable={novnc_ok} html_bytes={novnc_len}");

        // 2. Capture clean XFCE desktop baseline
        let shot1 = execute_cua_with_config(&dir, &cfg, "browser_e2e", json!({ "action": "screenshot" }))
            .await
            .expect("baseline screenshot");
        let bytes1 = std::fs::read(shot1["path"].as_str().unwrap()).unwrap();
        assert!(bytes1.starts_with(b"\x89PNG\r\n\x1a\n"));
        if let Some(ref out_dir) = artifact_out {
            let _ = std::fs::create_dir_all(out_dir);
            let _ = std::fs::write(out_dir.join("cua_browser_before.png"), &bytes1);
        }
        println!("[browser step 2] baseline XFCE screenshot {} bytes", bytes1.len());

        // 3. Open https://example.com inside the VM via `cua_computer` action='open'
        let open_res = execute_cua_with_config(
            &dir,
            &cfg,
            "browser_e2e",
            json!({ "action": "open", "target": "https://example.com" }),
        )
        .await
        .expect("open url in VM browser");
        assert_eq!(open_res["ok"], true);
        println!("[browser step 3] action=open target=https://example.com -> ok=true");

        // 4. Wait for Firefox ESR to load "Example Domain" in the live window tree
        let mut found_example_title = false;
        let mut a11y_snapshot = String::new();
        for _ in 0..12 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let a11y = execute_cua_with_config(
                &dir,
                &cfg,
                "browser_e2e",
                json!({ "action": "accessibility_tree" }),
            )
            .await
            .expect("accessibility_tree");
            let text = serde_json::to_string(&a11y).unwrap_or_default();
            if text.contains("Example Domain") || text.contains("Mozilla Firefox") {
                found_example_title = text.contains("Example Domain");
                a11y_snapshot = text;
                if found_example_title {
                    break;
                }
            }
        }
        println!(
            "[browser step 4] firefox window detected, Example Domain in tree={}, tree_chars={}",
            found_example_title,
            a11y_snapshot.len()
        );

        // Give Firefox 2s to finish painting page content, then click + scroll inside the page
        tokio::time::sleep(Duration::from_secs(2)).await;
        execute_cua_with_config(
            &dir,
            &cfg,
            "browser_e2e",
            json!({ "action": "click", "x": 400, "y": 300, "button": "left" }),
        )
        .await
        .expect("click inside browser");
        execute_cua_with_config(
            &dir,
            &cfg,
            "browser_e2e",
            json!({ "action": "scroll", "x": 400, "y": 300, "direction": "down", "clicks": 2 }),
        )
        .await
        .expect("scroll inside browser");

        // 5. Capture AFTER screenshot showing Firefox rendering https://example.com
        let shot2 = execute_cua_with_config(&dir, &cfg, "browser_e2e", json!({ "action": "screenshot" }))
            .await
            .expect("after browser screenshot");
        let bytes2 = std::fs::read(shot2["path"].as_str().unwrap()).unwrap();
        assert!(bytes2.starts_with(b"\x89PNG\r\n\x1a\n"));
        if let Some(ref out_dir) = artifact_out {
            let _ = std::fs::write(out_dir.join("cua_browser_after.png"), &bytes2);
        }
        println!(
            "[browser step 5] after browser screenshot {} bytes (baseline {} bytes)",
            bytes2.len(),
            bytes1.len()
        );

        // 6. Verify firefox-esr process is live inside VM
        let ps = execute_cua_with_config(
            &dir,
            &cfg,
            "browser_e2e",
            json!({ "action": "run_command", "command": "pgrep -a firefox || true" }),
        )
        .await
        .expect("check firefox process");
        let ps_out = ps["stdout"].as_str().unwrap_or("").trim().to_string();
        println!("[browser step 6] firefox processes: {}", ps_out.lines().next().unwrap_or("(none)"));

        // Always stop & remove container
        let stopped = execute_cua_with_config(&dir, &cfg, "browser_e2e", json!({ "action": "stop_sandbox" }))
            .await
            .expect("stop_sandbox");
        assert_eq!(stopped["stopped"], true);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(novnc_ok, "noVNC web client at {vnc_url} did not return HTTP 200 with noVNC HTML");
        assert!(found_example_title, "Firefox did not load 'Example Domain' in VM accessibility tree");
        assert!(!ps_out.is_empty(), "firefox-esr process was not running inside container");
        assert_ne!(bytes1, bytes2, "VM screen did not change after launching Firefox!");
    }
}
