//! MCP (Model Context Protocol) client.
//!
//! Spawns MCP servers as subprocesses over stdio (JSON-RPC 2.0) and exposes
//! each server's tools as native Boom tools named `mcp_<server>_<tool>`.
//! Servers are configured in `$BOOM_HOME/mcp.json`
//! (`{"mcp_servers": {...}}` is the canonical spelling Boom writes,
//! file mode 0600; the Claude-Desktop-style `{"mcpServers": {...}}`
//! spelling is also accepted when reading):
//!
//! ```json
//! {
//!   "mcpServers": {
//!     "github": {
//!       "command": "npx",
//!       "args": ["-y", "@modelcontextprotocol/server-github"],
//!       "env": {"GITHUB_PERSONAL_ACCESS_TOKEN": "…"},
//!       "disabled": false,
//!       "disabled_tools": ["create_pull_request"]
//!     }
//!   }
//! }
//! ```
//!
//! A server may instead speak Streamable HTTP when it sets
//! `"transport": "http"` with an endpoint `url` and optional `headers`
//! (sent only to that origin — they may carry API keys):
//!
//! ```json
//! {
//!   "mcpServers": {
//!     "remote": {
//!       "transport": "http",
//!       "url": "https://mcp.example.com/mcp",
//!       "headers": {"Authorization": "Bearer …"}
//!     }
//!   }
//! }
//! ```
//!
//! HTTP servers may also push messages on the optional standalone GET
//! stream (server-initiated SSE): after the handshake the client opens
//! it in the background and handles `notifications/tools/list_changed`
//! (marks the cached tool list dirty for the next refresh),
//! `notifications/message` (kept in a bounded per-server log buffer,
//! visible in [`McpServerStatus`]) and server-initiated requests
//! (`ping` is answered; anything else gets a method-not-found error
//! reply). The stream reconnects a bounded number of times with the
//! last event id (`Last-Event-ID`); a server without a stream (405)
//! or a stream that stays down simply degrades to plain
//! request/response — tool calls never depend on it.
//!
//! Lifecycle: servers spawn lazily (first tool list/call) and stay alive;
//! a dead server is respawned on next use. [`McpManager::refresh`] (re)lists
//! every enabled server's tools into an in-memory cache that boom-core's
//! `ToolRegistry` consults for `mcp_*` names, so the model sees MCP
//! tools in function definitions without any restart.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{Mutex, RwLock};

use crate::home::boom_home_dir;
use crate::modern::{
    capabilities_advertise_tasks, discriminate_result, parse_discover_result,
    parse_task_snapshot, supported_versions_from_error_data, with_modern_meta,
    x_mcp_header_bindings, x_mcp_param_headers, CallResult, McpEra, McpTaskHandle,
    McpTaskSnapshot, ERR_HEADER_MISMATCH, ERR_MISSING_REQUIRED_CLIENT_CAPABILITY,
    ERR_UNSUPPORTED_PROTOCOL_VERSION, MODERN_PROTOCOL_VERSION,
};
use crate::node_runtime;
use crate::uv_runtime;
use crate::McpError;

/// How long to wait for `initialize` / `tools/list`. This bounds a
/// COLD start: an `npx` server may first have to download its package
/// (measured ~18 s cold through the egress proxy on an idle VM, and
/// substantially more under load), so 30 s proved too tight in the
/// capability eval — a fresh catalog install timed out at
/// `initialize`, never connected, and could never be approved. 90 s
/// leaves headroom while still failing a genuinely hung server in
/// bounded time; [`McpManager::list_server_tools`] additionally
/// retries a failed connect once.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(90);
/// How long a single `tools/call` may run.
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
/// How long the modern-era probe (`server/discover`) may take before
/// the connection falls back to the legacy `initialize` handshake
/// (the versioning spec's stdio rule: a probe that errors in a
/// non-modern way or times out means a legacy server). Shorter than
/// [`HANDSHAKE_TIMEOUT`]: the probe request sits in the pipe while a
/// cold server boots, and measured cold starts answer well inside
/// this bound; a genuinely silent legacy server must not double the
/// worst-case connect time.
const DISCOVER_PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// A JSON-RPC error object with its code and `data` preserved. The
/// flat [`StdioServer::rpc`] contract flattens errors to a message
/// (byte-identical legacy behavior, kept); era detection and the
/// Tasks/MRTR machinery need the code (`-32022` identifies a modern
/// server; `-32021` names a missing required capability).
#[derive(Clone, Debug)]
pub(crate) struct RpcErrorInfo {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcErrorInfo {
    /// The flattened error the legacy `rpc` contract returns.
    fn into_mcp_error(self) -> McpError {
        McpError::Other(format!("mcp: server error: {}", self.message))
    }
}

fn rpc_error_info(err: &Value) -> RpcErrorInfo {
    RpcErrorInfo {
        code: err.get("code").and_then(Value::as_i64).unwrap_or(-32603),
        message: err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string(),
        data: err.get("data").cloned(),
    }
}

/// One RPC round trip's outcome, before error flattening.
#[derive(Clone, Debug)]
pub(crate) enum RpcOutcome {
    Result(Value),
    Error(RpcErrorInfo),
}

impl RpcOutcome {
    /// Flatten to the legacy `rpc` contract (result or message-only
    /// error) — used by every pre-modern call path, byte-identical.
    fn into_result(self) -> Result<Value, McpError> {
        match self {
            RpcOutcome::Result(v) => Ok(v),
            RpcOutcome::Error(e) => Err(e.into_mcp_error()),
        }
    }
}

/// The era verdict of a `server/discover` probe: what the probe
/// answered, before the caller decides how to proceed.
enum ProbeVerdict {
    /// A discover result (or a recognized modern error) identified
    /// a modern server; carries its advertised capabilities (`{}`
    /// when the identification came from an error and none are
    /// known).
    Modern(Value),
    /// A discover answer that lists protocol versions, none of them
    /// modern: the server speaks revisions this client cannot use
    /// in either era (a modern-only server older than our modern,
    /// or the reverse) — a hard error, not a legacy fallback.
    Unsupported(Vec<String>),
    /// Anything else (non-modern error, unparseable result,
    /// timeout): treat the server as legacy and run `initialize`.
    Legacy,
}

/// Judge one discover probe outcome (pure — unit-tested).
fn judge_probe(outcome: Result<RpcOutcome, McpError>) -> Result<ProbeVerdict, McpError> {
    match outcome {
        Ok(RpcOutcome::Result(res)) => match parse_discover_result(&res) {
            Some(info) if info.supports_modern => Ok(ProbeVerdict::Modern(info.capabilities)),
            Some(info) => Ok(ProbeVerdict::Unsupported(info.versions)),
            None => Ok(ProbeVerdict::Legacy),
        },
        Ok(RpcOutcome::Error(e)) if e.code == ERR_HEADER_MISMATCH => {
            // The server parsed our modern envelope well enough to
            // reject its routing headers: it IS a modern server, and
            // the mismatch is ours to fix, not a legacy verdict.
            // Falling back to `initialize` would mislabel the era
            // and almost certainly fail the same way.
            Err(McpError::Other(format!(
                "mcp: server rejected the discover probe with -32020 \
                 (header mismatch): {}",
                e.message
            )))
        }
        Ok(RpcOutcome::Error(e)) if e.code == ERR_UNSUPPORTED_PROTOCOL_VERSION => {
            let supported = supported_versions_from_error_data(e.data.as_ref());
            if supported.is_empty()
                || supported
                    .iter()
                    .any(|v| v.as_str() >= MODERN_PROTOCOL_VERSION)
            {
                Ok(ProbeVerdict::Modern(json!({})))
            } else {
                Ok(ProbeVerdict::Unsupported(supported))
            }
        }
        Ok(RpcOutcome::Error(_)) => Ok(ProbeVerdict::Legacy),
        Err(McpError::Timeout(_)) => Ok(ProbeVerdict::Legacy),
        Err(e) => Err(e),
    }
}

fn unsupported_versions_error(versions: &[String]) -> McpError {
    McpError::Other(format!(
        "mcp: server speaks MCP protocol versions [{}], none of which this client supports \
         (legacy 2024-11-05 via initialize, or modern {MODERN_PROTOCOL_VERSION})",
        versions.join(", ")
    ))
}

/// One configured MCP server. Default transport is stdio (spawn
/// `command` as a subprocess); `"transport": "http"` switches to
/// Streamable HTTP against `url`, with `headers` on every request.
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
    /// `"http"` for Streamable HTTP; absent means stdio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    /// Endpoint URL (HTTP transport only).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// Extra headers for the HTTP transport (may carry API keys —
    /// names are reported in statuses, values never leave the backend).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    /// Raw (server-side) tool names this server must NOT serve:
    /// they are hidden from the tool cache, rejected at call time,
    /// but still counted in the approval tools hash (the hash covers
    /// everything the server offers — see the approval lifecycle).
    /// This list itself is NOT part of the approval CONFIG hash:
    /// it is the user's own serving preference, so toggling a tool
    /// takes effect as a toggle and never pauses the server (see
    /// [`canonical_config_value`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_tools: Vec<String>,
    /// Name of a vendored server (see [`crate::vendored`]) whose code
    /// ships inside Boom under `thirdparty/<name>` and is provisioned
    /// into `$BOOM_HOME/thirdparty/<name>` at connect time. The
    /// approval hash covers the vendored tree (see
    /// [`canonical_config_value`]), so a changed fork pauses the
    /// server for re-approval like a config change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendored: Option<String>,
}

impl McpServerConfig {
    /// True when this entry uses the Streamable HTTP transport.
    pub fn is_http(&self) -> bool {
        self.transport
            .as_deref()
            .map(|t| t.trim().eq_ignore_ascii_case("http"))
            .unwrap_or(false)
    }

    /// True when this entry uses the legacy HTTP+SSE transport
    /// (MCP spec 2024-11-05: one long-lived GET stream whose first
    /// `endpoint` event names the URL every message is POSTed to;
    /// responses travel back on that same stream).
    pub fn is_sse(&self) -> bool {
        self.transport
            .as_deref()
            .map(|t| t.trim().eq_ignore_ascii_case("sse"))
            .unwrap_or(false)
    }

    /// True for either remote (URL) transport.
    pub fn is_remote(&self) -> bool {
        self.is_http() || self.is_sse()
    }
}

/// Whole `$BOOM_HOME/mcp.json` file.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct McpConfig {
    /// Canonical spelling on disk is `mcp_servers`; the Claude-style
    /// `mcpServers` spelling is accepted as a deserialization alias
    /// (serialization always emits `mcp_servers`).
    #[serde(default, alias = "mcpServers")]
    pub mcp_servers: HashMap<String, McpServerConfig>,
}

/// Freshness hint a server attached to its latest `tools/list`
/// result (SEP-2549 `CacheableResult`, MCP 2026-07-28): `ttlMs` is
/// how long the list may be treated as fresh (0 = do not cache),
/// `cacheScope` is `"public"` or `"private"`. The manager records
/// the hint per server and surfaces it for refresh policy; it does
/// not schedule refreshes from it — refresh still happens on
/// `notifications/tools/list_changed`, reconnect, and explicit
/// refresh, exactly as before.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListCacheHint {
    pub ttl_ms: Option<i64>,
    pub cache_scope: Option<String>,
}

/// Parse the SEP-2549 fields off a `tools/list` result envelope.
/// Absent or mistyped fields yield `None` components — a legacy
/// server simply has no hint.
pub(crate) fn parse_list_cache_hint(result: &Value) -> ListCacheHint {
    ListCacheHint {
        ttl_ms: result.get("ttlMs").and_then(Value::as_i64),
        cache_scope: result
            .get("cacheScope")
            .and_then(Value::as_str)
            .map(str::to_string),
    }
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
    /// `"stdio"` or `"http"`.
    pub transport: String,
    /// Protocol era of the server's last known connection:
    /// `"modern"` (2026-07-28) or `"legacy"`, from the manager's
    /// era cache. `None` when the server has not connected since
    /// boot (or its verdict was dropped by a config edit).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub era: Option<String>,
    /// Endpoint URL for HTTP servers (empty for stdio).
    pub url: String,
    /// Env var NAMES only — values may hold secrets and never leave the backend.
    pub env_keys: Vec<String>,
    /// Header NAMES only — values may hold secrets and never leave the backend.
    pub header_keys: Vec<String>,
    /// Raw tool names disabled in this server's config, in stored
    /// order. Config data, not secret: whole-config rebuilds on the
    /// desktop (which resend every server) need it to avoid clearing
    /// the user's per-tool disables on save.
    pub disabled_tools: Vec<String>,
    pub disabled: bool,
    pub running: bool,
    pub tool_count: usize,
    pub error: Option<String>,
    /// Whether the server-initiated SSE GET stream is currently
    /// connected (HTTP transport only; `false` for stdio and for
    /// servers that offer no stream).
    pub stream_connected: bool,
    /// A `notifications/tools/list_changed` arrived on the stream
    /// since the last successful `tools/list` refresh.
    pub tools_dirty: bool,
    /// Recent `notifications/message` log lines pushed by the server
    /// (oldest first, tail of the bounded buffer).
    pub recent_log: Vec<String>,
    /// Hash-bound approval state: `"approved"`, `"pending_changes"`
    /// (server paused until [`McpManager::approve_server`]) or
    /// `"unapproved"` (in config but never connected).
    pub approval_state: String,
    /// OAuth connection state for hosted remote servers (see
    /// [`McpAuthStatus`]). `None` — field omitted — for every server
    /// OAuth does not apply to, so their serialized shape is
    /// byte-identical to before this feature.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth: Option<McpAuthStatus>,
    /// Catalog entry this server matches (see
    /// [`match_catalog_entry`]), when it was installed from — or
    /// happens to coincide with — a catalog entry. `None` for
    /// owner-custom servers, which keep working unchanged.
    #[serde(default)]
    pub catalog_id: Option<String>,
    #[serde(default)]
    pub publisher: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub verified: bool,
    /// Version pinned in the installed config's package spec
    /// (the part after the last `@`, when it starts with a digit).
    #[serde(default)]
    pub installed_version: Option<String>,
    /// Version the matching catalog entry currently pins
    /// (`None` when the entry pins none, e.g. hosted remotes).
    #[serde(default)]
    pub catalog_version: Option<String>,
    /// True only when both versions parse as dotted numbers and
    /// the catalog version is strictly newer.
    #[serde(default)]
    pub update_available: bool,
}

/// Extract the package spec from a stdio server's args: the first
/// non-flag token (a leading `-y`/`--yes` and other flags are
/// skipped; later tokens are the server's own arguments, not the
/// package). Returns `(package_name, version)` where the version
/// is the part after the LAST `@` — so a scoped package
/// `@scope/name@1.2.3` yields (`@scope/name`, `Some("1.2.3")`) and
/// `@scope/name` yields (`@scope/name`, `None`).
pub fn extract_package_spec(args: &[String]) -> Option<(String, Option<String>)> {
    let token = args.iter().find(|a| {
        let t = a.trim();
        !t.is_empty() && !t.starts_with('-')
    })?;
    let token = token.trim();
    // Split at the last '@' that is not the leading scoped '@'.
    if let Some(idx) = token.rfind('@') {
        if idx > 0 {
            let (name, version) = token.split_at(idx);
            let version = &version[1..];
            if !name.is_empty() {
                return Some((
                    name.to_string(),
                    if version.is_empty() {
                        None
                    } else {
                        Some(version.to_string())
                    },
                ));
            }
        }
    }
    Some((token.to_string(), None))
}

/// Parse a dotted version tolerantly: split on `.`, take the
/// leading digits of each segment (`"7-beta"` → 7, `"1a8"` → 1).
/// Returns `None` when the string is empty or any segment does
/// not start with a digit — `"latest"`, `"beta"` and `""` are not
/// versions. Missing segments compare as 0 (see
/// [`update_available`]).
pub fn parse_dotted_version(v: &str) -> Option<Vec<u64>> {
    let v = v.trim();
    if v.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for seg in v.split('.') {
        let digits: String = seg.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            return None;
        }
        out.push(digits.parse::<u64>().ok()?);
    }
    Some(out)
}

/// True when `catalog_version` is strictly newer than
/// `installed_version`, with both parsed by
/// [`parse_dotted_version`] and the shorter one padded with 0.
/// Any unparseable or missing version → `false`.
pub fn update_available(
    catalog_version: Option<&str>,
    installed_version: Option<&str>,
) -> bool {
    let (Some(cat), Some(inst)) = (
        catalog_version.and_then(parse_dotted_version),
        installed_version.and_then(parse_dotted_version),
    ) else {
        return false;
    };
    let len = cat.len().max(inst.len());
    for i in 0..len {
        let c = cat.get(i).copied().unwrap_or(0);
        let n = inst.get(i).copied().unwrap_or(0);
        if c != n {
            return c > n;
        }
    }
    false
}

fn normalize_mcp_url(url: &str) -> &str {
    url.trim().trim_end_matches('/')
}

/// Catalog metadata matched to one installed server config.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogMatch {
    pub catalog_id: String,
    pub publisher: Option<String>,
    pub license: Option<String>,
    pub verified: bool,
    pub installed_version: Option<String>,
    pub catalog_version: Option<String>,
    pub update_available: bool,
}

fn non_empty(s: &str) -> Option<String> {
    if s.trim().is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

/// Match an installed server config against catalog entries by
/// their EFFECTIVE templates (file template, else the config
/// derived from the entry's install hint). Stdio servers match
/// on package name (see [`extract_package_spec`]); remote
/// servers match on URL after stripping trailing `/`. Returns
/// `None` when nothing matches.
pub fn match_catalog_entry(
    cfg: &McpServerConfig,
    entries: &[crate::catalog::CatalogEntry],
) -> Option<CatalogMatch> {
    if cfg.is_remote() {
        let want = normalize_mcp_url(&cfg.url);
        if want.is_empty() {
            return None;
        }
        let entry = entries.iter().find(|e| {
            let eff = e.effective_template();
            eff.is_remote() && normalize_mcp_url(&eff.url) == want
        })?;
        return Some(CatalogMatch {
            catalog_id: entry.id.clone(),
            publisher: non_empty(&entry.publisher),
            license: non_empty(&entry.license),
            verified: entry.verified,
            installed_version: None,
            catalog_version: non_empty(&entry.version),
            update_available: false,
        });
    }
    let (installed_pkg, installed_raw_version) = extract_package_spec(&cfg.args)?;
    let entry = entries.iter().find(|e| {
        let eff = e.effective_template();
        if eff.is_remote() {
            return false;
        }
        extract_package_spec(&eff.args)
            .map(|(pkg, _)| pkg == installed_pkg)
            .unwrap_or(false)
    })?;
    let installed_version = installed_raw_version.filter(|v| {
        v.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false)
    });
    let catalog_version = non_empty(&entry.version);
    let update = update_available(
        catalog_version.as_deref(),
        installed_version.as_deref(),
    );
    Some(CatalogMatch {
        catalog_id: entry.id.clone(),
        publisher: non_empty(&entry.publisher),
        license: non_empty(&entry.license),
        verified: entry.verified,
        installed_version,
        catalog_version,
        update_available: update,
    })
}

/// OAuth state of one hosted remote server, for the Connections
/// UI. Carries no secret material — only what the owner must do
/// next (`state`) and whether a client identity exists at all.
#[derive(Clone, Debug, Serialize)]
pub struct McpAuthStatus {
    /// Always `"oauth"` (the only remote-auth kind that exists).
    pub kind: String,
    /// `"connected"` | `"needs_connect"` | `"needs_reconnect"` |
    /// `"needs_client"` (see [`crate::oauth::ServerAuthState`]).
    pub state: String,
    /// A client identity is stored (dynamically registered by
    /// Boom, or pasted by the owner from their vendor app).
    pub client_configured: bool,
}

/// Maximum length of a Boom tool name (SEP-986: tool names are
/// resolved through the routing table — the tool cache — never
/// re-parsed, so a truncated name only needs to be stable and
/// unique, not reversible).
const MAX_BOOM_TOOL_NAME_LEN: usize = 64;

/// SHA-256 of `data` as lowercase hex (same `sha2` setup the Node
/// runtime verification uses).
fn sha256_hex(data: &str) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(data.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Does this server's stored config carry an explicit
/// `Authorization` header (the pasted-PAT path, e.g. the GitHub
/// catalog entry)? Such servers never enter the OAuth flow: their
/// credential is owner-managed in the config itself.
fn has_static_authorization(cfg: &McpServerConfig) -> bool {
    cfg.headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("authorization"))
}

/// The one actionable sentence a hosted server's OAuth state maps
/// to on the status surface (the desktop renders its own localized
/// text from the state; this is the API/log wording). No vendor
/// error dumps, no token material — what happened + what to do.
fn oauth_friendly_error(name: &str, state: crate::oauth::ServerAuthState) -> String {
    use crate::oauth::ServerAuthState as S;
    match state {
        S::NeedsConnect => format!(
            "mcp: server '{name}' is waiting for its vendor sign-in — \
             open Connections → MCP servers and choose Connect"
        ),
        S::NeedsReconnect => format!(
            "mcp: server '{name}': the saved vendor sign-in was rejected or has expired — \
             open Connections → MCP servers and choose Reconnect"
        ),
        S::NeedsClient => format!(
            "mcp: server '{name}' needs a client app registered with the vendor first — \
             open Connections → MCP servers and add the client credentials"
        ),
    }
}

/// `mcp_<server>_<tool>`, lowercased, non-alphanumerics → `_`.
/// Names up to 64 chars keep the historic sanitize behavior
/// byte-identically. A longer sanitized name is truncated to
/// 64 − 9 chars and suffixed with `~` + the first 8 lowercase hex
/// chars of SHA-256 of the ORIGINAL unsanitized `"{server}/{tool}"`,
/// so distinct long tools keep distinct, deterministic names.
fn boom_tool_name(server: &str, tool: &str) -> String {
    let sanitized: String = format!("mcp_{server}_{tool}")
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if sanitized.len() <= MAX_BOOM_TOOL_NAME_LEN {
        return sanitized;
    }
    let digest = sha256_hex(&format!("{server}/{tool}"));
    let keep = MAX_BOOM_TOOL_NAME_LEN - 9;
    // `sanitized` is pure ASCII (non-alphanumerics became `_`), so a
    // byte cut at `keep` is always on a char boundary.
    let truncated = format!("{}~{}", &sanitized[..keep], &digest[..8]);
    eprintln!(
        "mcp: warning: tool name '{sanitized}' exceeds {MAX_BOOM_TOOL_NAME_LEN} chars; \
         truncated to '{truncated}'"
    );
    truncated
}

// ---------------------------------------------------------------------
// Hash-bound approval (anti-rug-pull)
// ---------------------------------------------------------------------

/// One server's approved baseline, persisted in `mcp_approvals.json`
/// next to the MCP config file. `canonical_config` /
/// `canonical_tools` are the APPROVED snapshots a diff is computed
/// against; a divergent live fetch never overwrites them — only
/// [`McpManager::approve_server`] re-baselines.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApprovalRecord {
    pub config_hash: String,
    pub tools_hash: String,
    pub canonical_config: Value,
    pub canonical_tools: Value,
    /// Unix seconds when this baseline was approved.
    pub approved_at: u64,
}

/// One field-level config difference for the approval diff. For
/// `env` / `headers` the `from` / `to` renderings carry KEY NAMES
/// ONLY (secret values never appear): `from` is
/// `keys:[A,B]` (approved keys, sorted) and `to` annotates the
/// current keys — `K+` added, `K*` value-changed, plain `K`
/// unchanged; a removed key is simply absent from `to`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConfigChange {
    pub field: String,
    pub from: String,
    pub to: String,
}

/// Difference between the approved baseline and the currently seen
/// server: config field changes plus tool-set changes by RAW tool
/// name (all lists sorted).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApprovalDiff {
    pub config_changes: Vec<ConfigChange>,
    pub tools_added: Vec<String>,
    pub tools_removed: Vec<String>,
    pub tools_changed: Vec<String>,
}

/// Approval snapshot for one server, consumed by boom-core routes.
/// `state`: `"approved"` | `"pending_changes"` | `"unapproved"`.
/// `diff` is `Some` exactly in the `pending_changes` state.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApprovalInfo {
    pub state: String,
    pub diff: Option<ApprovalDiff>,
}

/// The most recent successfully fetched state of one server (kept
/// in memory only): its canonical snapshots, hashes and full tool
/// defs (INCLUDING disabled tools — the hash covers everything the
/// server offers; serving filters are applied on top). While its
/// hashes diverge from the persisted [`ApprovalRecord`] the server
/// is paused and these defs are withheld from the tool cache; on
/// approve they become the served defs without a restart.
#[derive(Clone)]
struct LastSeen {
    config_hash: String,
    tools_hash: String,
    canonical_config: Value,
    canonical_tools: Value,
    defs: Vec<McpToolDef>,
}

/// Canonical config JSON for hashing/diffing: every field of
/// [`McpServerConfig`] that decides WHAT the server is and runs —
/// command, args, env, disabled, transport, url, headers, and for
/// vendored servers the vendored tree hash as `"<name>@<hash>"` —
/// with `env` / `headers` as key-sorted objects (BTreeMap). Built
/// through a struct so serialization order never depends on map
/// iteration order. The `vendored` key is omitted entirely for
/// non-vendored configs, so their canonical JSON (and approval
/// hash) is byte-identical to before vendored servers existed.
///
/// `disabled_tools` is deliberately EXCLUDED. The approval hash
/// exists to catch the SERVER (or whoever rewrote its config)
/// changing what would execute or what it offers — command/args/
/// env/url/headers here, the offered tool set in the tools hash.
/// Per-tool disables are the user's own serving preference,
/// applied on top of the served set at read time; including them
/// made every toggle look like a rug-pull and paused the ENTIRE
/// server until the user found and approved a "change" they had
/// made themselves. A toggle now takes effect as a toggle: the
/// tool hides, its siblings keep serving, no approval pause.
fn canonical_config_value(cfg: &McpServerConfig) -> Value {
    #[derive(Serialize)]
    struct Canon<'a> {
        command: &'a str,
        args: &'a [String],
        env: BTreeMap<&'a str, &'a str>,
        disabled: bool,
        transport: Option<&'a str>,
        url: &'a str,
        headers: BTreeMap<&'a str, &'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        vendored: Option<String>,
    }
    let canon = Canon {
        command: &cfg.command,
        args: &cfg.args,
        env: cfg.env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect(),
        disabled: cfg.disabled,
        transport: cfg.transport.as_deref(),
        url: &cfg.url,
        headers: cfg
            .headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect(),
        vendored: cfg.vendored.as_ref().map(|n| {
            format!(
                "{n}@{}",
                crate::vendored::tree_hash(n).unwrap_or_else(|| "unknown".to_string())
            )
        }),
    };
    serde_json::to_value(&canon).unwrap_or(Value::Null)
}

/// Config hash: SHA-256 hex of `{"name":…,"config":canonical}` —
/// the server NAME is part of the hashed payload, so a baseline
/// can never be transplanted onto a renamed server.
fn config_hash(name: &str, canonical_config: &Value) -> String {
    #[derive(Serialize)]
    struct Payload<'a> {
        name: &'a str,
        config: &'a Value,
    }
    let text = serde_json::to_string(&Payload {
        name,
        config: canonical_config,
    })
    .unwrap_or_default();
    sha256_hex(&text)
}

/// Canonical tools JSON: array sorted by RAW tool name of
/// `{"name","description","inputSchema"}` taken from
/// [`McpToolDef`] (raw name, stored description, stored schema —
/// everything the def carries).
fn canonical_tools_value(defs: &[McpToolDef]) -> Value {
    #[derive(Serialize)]
    struct Canon<'a> {
        name: &'a str,
        description: &'a str,
        #[serde(rename = "inputSchema")]
        input_schema: &'a Value,
    }
    let mut sorted: Vec<&McpToolDef> = defs.iter().collect();
    sorted.sort_by(|a, b| a.tool.cmp(&b.tool));
    let canon: Vec<Canon> = sorted
        .iter()
        .map(|d| Canon {
            name: &d.tool,
            description: &d.description,
            input_schema: &d.input_schema,
        })
        .collect();
    serde_json::to_value(&canon).unwrap_or(Value::Null)
}

/// Tools hash: SHA-256 hex of the canonical tools JSON.
fn tools_hash(canonical_tools: &Value) -> String {
    sha256_hex(&serde_json::to_string(canonical_tools).unwrap_or_default())
}

fn unix_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Plain rendering of one canonical config value for a diff:
/// strings verbatim, unset (`null`) as empty, everything else as
/// its compact JSON.
fn render_config_value(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

/// Key-only rendering of an env/headers map for the diff (see
/// [`ConfigChange`]): values are NEVER rendered.
fn render_map_keys(map: Option<&Value>, baseline: Option<&Value>) -> String {
    let keys: Vec<String> = match map {
        Some(Value::Object(m)) => {
            let mut ks: Vec<String> = m.keys().cloned().collect();
            ks.sort();
            ks
        }
        _ => Vec::new(),
    };
    let annotated: Vec<String> = keys
        .iter()
        .map(|k| match baseline {
            // No baseline side (the `from` rendering): plain names.
            None => k.clone(),
            Some(Value::Object(base)) => match base.get(k) {
                None => format!("{k}+"),
                Some(v) if map.and_then(|m| m.get(k)) != Some(v) => format!("{k}*"),
                Some(_) => k.clone(),
            },
            Some(_) => k.clone(),
        })
        .collect();
    format!("keys:[{}]", annotated.join(","))
}

/// Field-by-field diff of two canonical config values.
fn diff_config(approved: &Value, current: &Value) -> Vec<ConfigChange> {
    let mut out = Vec::new();
    // `disabled_tools` is not diffed: it is excluded from the
    // canonical config (a user preference, not a server change),
    // so neither side of a current diff carries it. Legacy
    // baselines are stripped of it at load (see
    // `migrate_legacy_approvals`).
    for field in ["command", "args", "url", "transport", "disabled", "vendored"] {
        let from = approved.get(field);
        let to = current.get(field);
        if from != to {
            out.push(ConfigChange {
                field: field.to_string(),
                from: render_config_value(from),
                to: render_config_value(to),
            });
        }
    }
    for field in ["env", "headers"] {
        let from = approved.get(field);
        let to = current.get(field);
        if from != to {
            out.push(ConfigChange {
                field: field.to_string(),
                from: render_map_keys(from, None),
                to: render_map_keys(to, from),
            });
        }
    }
    out
}

/// Tool-set diff of two canonical tools values, by raw tool name.
fn diff_tools(approved: &Value, current: &Value) -> (Vec<String>, Vec<String>, Vec<String>) {
    fn by_name(v: &Value) -> BTreeMap<String, (String, Value)> {
        let mut map = BTreeMap::new();
        if let Some(arr) = v.as_array() {
            for t in arr {
                if let Some(name) = t.get("name").and_then(Value::as_str) {
                    map.insert(
                        name.to_string(),
                        (
                            t.get("description")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            t.get("inputSchema").cloned().unwrap_or(Value::Null),
                        ),
                    );
                }
            }
        }
        map
    }
    let a = by_name(approved);
    let c = by_name(current);
    // BTreeMap iteration is sorted, so all three lists come out sorted.
    let added: Vec<String> = c.keys().filter(|k| !a.contains_key(*k)).cloned().collect();
    let removed: Vec<String> = a.keys().filter(|k| !c.contains_key(*k)).cloned().collect();
    let changed: Vec<String> = c
        .iter()
        .filter(|(k, v)| a.get(*k).is_some_and(|av| av != *v))
        .map(|(k, _)| k.clone())
        .collect();
    (added, removed, changed)
}

/// Full approval diff: approved canonical snapshots vs current ones.
fn build_approval_diff(record: &ApprovalRecord, seen: &LastSeen) -> ApprovalDiff {
    let (tools_added, tools_removed, tools_changed) =
        diff_tools(&record.canonical_tools, &seen.canonical_tools);
    ApprovalDiff {
        config_changes: diff_config(&record.canonical_config, &seen.canonical_config),
        tools_added,
        tools_removed,
        tools_changed,
    }
}

/// Cap on the per-server stdio stderr buffer (lines).
const MAX_STDERR_LINES: usize = 200;
/// Each captured stderr line is truncated to this many chars.
const MAX_STDERR_LINE_CHARS: usize = 512;

/// Bounded ring buffer for one stdio server's stderr lines —
/// the stdio analogue of [`HttpShared`]'s stream log. Plain `std`
/// lock: the drain task must never await on it.
struct StderrBuffer {
    lines: std::sync::Mutex<VecDeque<String>>,
}

impl StderrBuffer {
    fn new() -> Self {
        Self {
            lines: std::sync::Mutex::new(VecDeque::new()),
        }
    }

    fn push(&self, line: String) {
        let line: String = line.chars().take(MAX_STDERR_LINE_CHARS).collect();
        if let Ok(mut g) = self.lines.lock() {
            if g.len() >= MAX_STDERR_LINES {
                g.pop_front();
            }
            g.push_back(line);
        }
    }

    fn snapshot(&self) -> Vec<String> {
        self.lines
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }
}

/// A live server subprocess with paired JSON-RPC request/response.
struct StdioServer {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    stdout: BufReader<tokio::process::ChildStdout>,
    next_id: u64,
    /// Captured stderr (bounded ring), filled by the drain task for
    /// the whole lifetime of this connection.
    stderr_log: Arc<StderrBuffer>,
    /// Protocol era of this connection (fixed at connect time by
    /// the discover probe or the manager's era-cache hint).
    era: McpEra,
    /// The server's advertised capabilities (from `server/discover`
    /// on modern connections; `{}` on legacy ones, whose
    /// `initialize` capabilities Boom never consumed).
    server_capabilities: Value,
}

impl StdioServer {
    /// Attach this server's own stderr tail to a connect-time error.
    /// When a server dies during the handshake, the transport error
    /// alone ("server closed stdout unexpectedly") tells the user
    /// nothing, while the server's final stderr lines usually name
    /// the exact cause (a missing API key, a missing directory, a
    /// config error). The enriched error is what the install review
    /// and the server status row surface, so the failure explains
    /// itself instead of arriving as silence or a bare stack.
    async fn with_stderr_context(&self, err: McpError) -> McpError {
        // The drain task may lag the child's death by a few ms; give
        // it a beat so the final lines are in the buffer.
        tokio::time::sleep(Duration::from_millis(150)).await;
        let lines = self.stderr_log.snapshot();
        let clean: Vec<&str> = lines
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if clean.is_empty() {
            return err;
        }
        // Many servers print their real error FIRST and then dump a
        // usage/help text (cobra-style CLIs, arg parsers): the tail
        // alone would show only help fragments. When an early line
        // looks like the actual error, lead with it and fill the
        // remaining slots from the tail.
        let head_error = clean.iter().take(3).find(|l| {
            let low = l.to_ascii_lowercase();
            low.starts_with("error") || low.contains("error:") || low.contains("fatal")
        });
        let mut picked: Vec<&str> = Vec::new();
        if let Some(h) = head_error {
            picked.push(h);
        }
        let fill = 3 - picked.len();
        for l in clean.iter().rev().take(fill).collect::<Vec<_>>().iter().rev() {
            if !picked.contains(l) {
                picked.push(l);
            }
        }
        McpError::Other(format!(
            "{err} — the server printed: {}",
            picked.join(" | ")
        ))
    }

    /// Send one JSON-RPC request and wait for the matching `id`
    /// response, preserving a JSON-RPC error's code and `data`.
    /// Server notifications / unrelated messages are skipped. On a
    /// modern-era connection the request carries the `_meta`
    /// envelope; on a legacy one the wire bytes are exactly what
    /// they have always been.
    async fn rpc_full(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<RpcOutcome, McpError> {
        let params = if self.era == McpEra::Modern {
            with_modern_meta(&params, env!("CARGO_PKG_VERSION"))
        } else {
            params
        };
        self.next_id += 1;
        let id = self.next_id;
        let mut line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .map_err(|e| McpError::Other(format!("mcp: failed to encode request: {e}")))?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| McpError::Other(format!("mcp: failed to write to server: {e}")))?;

        loop {
            let mut buf = String::new();
            let n = tokio::time::timeout(timeout, self.stdout.read_line(&mut buf))
                .await
                .map_err(|_| McpError::Timeout(timeout.as_secs()))?
                .map_err(|e| McpError::Other(format!("mcp: failed to read server: {e}")))?;
            if n == 0 {
                return Err(McpError::Other(
                    "mcp: server closed stdout unexpectedly".to_string(),
                ));
            }
            let msg: Value = match serde_json::from_str(&buf) {
                Ok(m) => m,
                Err(_) => continue, // not JSON — probably a log line; skip
            };
            if let Some(method) = msg.get("method").and_then(Value::as_str) {
                // A message carrying `method` is a notification or a
                // server→client REQUEST — never our response (a
                // response has no `method`). Notifications are
                // skipped, as before. A request, though, MUST be
                // answered or the server blocks on it until its own
                // timeout: mirror the HTTP stream path — answer
                // `ping`, refuse everything else (this client cannot
                // serve sampling/roots, and legacy elicitation has
                // no answerer on this seam; MRTR is the modern path).
                if let Some(rid) = msg.get("id") {
                    let reply = if method == "ping" {
                        json!({"jsonrpc": "2.0", "id": rid, "result": {}})
                    } else {
                        json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "error": {
                                "code": -32601,
                                "message": format!("method not found: {method}"),
                            },
                        })
                    };
                    let mut line = serde_json::to_string(&reply).map_err(|e| {
                        McpError::Other(format!("mcp: failed to encode reply: {e}"))
                    })?;
                    line.push('\n');
                    self.stdin
                        .write_all(line.as_bytes())
                        .await
                        .map_err(|e| {
                            McpError::Other(format!("mcp: failed to reply to server: {e}"))
                        })?;
                }
                continue;
            }
            if msg.get("id") != Some(&json!(id)) {
                continue; // stale response (not the id we await)
            }
            if let Some(err) = msg.get("error") {
                return Ok(RpcOutcome::Error(rpc_error_info(err)));
            }
            return Ok(RpcOutcome::Result(
                msg.get("result").cloned().unwrap_or(Value::Null),
            ));
        }
    }

    /// Send one JSON-RPC request and wait for the matching `id` response.
    /// Server notifications / unrelated messages are skipped.
    async fn rpc(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, McpError> {
        self.rpc_full(method, params, timeout)
            .await?
            .into_result()
    }

    /// Fire-and-forget JSON-RPC notification (no `id`, no response).
    async fn notify(&mut self, method: &str) -> Result<(), McpError> {
        let mut line = serde_json::to_string(&json!({"jsonrpc": "2.0", "method": method}))
            .map_err(|e| McpError::Other(format!("mcp: failed to encode notification: {e}")))?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| McpError::Other(format!("mcp: failed to notify server: {e}")))?;
        Ok(())
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

/// On Windows, a console process spawned from the GUI app gets its
/// own black console window; CREATE_NO_WINDOW keeps helper processes
/// headless. Private copy of boom-core's `tools::hide_console_window`
/// — this crate must not depend on boom-core. No-op elsewhere.
fn hide_console_window(cmd: &mut Command) {
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
}

/// Baseline environment keys an MCP stdio server may inherit from
/// Boom's own process. Everything else — provider API keys, tokens,
/// session secrets — is scrubbed: children get ONLY this allowlist
/// plus their per-server `env` config. Matching is case-insensitive
/// (harmless on Unix, correct for Windows' `Path`), and any `LC_*`
/// locale key also passes.
const CHILD_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "USERPROFILE",
    "HOMEDRIVE",
    "SystemRoot",
    "SystemDrive",
    "TEMP",
    "TMP",
    "TMPDIR",
    "LANG",
    // Proxy routing config. These are NOT provider secrets: they
    // describe how THIS machine reaches the network, and stdio
    // servers (above all `npx`, which must download its package on
    // first run) cannot reach any registry without them on a
    // proxied network. Stripping them deadlocked fresh catalog
    // installs: the child stalled on a direct connection until the
    // initialize timeout, while the same package initialized in
    // seconds from a shell that inherited the proxy (verified
    // empirically: cold-cache `npx` produced nothing in 60 s
    // without a proxy, and started in ~18 s with one).
    "http_proxy",
    "https_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "all_proxy",
    "ALL_PROXY",
    "no_proxy",
    "NO_PROXY",
    // TLS trust + proxy-operation config for the same reason: on a
    // TLS-intercepting egress proxy (this VM's setup), the proxy
    // vars alone are NOT enough — Node refuses/stalls on the
    // proxied TLS handshake without the custom CA bundle, and
    // npm's fetch retries then outlast any handshake timeout
    // (verified live: with proxy vars passed but these stripped,
    // a cold `npx` install still timed out at 90 s; the same
    // command from a shell carrying them finished in ~18 s).
    // These are filesystem paths and boolean flags, never secrets.
    // Deliberately NOT passed: `NODE_OPTIONS` (it injects code
    // into every Node child — a parent-env code path has no
    // business reaching arbitrary installed servers).
    "NODE_EXTRA_CA_CERTS",
    "NODE_USE_ENV_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "GIT_SSL_CAINFO",
];

fn env_key_allowed(key: &str) -> bool {
    CHILD_ENV_ALLOWLIST.iter().any(|k| k.eq_ignore_ascii_case(key))
        || key.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("LC_"))
}

/// Set `key` in `env`, replacing any existing entry whose key matches
/// case-insensitively (the replacement keeps the new key spelling).
fn env_set(env: &mut Vec<(String, String)>, key: &str, value: String) {
    env.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
    env.push((key.to_string(), value));
}

/// Assemble the environment for a stdio MCP server child process
/// (pure — unit-testable without spawning):
///
/// 1. Start from the allowlisted subset of `parent` (see
///    [`CHILD_ENV_ALLOWLIST`] + `LC_*`).
/// 2. When `bin_dir` is given (bundled Node runtime), prepend it to
///    the allowlisted `PATH` so servers that shell out to `node`
///    find the same runtime; without it, `PATH` passes through.
/// 3. Apply the per-server `cfg_env` entries LAST — config wins over
///    the baseline on key conflicts.
fn assemble_child_env(
    parent: &[(String, String)],
    cfg_env: &HashMap<String, String>,
    bin_dir: Option<&Path>,
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = Vec::new();
    for (k, v) in parent {
        if env_key_allowed(k) && !env.iter().any(|(ek, _)| ek.eq_ignore_ascii_case(k)) {
            env.push((k.clone(), v.clone()));
        }
    }
    if let Some(bin_dir) = bin_dir {
        let parent_path = env
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
            .map(|(_, v)| v.clone());
        let mut paths: Vec<PathBuf> = vec![bin_dir.to_path_buf()];
        if let Some(p) = parent_path.as_deref() {
            if !p.is_empty() {
                paths.extend(std::env::split_paths(p));
            }
        }
        let joined = std::env::join_paths(paths)
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|_| match parent_path.as_deref() {
                Some(p) if !p.is_empty() => {
                    let sep = if cfg!(windows) { ";" } else { ":" };
                    format!("{}{sep}{p}", bin_dir.display())
                }
                _ => bin_dir.display().to_string(),
            });
        env_set(&mut env, "PATH", joined);
    }
    for (k, v) in cfg_env {
        env_set(&mut env, k, v.clone());
    }
    env
}

/// What the manager's era cache remembers about one server: the
/// era verdict of its last successful connection plus, for modern
/// connections, the capabilities the server advertised (the Tasks
/// gate needs them without re-probing). Threaded into the connect
/// functions as a hint: a hinted connection skips the discover
/// probe entirely (and, for a modern hint, the legacy handshake).
pub(crate) type EraHint = Option<(McpEra, Value)>;

/// Spawn the server process and run the MCP handshake.
/// Bare `node`/`npx`/`npm` commands are transparently rewritten to the
/// bundled portable runtime when installed (see [`node_runtime`]).
async fn spawn_server(cfg: &McpServerConfig) -> Result<StdioServer, McpError> {
    spawn_server_with_hint(cfg, None).await
}

/// [`spawn_server`] with an era-cache hint. Without a hint the
/// connection opens with the modern-era discover probe (the
/// versioning spec's stdio backward-compatibility rule): a modern
/// answer fixes the era as modern and NO `initialize` is sent; any
/// non-modern outcome falls back to the legacy handshake, whose
/// wire behavior is then exactly what it has always been.
async fn spawn_server_with_hint(
    cfg: &McpServerConfig,
    era_hint: EraHint,
) -> Result<StdioServer, McpError> {
    if cfg.command.trim().is_empty() {
        return Err(McpError::InvalidArgs(
            "mcp: server command is empty".to_string(),
        ));
    }
    let resolved = node_runtime::resolve_mcp_command(&cfg.command)?;
    // The child environment is built explicitly (env_clear + allowlist
    // + per-server env): MCP servers must NOT inherit Boom's process
    // environment, which carries provider API keys and other secrets.
    // The bundled bin dir goes first on PATH so servers that shell out
    // to `node` find the same runtime.
    let parent_env: Vec<(String, String)> = std::env::vars().collect();
    let child_env = assemble_child_env(&parent_env, &cfg.env, resolved.bin_dir.as_deref());
    let mut cmd = Command::new(&resolved.exe);
    hide_console_window(&mut cmd);
    if !resolved.prefix_args.is_empty() {
        cmd.args(&resolved.prefix_args);
    }
    cmd.args(&cfg.args);
    cmd.env_clear();
    cmd.envs(child_env);
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            McpError::Other(format!("mcp: failed to spawn '{}': {e}", cfg.command))
        })?;

    let stdin = child.stdin.take().ok_or_else(|| {
        McpError::Other("mcp: failed to open server stdin".to_string())
    })?;
    let stdout = child.stdout.take().ok_or_else(|| {
        McpError::Other("mcp: failed to open server stdout".to_string())
    })?;
    // Drain stderr in the background so a chatty server can never block
    // on a full pipe — and capture each line into a bounded ring
    // buffer so `server_log` / statuses can show what the server
    // complained about. Draining is unconditional: the buffer drops
    // its oldest lines when full, never back-pressures the pipe.
    let stderr_log = Arc::new(StderrBuffer::new());
    if let Some(stderr) = child.stderr.take() {
        let drain_buf = Arc::clone(&stderr_log);
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            let mut buf = String::new();
            loop {
                buf.clear();
                match reader.read_line(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line = buf.trim_end_matches(['\n', '\r']).to_string();
                        drain_buf.push(line);
                    }
                }
            }
        });
    }

    // The connection starts in the modern posture: the discover
    // probe (when one runs) carries the `_meta` envelope, and a
    // modern verdict simply keeps this era. A legacy verdict flips
    // the era BEFORE the handshake, so every legacy byte that
    // follows is exactly the pre-modern wire shape.
    let mut srv = StdioServer {
        child,
        stdin,
        stdout: BufReader::new(stdout),
        next_id: 0,
        stderr_log,
        era: McpEra::Modern,
        server_capabilities: json!({}),
    };
    match era_hint {
        Some((McpEra::Modern, caps)) => {
            // Cached modern verdict: no probe, no handshake.
            srv.server_capabilities = caps;
            return Ok(srv);
        }
        Some((McpEra::Legacy, _)) => {
            srv.era = McpEra::Legacy;
        }
        None => {
            let probe = srv
                .rpc_full("server/discover", json!({}), DISCOVER_PROBE_TIMEOUT)
                .await;
            match judge_probe(probe) {
                Ok(ProbeVerdict::Modern(caps)) => {
                    srv.server_capabilities = caps;
                    return Ok(srv);
                }
                Ok(ProbeVerdict::Unsupported(versions)) => {
                    let _ = srv.child.kill().await;
                    return Err(unsupported_versions_error(&versions));
                }
                Ok(ProbeVerdict::Legacy) => {
                    srv.era = McpEra::Legacy;
                }
                Err(e) => return Err(srv.with_stderr_context(e).await),
            }
        }
    }
    if let Err(e) = srv
        .rpc(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "boom", "version": env!("CARGO_PKG_VERSION")},
            }),
            HANDSHAKE_TIMEOUT,
        )
        .await
    {
        return Err(srv
            .with_stderr_context(McpError::Other(format!(
                "mcp: initialize failed: {e}"
            )))
            .await);
    }
    srv.notify("notifications/initialized").await?;
    Ok(srv)
}

/// Why one HTTP attempt failed, distinguishing a dead session (worth a
/// re-initialize + one retry) from a plain tool error.
enum RpcFailure {
    /// HTTP 404 on a request that carried an `Mcp-Session-Id`: the
    /// server has forgotten the session (restart, expiry, …).
    StaleSession,
    Tool(McpError),
}

impl From<McpError> for RpcFailure {
    fn from(e: McpError) -> Self {
        RpcFailure::Tool(e)
    }
}

/// A connected MCP server over Streamable HTTP.
///
/// HTTP is stateless per request, so unlike the stdio transport there
/// is no process to keep alive: "running" means an `initialize`
/// handshake has completed against the endpoint, and "restart" means
/// dropping the cached session id (and, at the manager level, the tool
/// list) and re-initializing on next use. Session handling follows the
/// Streamable HTTP spec: an `Mcp-Session-Id` returned by the server is
/// echoed on every later request, and a 404 for a request carrying a
/// session id means the session is gone — re-initialize once and retry
/// the call once.
struct HttpServer {
    client: reqwest::Client,
    url: String,
    /// Configured extra headers (reserved protocol headers filtered
    /// out). Values may be API keys: they are only ever sent to the
    /// configured origin and never logged.
    headers: Vec<(String, String)>,
    /// State shared with the server-initiated SSE stream task, which
    /// lives outside the connection mutex (it is a long-lived read):
    /// session id, last event id, list-changed flag, log buffer.
    shared: Arc<HttpShared>,
    /// Signals the stream task to stop (shutdown / drop).
    stream_stop: tokio::sync::watch::Sender<bool>,
    next_id: u64,
    initialized: bool,
    /// Protocol era of this connection (fixed at connect time by
    /// the discover probe or the manager's era-cache hint). Modern
    /// connections never run `initialize`, never carry a session
    /// id, and never open the server-initiated GET stream (the
    /// modern spec removed both); every request instead carries
    /// the `_meta` envelope plus the routing headers.
    era: McpEra,
    /// `Mcp-Param-*` headers for the ONE `tools/call` currently in
    /// flight (SEP-2243 `x-mcp-header` mirroring): set by the
    /// manager immediately before the call's RPC, applied by
    /// `post`, cleared by the manager as soon as the RPC returns —
    /// a stale value must never ride an unrelated request.
    call_headers: Vec<(String, String)>,
    /// The server's advertised capabilities (from `server/discover`
    /// on modern connections; `{}` on legacy ones).
    server_capabilities: Value,
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        // The connection is gone; its stream task must not linger.
        let _ = self.stream_stop.send(true);
    }
}

impl HttpServer {
    /// One HTTP round trip: POST `payload`, adopt any `Mcp-Session-Id`
    /// the server returns, and read the body. Returns
    /// (status, content-type, body text). On a modern-era connection
    /// the request also carries the spec's routing headers
    /// (`MCP-Protocol-Version`, `Mcp-Method`, and `Mcp-Name` for a
    /// `tools/call`, whose tool name `modern_name` provides); the
    /// session header is never sent (the modern era has none — and
    /// a legacy connection passes `modern_name: None` behavior by
    /// its era check, keeping its wire shape unchanged).
    async fn post(
        &mut self,
        payload: &Value,
        timeout: Duration,
        modern_ctx: Option<(&str, Option<&str>)>,
    ) -> Result<(reqwest::StatusCode, String, String), McpError> {
        let mut req = self
            .client
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream")
            .timeout(timeout)
            .json(payload);
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        for (k, v) in &self.call_headers {
            req = req.header(k.as_str(), v.as_str());
        }
        if self.era == McpEra::Modern {
            if let Some((method, name)) = modern_ctx {
                req = req
                    .header("MCP-Protocol-Version", MODERN_PROTOCOL_VERSION)
                    .header("Mcp-Method", method);
                if let Some(name) = name {
                    req = req.header("Mcp-Name", name);
                }
            }
        } else if let Some(sid) = self.shared.session_id() {
            req = req.header("Mcp-Session-Id", sid.as_str());
        }
        let resp = req.send().await.map_err(|e| http_send_error(e, timeout))?;
        let status = resp.status();
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            self.shared.set_session_id(Some(sid.to_string()));
        }
        let text = resp
            .text()
            .await
            .map_err(|e| http_send_error(e, timeout))?;
        Ok((status, content_type, text))
    }

    /// One JSON-RPC attempt, without the stale-session retry,
    /// preserving a JSON-RPC error's code and `data` (the era
    /// probe and the Tasks/MRTR machinery need them). HTTP-level
    /// failures (transport, non-success status, unparseable body)
    /// stay [`RpcFailure`]s exactly as before.
    async fn rpc_attempt_full(
        &mut self,
        method: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<RpcOutcome, RpcFailure> {
        self.next_id += 1;
        let id = self.next_id;
        let carried_session = self.shared.session_id().is_some();
        let params = if self.era == McpEra::Modern {
            with_modern_meta(params, env!("CARGO_PKG_VERSION"))
        } else {
            params.clone()
        };
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let tool_name = if method == "tools/call" {
            params.get("name").and_then(Value::as_str)
        } else {
            None
        };
        let (status, content_type, text) = self
            .post(&body, timeout, Some((method, tool_name)))
            .await?;
        if status == reqwest::StatusCode::NOT_FOUND && carried_session {
            return Err(RpcFailure::StaleSession);
        }
        if !status.is_success() {
            let excerpt: String = text.chars().take(200).collect();
            return Err(McpError::Other(format!(
                "mcp: server returned HTTP {status}: {excerpt}"
            ))
            .into());
        }
        let msg = if content_type.contains("text/event-stream") {
            sse_message_for_id(&text, id).ok_or_else(|| {
                RpcFailure::Tool(McpError::Other(
                    "mcp: no response with a matching id in the event stream".to_string(),
                ))
            })?
        } else {
            serde_json::from_str::<Value>(&text).map_err(|e| {
                RpcFailure::Tool(McpError::Other(format!(
                    "mcp: invalid JSON response from server: {e}"
                )))
            })?
        };
        if let Some(err) = msg.get("error") {
            return Ok(RpcOutcome::Error(rpc_error_info(err)));
        }
        Ok(RpcOutcome::Result(
            msg.get("result").cloned().unwrap_or(Value::Null),
        ))
    }

    /// One JSON-RPC attempt, without the stale-session retry —
    /// the flattened legacy contract over [`Self::rpc_attempt_full`].
    async fn rpc_attempt(
        &mut self,
        method: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<Value, RpcFailure> {
        match self.rpc_attempt_full(method, params, timeout).await? {
            RpcOutcome::Result(v) => Ok(v),
            RpcOutcome::Error(e) => Err(RpcFailure::Tool(e.into_mcp_error())),
        }
    }

    /// Send one JSON-RPC request and wait for the matching `id`
    /// response, preserving error codes — same stale-session
    /// recovery as [`Self::rpc`]: on a 404 for a request that
    /// carried a session id, re-initialize once and retry once.
    /// (Modern connections never carry a session, so the recovery
    /// path is unreachable for them by construction.)
    async fn rpc_full(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<RpcOutcome, McpError> {
        match self.rpc_attempt_full(method, &params, timeout).await {
            Ok(o) => Ok(o),
            Err(RpcFailure::StaleSession) => {
                self.initialize().await?;
                match self.rpc_attempt_full(method, &params, timeout).await {
                    Ok(o) => Ok(o),
                    Err(RpcFailure::StaleSession) => Err(McpError::Other(
                        "mcp: server dropped the session again right after \
                         re-initialize (HTTP 404)"
                            .to_string(),
                    )),
                    Err(RpcFailure::Tool(e)) => Err(e),
                }
            }
            Err(RpcFailure::Tool(e)) => Err(e),
        }
    }

    /// Send one JSON-RPC request and wait for the matching `id`
    /// response — same contract as [`StdioServer::rpc`], plus the
    /// spec's stale-session recovery: on a 404 for a request that
    /// carried a session id, re-initialize once and retry once.
    async fn rpc(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, McpError> {
        self.rpc_full(method, params, timeout).await?.into_result()
    }

    /// Fire-and-forget JSON-RPC notification (no `id`; the spec answer
    /// is 202 Accepted with no body — any 2xx is fine).
    async fn notify(&mut self, method: &str) -> Result<(), McpError> {
        let body = json!({"jsonrpc": "2.0", "method": method});
        let (status, _, _) = self.post(&body, HANDSHAKE_TIMEOUT, None).await?;
        if status.is_success() {
            Ok(())
        } else {
            Err(McpError::Other(format!(
                "mcp: notification '{method}' rejected: HTTP {status}"
            )))
        }
    }

    /// The `initialize` + `notifications/initialized` handshake, with
    /// the same parameters and error shape as the stdio path.
    async fn initialize(&mut self) -> Result<(), McpError> {
        self.shared.set_session_id(None);
        self.initialized = false;
        let params = json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "boom", "version": env!("CARGO_PKG_VERSION")},
        });
        match self.rpc_attempt("initialize", &params, HANDSHAKE_TIMEOUT).await {
            Ok(_) => {}
            Err(RpcFailure::Tool(e)) => {
                return Err(McpError::Other(format!("mcp: initialize failed: {e}")));
            }
            Err(RpcFailure::StaleSession) => {
                return Err(McpError::Other(
                    "mcp: initialize failed: server returned HTTP 404".to_string(),
                ));
            }
        }
        self.notify("notifications/initialized").await?;
        self.initialized = true;
        Ok(())
    }
}

/// Map a reqwest failure onto the stdio path's error shapes: a
/// deadline is [`McpError::Timeout`], anything else is `Other`.
/// reqwest error text never contains request headers, so configured
/// secrets cannot leak through it.
fn http_send_error(e: reqwest::Error, timeout: Duration) -> McpError {
    if e.is_timeout() {
        McpError::Timeout(timeout.as_secs())
    } else {
        McpError::Other(format!("mcp: HTTP request failed: {e}"))
    }
}

/// Headers the transport itself owns; a configured copy would corrupt
/// the protocol, so configs cannot override them.
fn is_reserved_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "accept"
            | "content-type"
            | "content-length"
            | "host"
            | "connection"
            | "mcp-session-id"
            | "mcp-protocol-version"
            | "mcp-method"
            | "mcp-name"
    )
}

/// Pull the JSON-RPC message with `id` out of an SSE body. Events are
/// separated by blank lines and each event's `data:` lines
/// concatenate; notifications and responses to other ids are ignored,
/// mirroring the stdio reader.
fn sse_message_for_id(text: &str, id: u64) -> Option<Value> {
    let want = json!(id);
    let check = |data: &str| -> Option<Value> {
        let msg: Value = serde_json::from_str(data).ok()?;
        if msg.get("id") == Some(&want) {
            Some(msg)
        } else {
            None
        }
    };
    let mut data = String::new();
    for line in text.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            if let Some(m) = check(&data) {
                return Some(m);
            }
            data.clear();
        } else if let Some(d) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(d.strip_prefix(' ').unwrap_or(d));
        }
    }
    check(&data)
}

/// Cap on the per-server `notifications/message` log buffer.
const MAX_STREAM_LOG_LINES: usize = 100;
/// How many log lines a status snapshot carries.
const STATUS_LOG_LINES: usize = 10;
/// Reconnect attempts for a dropped GET stream before the client
/// gives up and degrades to plain request/response.
const MAX_STREAM_RECONNECTS: u32 = 3;
/// Backoff between stream reconnect attempts (indexed by the
/// consecutive-failure count, clamped at the last step); a server
/// `retry:` field overrides it within [`MIN_STREAM_RETRY_MS`]..=
/// [`MAX_STREAM_RETRY_MS`].
const STREAM_RECONNECT_BACKOFF_MS: [u64; 3] = [250, 1_000, 4_000];
const MIN_STREAM_RETRY_MS: u64 = 100;
const MAX_STREAM_RETRY_MS: u64 = 30_000;
/// Timeout for POSTing a reply to a server-initiated request, so a
/// hung endpoint can never wedge the stream task.
const STREAM_REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// State shared between an [`HttpServer`] (the request/response
/// path, behind the connection mutex) and its server-initiated SSE
/// stream task (a long-lived read that cannot hold that mutex).
/// Everything the stream needs or produces goes through here;
/// locks are plain `std` ones because contention is negligible and
/// the stream task must never await on connection state.
struct HttpShared {
    /// Current `Mcp-Session-Id`, mirrored from the connection so the
    /// stream and its replies ride the same session as POSTs.
    session_id: std::sync::RwLock<Option<String>>,
    /// Last SSE event id seen on the stream; sent as `Last-Event-ID`
    /// when the stream reconnects (Streamable HTTP resumability).
    last_event_id: std::sync::RwLock<Option<String>>,
    /// Reconnect delay (ms) asked for by the server's `retry:` field.
    retry_hint_ms: std::sync::RwLock<Option<u64>>,
    /// Set by `notifications/tools/list_changed`; consumed (cleared)
    /// by the next successful `tools/list` refresh.
    tools_dirty: std::sync::atomic::AtomicBool,
    /// Bounded ring of `notifications/message` log lines, oldest first.
    log: std::sync::Mutex<VecDeque<String>>,
    /// Whether the GET stream is connected right now.
    stream_connected: std::sync::atomic::AtomicBool,
}

impl HttpShared {
    fn new() -> Self {
        Self {
            session_id: std::sync::RwLock::new(None),
            last_event_id: std::sync::RwLock::new(None),
            retry_hint_ms: std::sync::RwLock::new(None),
            tools_dirty: std::sync::atomic::AtomicBool::new(false),
            log: std::sync::Mutex::new(VecDeque::new()),
            stream_connected: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn session_id(&self) -> Option<String> {
        self.session_id.read().ok().and_then(|g| g.clone())
    }

    fn set_session_id(&self, sid: Option<String>) {
        if let Ok(mut g) = self.session_id.write() {
            *g = sid;
        }
    }

    fn last_event_id(&self) -> Option<String> {
        self.last_event_id.read().ok().and_then(|g| g.clone())
    }

    fn set_last_event_id(&self, id: String) {
        if let Ok(mut g) = self.last_event_id.write() {
            *g = Some(id);
        }
    }

    fn take_retry_hint(&self) -> Option<u64> {
        self.retry_hint_ms.write().ok().and_then(|mut g| g.take())
    }

    fn set_retry_hint(&self, ms: u64) {
        if let Ok(mut g) = self.retry_hint_ms.write() {
            *g = Some(ms.clamp(MIN_STREAM_RETRY_MS, MAX_STREAM_RETRY_MS));
        }
    }

    fn push_log(&self, line: String) {
        if let Ok(mut g) = self.log.lock() {
            if g.len() >= MAX_STREAM_LOG_LINES {
                g.pop_front();
            }
            g.push_back(line);
        }
    }

    fn log_snapshot(&self) -> Vec<String> {
        self.log
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }
}

/// One parsed SSE event from the server-initiated stream.
struct SseEvent {
    /// The stream's last event id at dispatch time (SSE semantics:
    /// an `id:` field updates it for every following event).
    id: Option<String>,
    /// The `event:` field, when the server sent one. The Streamable
    /// HTTP standalone stream never names its events; the legacy SSE
    /// transport does (`endpoint` / `message`), so the parser keeps it.
    event: Option<String>,
    data: String,
    retry_ms: Option<u64>,
}

/// Incremental SSE parser over raw bytes. Lines are extracted only
/// once their `\n` arrives, so a multi-byte character split across
/// chunks is always whole by the time its line is decoded.
struct SseParser {
    buf: Vec<u8>,
    data: String,
    event_type: Option<String>,
    retry_ms: Option<u64>,
    last_id: Option<String>,
}

impl SseParser {
    fn new() -> Self {
        Self {
            buf: Vec::new(),
            data: String::new(),
            event_type: None,
            retry_ms: None,
            last_id: None,
        }
    }

    /// Feed one chunk; returns the events completed by it.
    fn feed(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
            let line_bytes: Vec<u8> = self.buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line_bytes);
            let line = line.trim_end_matches(['\n', '\r']);
            if line.is_empty() {
                // Blank line: dispatch the pending event, if any.
                if !self.data.is_empty() {
                    out.push(SseEvent {
                        id: self.last_id.clone(),
                        event: self.event_type.take(),
                        data: std::mem::take(&mut self.data),
                        retry_ms: self.retry_ms.take(),
                    });
                } else {
                    self.event_type = None;
                    self.retry_ms = None;
                }
                continue;
            }
            if line.starts_with(':') {
                continue; // comment / keep-alive
            }
            let (field, value) = match line.split_once(':') {
                Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
                None => (line, ""),
            };
            match field {
                "data" => {
                    if !self.data.is_empty() {
                        self.data.push('\n');
                    }
                    self.data.push_str(value);
                }
                "id" => {
                    if !value.contains('\0') {
                        self.last_id = Some(value.to_string());
                    }
                }
                "retry" => {
                    if let Ok(ms) = value.parse::<u64>() {
                        self.retry_ms = Some(ms);
                    }
                }
                "event" => {
                    self.event_type = Some(value.to_string());
                }
                _ => {} // Unknown fields need no handling.
            }
        }
        out
    }
}

/// How one GET-stream attempt ended.
enum StreamOutcome {
    /// Stop signalled (shutdown / connection dropped).
    Stopped,
    /// The server offers no standalone stream (405, or a non-SSE
    /// answer): never retry — request/response is unaffected.
    NoStream,
    /// The stream ended or failed: worth a bounded reconnect.
    Ended,
}

/// Open the standalone GET stream for server-initiated messages in
/// the background. Fire-and-forget by design: any failure degrades
/// to today's request/response behavior and never surfaces as a
/// tool error.
fn spawn_server_stream(
    client: reqwest::Client,
    url: String,
    headers: Vec<(String, String)>,
    shared: Arc<HttpShared>,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    use std::sync::atomic::Ordering::SeqCst;
    tokio::spawn(async move {
        // Bounded reconnect: at most MAX_STREAM_RECONNECTS re-opens
        // after a stream ends/fails, then the task ends quietly and
        // the connection carries on request/response-only. A fresh
        // connection (reconnect/restart at the manager level) spawns
        // a fresh task with a fresh budget.
        let mut failures: u32 = 0;
        loop {
            if *stop_rx.borrow() {
                break;
            }
            let outcome =
                run_stream_once(&client, &url, &headers, &shared, &mut stop_rx).await;
            shared.stream_connected.store(false, SeqCst);
            match outcome {
                StreamOutcome::Stopped | StreamOutcome::NoStream => break,
                StreamOutcome::Ended => {
                    failures += 1;
                    if failures > MAX_STREAM_RECONNECTS {
                        break; // give up quietly
                    }
                    let backoff = shared.take_retry_hint().unwrap_or_else(|| {
                        STREAM_RECONNECT_BACKOFF_MS[(failures.min(3) - 1) as usize]
                    });
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(backoff)) => {}
                        _ = stop_rx.changed() => break,
                    }
                }
            }
        }
        shared.stream_connected.store(false, SeqCst);
    });
}

/// One GET-stream attempt: connect, then dispatch events until the
/// stream ends, fails, or a stop is signalled.
async fn run_stream_once(
    client: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    shared: &Arc<HttpShared>,
    stop_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> StreamOutcome {
    use std::sync::atomic::Ordering::SeqCst;
    let mut req = client
        .get(url)
        .header("Accept", "text/event-stream");
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    if let Some(sid) = shared.session_id() {
        req = req.header("Mcp-Session-Id", sid.as_str());
    }
    if let Some(eid) = shared.last_event_id() {
        req = req.header("Last-Event-ID", eid.as_str());
    }
    let mut resp = tokio::select! {
        r = req.send() => match r {
            Ok(r) => r,
            Err(_) => return StreamOutcome::Ended,
        },
        _ = stop_rx.changed() => return StreamOutcome::Stopped,
    };
    if resp.status() == reqwest::StatusCode::METHOD_NOT_ALLOWED {
        return StreamOutcome::NoStream;
    }
    if !resp.status().is_success() {
        return StreamOutcome::Ended;
    }
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if !content_type.contains("text/event-stream") {
        // The endpoint answered the GET as a plain request: no
        // standalone stream is offered.
        return StreamOutcome::NoStream;
    }
    shared.stream_connected.store(true, SeqCst);
    let mut parser = SseParser::new();
    loop {
        let chunk = tokio::select! {
            c = resp.chunk() => match c {
                Ok(Some(c)) => c,
                Ok(None) => return StreamOutcome::Ended, // server closed the stream
                Err(_) => return StreamOutcome::Ended,
            },
            _ = stop_rx.changed() => return StreamOutcome::Stopped,
        };
        for event in parser.feed(&chunk) {
            if let Some(id) = &event.id {
                shared.set_last_event_id(id.clone());
            }
            if let Some(ms) = event.retry_ms {
                shared.set_retry_hint(ms);
            }
            handle_stream_message(client, url, headers, shared, &event.data).await;
        }
    }
}

/// Dispatch one JSON-RPC message received on the GET stream:
/// notifications update shared state, server-initiated requests
/// get a reply POST (`ping` answered, anything else a
/// method-not-found error), responses are ignored (the client
/// never issues requests the server would answer here).
async fn handle_stream_message(
    client: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    shared: &Arc<HttpShared>,
    data: &str,
) {
    use std::sync::atomic::Ordering::SeqCst;
    let msg: Value = match serde_json::from_str(data) {
        Ok(m) => m,
        Err(_) => return, // not JSON — nothing actionable
    };
    let method = msg.get("method").and_then(Value::as_str);
    let id = msg.get("id").cloned();
    match (method, id) {
        (Some("ping"), Some(id)) => {
            post_stream_reply(
                client,
                url,
                headers,
                shared,
                &json!({"jsonrpc": "2.0", "id": id, "result": {}}),
            )
            .await;
        }
        (Some(m), Some(id)) => {
            post_stream_reply(
                client,
                url,
                headers,
                shared,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32601, "message": format!("method not found: {m}")},
                }),
            )
            .await;
        }
        (Some("notifications/tools/list_changed"), None) => {
            shared.tools_dirty.store(true, SeqCst);
        }
        (Some("notifications/message"), None) => {
            let params = msg.get("params");
            let level = params
                .and_then(|p| p.get("level"))
                .and_then(Value::as_str)
                .unwrap_or("info");
            let logger = params
                .and_then(|p| p.get("logger"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let data = params.and_then(|p| p.get("data"));
            let text = match data {
                Some(Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
                None => String::new(),
            };
            let line = if logger.is_empty() {
                format!("[{level}] {text}")
            } else {
                format!("[{level}] {logger}: {text}")
            };
            shared.push_log(line);
        }
        _ => {} // other notifications / stray responses: nothing to do
    }
}

/// POST a reply to a server-initiated request, on the same session
/// as every other request. Best-effort: a failed reply is dropped,
/// never propagated — the stream must not break over it.
async fn post_stream_reply(
    client: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    shared: &Arc<HttpShared>,
    payload: &Value,
) {
    let mut req = client
        .post(url)
        .header("Accept", "application/json, text/event-stream")
        .timeout(STREAM_REPLY_TIMEOUT)
        .json(payload);
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    if let Some(sid) = shared.session_id() {
        req = req.header("Mcp-Session-Id", sid.as_str());
    }
    let _ = req.send().await;
}

/// [`connect_http`] with an era-cache hint. Without a hint the
/// connection opens with a `server/discover` probe sent in the
/// modern posture (`_meta` envelope + routing headers): a modern
/// verdict means NO `initialize`, no session, and no GET stream;
/// any non-modern outcome falls back to the legacy handshake,
/// whose wire behavior is then exactly what it has always been.
/// A non-JSON-RPC rejection of the probe (a bare HTTP error from
/// a server that does not know the method) is judged as the
/// legacy signal it is, not as a connect failure — the legacy
/// handshake below produces the real error if the endpoint is
/// actually dead.
async fn connect_http_with_hint(
    cfg: &McpServerConfig,
    era_hint: EraHint,
) -> Result<HttpServer, McpError> {
    if cfg.url.trim().is_empty() {
        return Err(McpError::InvalidArgs(
            "mcp: server url is empty".to_string(),
        ));
    }
    let client = reqwest::Client::builder()
        // MCP endpoints are operator-configured (very often localhost).
        // Ignoring the env proxy keeps configured auth headers
        // end-to-end with the origin and makes localhost servers
        // reachable in proxied environments.
        .no_proxy()
        .build()
        .map_err(|e| McpError::Other(format!("mcp: failed to build HTTP client: {e}")))?;
    let mut headers: Vec<(String, String)> = cfg
        .headers
        .iter()
        .filter(|(k, _)| !is_reserved_header(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    headers.sort();
    let shared = Arc::new(HttpShared::new());
    let (stream_stop, stop_rx) = tokio::sync::watch::channel(false);
    let mut srv = HttpServer {
        client: client.clone(),
        url: cfg.url.clone(),
        headers: headers.clone(),
        shared: shared.clone(),
        stream_stop,
        next_id: 0,
        initialized: false,
        era: McpEra::Modern,
        server_capabilities: json!({}),
        call_headers: Vec::new(),
    };
    let stream_client = client;
    let stream_url = cfg.url.clone();
    match era_hint {
        Some((McpEra::Modern, caps)) => {
            // Cached modern verdict: no probe, no handshake, no
            // stream. "Running" for a modern connection is this
            // state itself — there is nothing to initialize.
            srv.server_capabilities = caps;
            srv.initialized = true;
            return Ok(srv);
        }
        Some((McpEra::Legacy, _)) => {
            srv.era = McpEra::Legacy;
        }
        None => {
            let probe = match srv
                .rpc_attempt_full("server/discover", &json!({}), DISCOVER_PROBE_TIMEOUT)
                .await
            {
                Ok(o) => Ok(o),
                Err(RpcFailure::Tool(e)) => Ok(RpcOutcome::Error(RpcErrorInfo {
                    code: -32601,
                    message: e.to_string(),
                    data: None,
                })),
                Err(RpcFailure::StaleSession) => Ok(RpcOutcome::Error(RpcErrorInfo {
                    code: -32601,
                    message: "probe answered with a stale-session 404".to_string(),
                    data: None,
                })),
            };
            match judge_probe(probe)? {
                ProbeVerdict::Modern(caps) => {
                    srv.server_capabilities = caps;
                    srv.initialized = true;
                    return Ok(srv);
                }
                ProbeVerdict::Unsupported(versions) => {
                    return Err(unsupported_versions_error(&versions));
                }
                ProbeVerdict::Legacy => {
                    srv.era = McpEra::Legacy;
                }
            }
        }
    }
    srv.initialize().await?;
    // The handshake is done and the session id (if any) is in the
    // shared state: open the server-initiated GET stream alongside.
    // It is strictly opportunistic — see spawn_server_stream.
    spawn_server_stream(stream_client, stream_url, headers, shared, stop_rx);
    Ok(srv)
}

// ---------------------------------------------------------------------
// Legacy SSE transport (MCP 2024-11-05 "HTTP with SSE")
// ---------------------------------------------------------------------

/// A connected MCP server over the legacy HTTP+SSE transport.
///
/// Wire shape (the pre-Streamable-HTTP spec): the client opens ONE
/// long-lived `GET <url>` event stream. The server's first event is
/// `event: endpoint` whose data is the (possibly relative) URL every
/// JSON-RPC message is POSTed to; POSTs are answered `202 Accepted`
/// with no body, and the actual responses arrive as `event: message`
/// on the GET stream, matched to requests by JSON-RPC id through a
/// pending map. Unlike Streamable HTTP there is no session header and
/// no per-request response body.
struct SseServer {
    client: reqwest::Client,
    headers: Vec<(String, String)>,
    /// POST endpoint, set by the stream task when the `endpoint`
    /// event arrives.
    endpoint: Arc<std::sync::Mutex<Option<String>>>,
    /// Notified whenever `endpoint` is set.
    endpoint_ready: Arc<tokio::sync::Notify>,
    /// In-flight requests waiting for their stream response.
    pending: Arc<std::sync::Mutex<HashMap<u64, tokio::sync::oneshot::Sender<Value>>>>,
    stream_stop: tokio::sync::watch::Sender<bool>,
    next_id: u64,
    initialized: bool,
}

impl Drop for SseServer {
    fn drop(&mut self) {
        let _ = self.stream_stop.send(true);
    }
}

impl SseServer {
    /// Wait (bounded) for the stream task to learn the POST endpoint.
    async fn wait_endpoint(&self, timeout: Duration) -> Result<String, McpError> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(ep) = self.endpoint.lock().unwrap().clone() {
                return Ok(ep);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(McpError::Timeout(timeout.as_secs()));
            }
            let notified = self.endpoint_ready.notified();
            tokio::pin!(notified);
            // Re-check after arming the notification so an endpoint
            // that lands between the first check and the arm is not
            // missed (Notify stores one permit via notify_waiters
            // only for already-registered waiters).
            if self.endpoint.lock().unwrap().is_some() {
                continue;
            }
            let _ = tokio::time::timeout_at(deadline, notified).await;
        }
    }

    async fn post(&self, payload: &Value, timeout: Duration) -> Result<(), McpError> {
        let url = self.wait_endpoint(timeout).await?;
        let mut req = self
            .client
            .post(&url)
            .header("Accept", "application/json, text/event-stream")
            .timeout(timeout)
            .json(payload);
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req.send().await.map_err(|e| http_send_error(e, timeout))?;
        let status = resp.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(McpError::Other(format!(
                "mcp: SSE endpoint POST rejected: HTTP {status}"
            )))
        }
    }

    async fn rpc(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, McpError> {
        self.next_id += 1;
        let id = self.next_id;
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(e) = self.post(&body, timeout).await {
            self.pending.lock().unwrap().remove(&id);
            return Err(e);
        }
        let msg = match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(v)) => v,
            Ok(Err(_)) => {
                return Err(McpError::Other(
                    "mcp: SSE stream closed before a response arrived".to_string(),
                ));
            }
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                return Err(McpError::Timeout(timeout.as_secs()));
            }
        };
        if let Some(err) = msg.get("error") {
            return Err(McpError::Other(format!(
                "mcp: server error: {}",
                err.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
            )));
        }
        Ok(msg.get("result").cloned().unwrap_or(Value::Null))
    }

    async fn notify(&self, method: &str) -> Result<(), McpError> {
        let body = json!({"jsonrpc": "2.0", "method": method});
        self.post(&body, HANDSHAKE_TIMEOUT).await
    }

    async fn initialize(&mut self) -> Result<(), McpError> {
        let params = json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "boom", "version": env!("CARGO_PKG_VERSION")},
        });
        self.rpc("initialize", params, HANDSHAKE_TIMEOUT)
            .await
            .map_err(|e| McpError::Other(format!("mcp: initialize failed: {e}")))?;
        self.notify("notifications/initialized").await?;
        self.initialized = true;
        Ok(())
    }
}

/// Connect to a legacy-SSE MCP server: open the GET stream in the
/// background, then run the handshake (which first waits for the
/// server's `endpoint` event).
async fn connect_sse(cfg: &McpServerConfig) -> Result<SseServer, McpError> {
    if cfg.url.trim().is_empty() {
        return Err(McpError::InvalidArgs(
            "mcp: server url is empty".to_string(),
        ));
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .map_err(|e| McpError::Other(format!("mcp: failed to build HTTP client: {e}")))?;
    let mut headers: Vec<(String, String)> = cfg
        .headers
        .iter()
        .filter(|(k, _)| !is_reserved_header(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    headers.sort();
    let endpoint: Arc<std::sync::Mutex<Option<String>>> = Arc::new(std::sync::Mutex::new(None));
    let endpoint_ready = Arc::new(tokio::sync::Notify::new());
    let pending: Arc<std::sync::Mutex<HashMap<u64, tokio::sync::oneshot::Sender<Value>>>> =
        Arc::new(std::sync::Mutex::new(HashMap::new()));
    let (stream_stop, mut stop_rx) = tokio::sync::watch::channel(false);
    {
        let client = client.clone();
        let base_url = cfg.url.clone();
        let headers = headers.clone();
        let endpoint = endpoint.clone();
        let endpoint_ready = endpoint_ready.clone();
        let pending = pending.clone();
        tokio::spawn(async move {
            use futures_util::StreamExt;
            let mut req = client.get(&base_url).header("Accept", "text/event-stream");
            for (k, v) in &headers {
                req = req.header(k.as_str(), v.as_str());
            }
            let resp = match req.send().await {
                Ok(r) if r.status().is_success() => r,
                _ => return, // rpc waiters time out with a clear error
            };
            let mut stream = resp.bytes_stream();
            let mut parser = SseParser::new();
            loop {
                let chunk = tokio::select! {
                    c = stream.next() => c,
                    _ = stop_rx.changed() => break,
                };
                let Some(Ok(bytes)) = chunk else { break };
                for event in parser.feed(&bytes) {
                    let data = event.data.trim().to_string();
                    if event.event.as_deref() == Some("endpoint")
                        || endpoint.lock().unwrap().is_none()
                            && serde_json::from_str::<Value>(&data).is_err()
                            && (data.starts_with('/') || data.starts_with("http"))
                    {
                        // Legacy servers announce the message endpoint
                        // (relative to the stream URL) before anything
                        // else; resolve and publish it.
                        let resolved = reqwest::Url::parse(&base_url)
                            .and_then(|u| u.join(&data))
                            .map(|u| u.to_string())
                            .unwrap_or(data.clone());
                        *endpoint.lock().unwrap() = Some(resolved);
                        endpoint_ready.notify_waiters();
                        continue;
                    }
                    let Ok(msg) = serde_json::from_str::<Value>(&data) else {
                        continue;
                    };
                    if let Some(id) = msg.get("id").and_then(Value::as_u64) {
                        if msg.get("method").is_none() {
                            if let Some(tx) = pending.lock().unwrap().remove(&id) {
                                let _ = tx.send(msg);
                            }
                        }
                        // Server-initiated requests on the legacy
                        // transport are not answered in v1 (rare;
                        // `ping`-only servers still work for
                        // tools/list + tools/call, which is the
                        // contract the fixtures pin).
                    }
                }
            }
            // Stream ended: fail every waiter fast instead of letting
            // each one ride out its full timeout.
            pending.lock().unwrap().clear();
        });
    }
    let mut srv = SseServer {
        client,
        headers,
        endpoint,
        endpoint_ready,
        pending,
        stream_stop,
        next_id: 0,
        initialized: false,
    };
    srv.initialize().await?;
    Ok(srv)
}

/// Connect over whichever transport `cfg` selects. Shared by the
/// manager's lazy connect and by one-shot validation. The legacy
/// SSE transport predates the modern era entirely (the modern
/// spec removed it), so it ignores the era hint by construction.
async fn connect_any(cfg: &McpServerConfig, era_hint: EraHint) -> Result<ServerConnection, McpError> {
    // Vendored servers are provisioned first and spawned from
    // their provisioned tree (the prepared config carries the
    // absolute entry path); every other config dispatches exactly
    // as stored. This single hook covers manager connects,
    // `validate_config` and the health route, which all funnel
    // through here.
    let prepared;
    let effective: &McpServerConfig = if cfg.vendored.is_some() {
        prepared = crate::vendored::prepare_config(cfg).await?;
        &prepared
    } else {
        cfg
    };
    if effective.is_sse() {
        connect_sse(effective).await.map(ServerConnection::Sse)
    } else if effective.is_http() {
        connect_http_with_hint(effective, era_hint).await.map(ServerConnection::Http)
    } else {
        spawn_server_with_hint(effective, era_hint)
            .await
            .map(ServerConnection::Stdio)
            .map_err(hint_stdio_first_run)
    }
}

/// A stdio connect that died on a timeout — or on the closed pipe a
/// killed-mid-download child leaves behind — most often means the
/// first-run package download (npx/uvx fetching the server) is
/// still in flight: the marketplace audit measured exactly this on
/// large npm packages (first attempt dead at the handshake, retry
/// fine once the cache was warm). Say so, with the fix step,
/// instead of leaving a bare transport error. Skipped when the
/// server's own stderr already explained the failure
/// ([`StdioServer::with_stderr_context`]).
fn hint_stdio_first_run(e: McpError) -> McpError {
    let msg = e.to_string();
    let looks_like_slow_start =
        msg.contains("timeout") || msg.contains("closed stdout");
    if looks_like_slow_start && !msg.contains("the server printed:") {
        McpError::Other(format!(
            "{msg} (if this is the server's first run, its package may still \
             be downloading — wait a minute and try again)"
        ))
    } else {
        e
    }
}

// ---------------------------------------------------------------------
// One-shot live validation (install/review time)
// ---------------------------------------------------------------------

/// Outcome of a one-shot live check of a server config: a REAL
/// connect + `initialize` + `tools/list`, plus schema sanity on the
/// served tools. Produced by [`validate_config`]; serialised by the
/// `POST /api/mcp/validate` route for the install review.
#[derive(Clone, Debug, Serialize)]
pub struct ValidationReport {
    pub ok: bool,
    /// `"stdio"` | `"http"` | `"sse"`.
    pub transport: String,
    /// Protocol era the live connection negotiated: `"modern"`
    /// (2026-07-28) or `"legacy"`. `None` when no connection was
    /// established (config refused before connect, or connect
    /// itself failed) — the era is only knowable from a live probe.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub era: Option<String>,
    /// Tool names exactly as served (raw, unprefixed).
    pub tools: Vec<String>,
    pub tool_count: usize,
    /// Non-fatal schema sanity notes (missing schema, duplicate
    /// names are fatal and land in `error` instead).
    pub warnings: Vec<String>,
    /// The failure, when `ok` is false. Never contains env/header
    /// values: transport errors are built from status lines and
    /// JSON-RPC error messages only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Wire name of a protocol era for API payloads (`ValidationReport`,
/// `McpServerStatus`): `"modern"` (2026-07-28) or `"legacy"`.
pub(crate) fn era_name(era: McpEra) -> &'static str {
    match era {
        McpEra::Modern => "modern",
        McpEra::Legacy => "legacy",
    }
}

/// Validate one server config against the LIVE server, without
/// touching any manager state: no config is written, no approval
/// baseline is created or moved, no tool cache is populated. The
/// connection is shut down before returning. This is the check the
/// install review runs so "Install" never silently yields a dead
/// server — a broken server is caught HERE, before it is installed.
pub async fn validate_config(cfg: &McpServerConfig) -> ValidationReport {
    let transport = if cfg.is_sse() {
        "sse"
    } else if cfg.is_http() {
        "http"
    } else {
        "stdio"
    }
    .to_string();
    let fail = |error: String| ValidationReport {
        ok: false,
        transport: transport.clone(),
        era: None,
        tools: Vec::new(),
        tool_count: 0,
        warnings: Vec::new(),
        error: Some(error),
    };
    if cfg.disabled {
        return fail("server is disabled in its config".to_string());
    }
    if cfg.is_remote() && cfg.url.trim().is_empty() {
        return fail("server needs a url".to_string());
    }
    if !cfg.is_remote() && cfg.command.trim().is_empty() {
        return fail("server needs a command".to_string());
    }
    let mut conn = match connect_any(cfg, None).await {
        Ok(c) => c,
        Err(e) => return fail(e.to_string()),
    };
    // The connection's era is fixed by the connect-time probe:
    // known from here on, including for failure reports.
    let era = era_name(conn.era()).to_string();
    let listed = conn.rpc("tools/list", json!({}), HANDSHAKE_TIMEOUT).await;
    let result = match listed {
        Ok(v) => v,
        Err(e) => {
            conn.shutdown().await;
            return ValidationReport {
                ok: false,
                transport,
                era: Some(era),
                tools: Vec::new(),
                tool_count: 0,
                warnings: Vec::new(),
                error: Some(format!("tools/list failed: {e}")),
            };
        }
    };
    conn.shutdown().await;
    let tools_arr = result
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut warnings = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for t in &tools_arr {
        let name = t.get("name").and_then(Value::as_str).unwrap_or("");
        if name.is_empty() {
            return ValidationReport {
                ok: false,
                transport,
                era: Some(era),
                tools: names,
                tool_count: 0,
                warnings,
                error: Some("server serves a tool with an empty name".to_string()),
            };
        }
        if names.iter().any(|n| n == name) {
            return ValidationReport {
                ok: false,
                transport,
                era: Some(era),
                tools: names,
                tool_count: 0,
                warnings,
                error: Some(format!("server serves tool '{name}' twice")),
            };
        }
        names.push(name.to_string());
        match t.get("inputSchema") {
            None => warnings.push(format!("tool '{name}' serves no inputSchema")),
            Some(s) if !s.is_object() => {
                return ValidationReport {
                    ok: false,
                    transport,
                    era: Some(era),
                    tools: names,
                    tool_count: 0,
                    warnings,
                    error: Some(format!("tool '{name}' serves a non-object inputSchema")),
                };
            }
            _ => {}
        }
    }
    if names.is_empty() {
        warnings.push(
            "server serves zero tools — it connects, but a bot gains nothing from it".to_string(),
        );
    }
    ValidationReport {
        ok: true,
        tool_count: names.len(),
        tools: names,
        transport,
        era: Some(era),
        warnings,
        error: None,
    }
}

/// The discriminated outcome of one `tools/call`.
///
/// `Complete` carries the result already converted by
/// [`mcp_result_to_json`] — exactly the value [`McpManager::call_tool`]
/// has always returned — so the legacy path is unchanged by
/// construction. `Task` means a modern server materialized a
/// background task instead of a result (Tasks extension); the caller
/// owns polling it to completion. `InputRequired` means the server
/// asked MRTR questions and no answerer was supplied to answer them.
#[derive(Clone, Debug)]
pub enum McpCallOutcome {
    Complete(Value),
    Task(McpTaskHandle),
    InputRequired {
        input_requests: Value,
        request_state: Option<Value>,
    },
}

/// Something that can answer a modern server's MRTR questions
/// (`resultType: "input_required"`) on behalf of the call's owner.
/// boom-core implements it by parking the questions with the acting
/// bot's owner; this crate only knows the seam. Returns the
/// `inputResponses` value the original call is retried with.
#[async_trait::async_trait]
pub trait McpInputAnswerer: Send + Sync {
    async fn answer_mcp_input(
        &self,
        server: &str,
        tool: &str,
        input_requests: &Value,
        request_state: Option<&Value>,
    ) -> Result<Value, McpError>;
}

/// How many MRTR question rounds one call may go through before the
/// client gives up — a server that keeps asking is a loop, not a
/// conversation.
const MAX_MRTR_ROUNDS: usize = 3;

/// One connected MCP server, over either transport. The JSON-RPC
/// layer (methods, ids, result/error unwrapping, timeouts) is shared;
/// only the wire differs.
enum ServerConnection {
    Stdio(StdioServer),
    Http(HttpServer),
    Sse(SseServer),
}

impl ServerConnection {
    async fn rpc(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, McpError> {
        match self {
            ServerConnection::Stdio(s) => s.rpc(method, params, timeout).await,
            ServerConnection::Http(s) => s.rpc(method, params, timeout).await,
            ServerConnection::Sse(s) => s.rpc(method, params, timeout).await,
        }
    }

    /// [`Self::rpc`] preserving a JSON-RPC error's code and `data`.
    /// The legacy SSE transport has no error-preserving path (its
    /// wire predates the distinction that matters here); its
    /// flattened errors surface as the `Err` arm unchanged.
    async fn rpc_full(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<RpcOutcome, McpError> {
        match self {
            ServerConnection::Stdio(s) => s.rpc_full(method, params, timeout).await,
            ServerConnection::Http(s) => s.rpc_full(method, params, timeout).await,
            ServerConnection::Sse(s) => match s.rpc(method, params, timeout).await {
                Ok(v) => Ok(RpcOutcome::Result(v)),
                Err(e) => Err(e),
            },
        }
    }

    /// The protocol era this connection speaks (fixed at connect).
    fn era(&self) -> McpEra {
        match self {
            ServerConnection::Stdio(s) => s.era,
            ServerConnection::Http(s) => s.era,
            ServerConnection::Sse(_) => McpEra::Legacy,
        }
    }

    /// The capabilities the server advertised at connect time
    /// (`{}` when none are known — every legacy connection).
    fn server_capabilities(&self) -> Value {
        match self {
            ServerConnection::Stdio(s) => s.server_capabilities.clone(),
            ServerConnection::Http(s) => s.server_capabilities.clone(),
            ServerConnection::Sse(_) => json!({}),
        }
    }

    fn is_alive(&mut self) -> bool {
        match self {
            ServerConnection::Stdio(s) => s.is_alive(),
            // No process to die; "alive" = handshake completed. An
            // endpoint that later drops the session is healed by the
            // rpc layer's re-initialize-on-404, and a dead endpoint
            // errors on the next call exactly like a dead stdio
            // process does.
            ServerConnection::Http(s) => s.initialized,
            ServerConnection::Sse(s) => s.initialized,
        }
    }

    async fn shutdown(&mut self) {
        match self {
            ServerConnection::Stdio(s) => {
                let _ = s.child.kill().await;
            }
            // Stateless: dropping the cached session id IS the
            // shutdown; the next use re-initializes from scratch.
            // The GET stream task is told to stop as well.
            ServerConnection::Http(s) => {
                s.shared.set_session_id(None);
                s.initialized = false;
                let _ = s.stream_stop.send(true);
            }
            ServerConnection::Sse(s) => {
                s.initialized = false;
                let _ = s.stream_stop.send(true);
            }
        }
    }

    /// Set the `Mcp-Param-*` headers the next `tools/call` POST on
    /// an HTTP connection must carry (SEP-2243). No-op on other
    /// transports — the spec lets them ignore `x-mcp-header`
    /// entirely. The caller clears them (empty vec) as soon as the
    /// call's RPC returns.
    fn set_call_headers(&mut self, headers: Vec<(String, String)>) {
        if let ServerConnection::Http(s) = self {
            s.call_headers = headers;
        }
    }

    /// Shared stream state for HTTP connections (`None` for stdio).
    fn http_shared(&self) -> Option<Arc<HttpShared>> {
        match self {
            ServerConnection::Http(s) => Some(s.shared.clone()),
            ServerConnection::Stdio(_) | ServerConnection::Sse(_) => None,
        }
    }

    /// Captured stderr buffer for stdio connections (`None` for HTTP).
    fn stdio_log(&self) -> Option<Arc<StderrBuffer>> {
        match self {
            ServerConnection::Stdio(s) => Some(s.stderr_log.clone()),
            ServerConnection::Http(_) | ServerConnection::Sse(_) => None,
        }
    }
}

/// Owns MCP server connections (stdio subprocesses and HTTP sessions)
/// and their tool definitions.
pub struct McpManager {
    config_path: PathBuf,
    /// `mcp_approvals.json` next to `config_path`.
    approvals_path: PathBuf,
    config: RwLock<McpConfig>,
    servers: RwLock<HashMap<String, Arc<Mutex<ServerConnection>>>>,
    tools_cache: RwLock<Vec<McpToolDef>>,
    /// SEP-2549 freshness hint from each server's latest
    /// `tools/list` result, keyed by server name.
    list_cache: RwLock<HashMap<String, ListCacheHint>>,
    last_error: RwLock<HashMap<String, String>>,
    refresh_lock: Mutex<()>,
    node_install: RwLock<node_runtime::NodeInstallState>,
    uv_install: RwLock<uv_runtime::UvInstallState>,
    /// Era verdicts of past successful connections, keyed by
    /// server name: (era, advertised capabilities). A reconnect
    /// with a cached verdict skips the discover probe; if that
    /// reconnect fails, the retry re-probes (the versioning spec's
    /// "re-probe if the cached assumption fails" rule). Cleared
    /// when a server is explicitly stopped (config edits, removal,
    /// disable), because a changed config can mean a changed era.
    era_cache: RwLock<HashMap<String, (McpEra, Value)>>,
    /// Persisted approved baselines, keyed by server name.
    approvals: RwLock<HashMap<String, ApprovalRecord>>,
    /// Latest fetched state per server (memory only) — the pause
    /// state and approval diffs are derived from
    /// `approvals` × `last_seen`.
    last_seen: RwLock<HashMap<String, LastSeen>>,
    /// OAuth token store (`mcp_oauth.json` next to the config).
    /// Tokens are resolved from here at connect time and NEVER
    /// written into the persisted server config (see
    /// [`crate::oauth`]).
    oauth: crate::oauth::OAuthStore,
    /// Per-server OAuth requirement recorded by connect-failure
    /// classification (memory only; the durable truth is the
    /// store — a server with stored tokens reports `connected`
    /// from the store alone).
    auth_state: RwLock<HashMap<String, crate::oauth::ServerAuthState>>,
}

/// Path of the approvals file: same directory as the MCP config.
/// Atomic, owner-only write for the MCP state files (`mcp.json`,
/// `mcp_approvals.json`): the temp file is created 0600 *at creation*
/// on Unix (no world-readable window — `mcp.json` can carry server
/// env secrets, and the approvals file is security state), then
/// renamed over the target, then the mode is re-applied. Mirrors
/// boom-core's `state::atomic_write_secret` (a separate crate, so the
/// pattern is re-implemented here like `catalog_remote`'s cache
/// persist) — a truncate-write torn by a crash must never corrupt
/// either file: a torn approvals file loads as "no baselines", which
/// silently re-grandfathers every MCP server.
pub(crate) fn atomic_write_0600(path: &Path, text: &str) -> Result<(), McpError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| {
                McpError::Other(format!("mcp: failed to create dir {}: {e}", parent.display()))
            })?;
        }
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| McpError::Other(format!("mcp: path has no file name: {}", path.display())))?;
    let tmp = path.with_file_name(format!("{file_name}.tmp"));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| McpError::Other(format!("mcp: failed to write {}: {e}", path.display())))?;
        f.write_all(text.as_bytes())
            .and_then(|()| f.sync_all())
            .map_err(|e| McpError::Other(format!("mcp: failed to write {}: {e}", path.display())))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&tmp, text)
            .map_err(|e| McpError::Other(format!("mcp: failed to write {}: {e}", path.display())))?;
    }
    std::fs::rename(&tmp, path)
        .map_err(|e| McpError::Other(format!("mcp: failed to write {}: {e}", path.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn approvals_path_for(config_path: &Path) -> PathBuf {
    match config_path.parent() {
        Some(parent) => parent.join("mcp_approvals.json"),
        None => PathBuf::from("mcp_approvals.json"),
    }
}

/// Migrate approval baselines persisted by older builds, whose
/// canonical config snapshots (and hashes) included the user's
/// `disabled_tools` preference. Stripping that one key from the
/// stored snapshot and recomputing the hash from what remains is
/// deterministic and lossless for approval purposes: every other
/// field is untouched, so a baseline that matched the executable
/// config before migration still matches it after (a toggle-only
/// divergence disappears), and a baseline that diverged in a REAL
/// field (command/args/env/url/headers/transport/disabled) still
/// diverges. Returns `true` when any record changed.
fn migrate_legacy_approvals(map: &mut HashMap<String, ApprovalRecord>) -> bool {
    let mut changed = false;
    for (name, record) in map.iter_mut() {
        let stripped = match record.canonical_config.as_object_mut() {
            Some(obj) => obj.remove("disabled_tools").is_some(),
            None => false,
        };
        if stripped {
            record.config_hash = config_hash(name, &record.canonical_config);
            changed = true;
        }
    }
    changed
}

/// Load persisted approval records (missing/corrupt → empty,
/// never a panic: a lost baseline only means servers re-baseline
/// as grandfathered on their next fetch).
fn load_approvals(path: &Path) -> HashMap<String, ApprovalRecord> {
    let text = match std::fs::read_to_string(path) {
        Err(_) => return HashMap::new(),
        Ok(t) => t,
    };
    match serde_json::from_str::<HashMap<String, ApprovalRecord>>(&text) {
        Ok(map) => map,
        Err(e) => {
            eprintln!(
                "mcp: warning: failed to parse {} as MCP approvals: {e} \
                 — starting with no approval baselines",
                path.display()
            );
            HashMap::new()
        }
    }
}

impl McpManager {
    /// Load `$BOOM_HOME/mcp.json` (missing/unreadable → empty config).
    pub fn new() -> Arc<Self> {
        Self::with_config_path(boom_home_dir().join("mcp.json"))
    }

    /// Load the config from an explicit path (missing/unreadable →
    /// empty config). The embedder-facing constructor: boom-core's
    /// integration tests point it at a temp `mcp.json`.
    pub fn with_config_path(path: PathBuf) -> Arc<Self> {
        let config = match std::fs::read_to_string(&path) {
            // Missing / unreadable file → empty config, silently.
            Err(_) => McpConfig::default(),
            Ok(text) => match serde_json::from_str::<McpConfig>(&text) {
                Ok(cfg) => {
                    // A valid JSON object that names neither accepted
                    // spelling but carries other keys almost certainly
                    // means the user pasted a config shape we do not
                    // understand — warn instead of silently loading an
                    // empty config. `{}` stays silent.
                    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) {
                        if !map.is_empty()
                            && !map.contains_key("mcp_servers")
                            && !map.contains_key("mcpServers")
                        {
                            let keys: Vec<&str> =
                                map.keys().map(String::as_str).collect();
                            eprintln!(
                                "mcp: warning: {}: unrecognized top-level key(s) [{}]; \
                                 expected \"mcp_servers\" (or alias \"mcpServers\") \
                                 — config loaded as empty",
                                path.display(),
                                keys.join(", ")
                            );
                        }
                    }
                    cfg
                }
                Err(e) => {
                    eprintln!(
                        "mcp: warning: failed to parse {} as MCP config: {e} \
                         — starting with an empty config",
                        path.display()
                    );
                    McpConfig::default()
                }
            },
        };
        let approvals_path = approvals_path_for(&path);
        let mut approvals = load_approvals(&approvals_path);
        // First-load migration of legacy baselines (canonical
        // snapshots that still carry `disabled_tools`): resolve
        // them in memory here, and persist the migrated map below
        // so the on-disk state matches — an installed server must
        // not land in a spurious `pending_changes` over a toggle
        // it made under the old hashing rule.
        let migrated = migrate_legacy_approvals(&mut approvals);
        let migrated_snapshot = if migrated {
            Some(approvals.clone())
        } else {
            None
        };
        let oauth_store = crate::oauth::OAuthStore::for_config_path(&path);
        let mgr = Arc::new(Self {
            config_path: path,
            approvals_path,
            config: RwLock::new(config),
            servers: RwLock::new(HashMap::new()),
            tools_cache: RwLock::new(Vec::new()),
            list_cache: RwLock::new(HashMap::new()),
            last_error: RwLock::new(HashMap::new()),
            refresh_lock: Mutex::new(()),
            node_install: RwLock::new(node_runtime::NodeInstallState::default()),
            uv_install: RwLock::new(uv_runtime::UvInstallState::default()),
            era_cache: RwLock::new(HashMap::new()),
            approvals: RwLock::new(approvals),
            last_seen: RwLock::new(HashMap::new()),
            oauth: oauth_store,
            auth_state: RwLock::new(HashMap::new()),
        });
        if let Some(snapshot) = &migrated_snapshot {
            if let Err(e) = mgr.persist_approvals(snapshot) {
                eprintln!("mcp: warning: {e}");
            }
        }
        mgr
    }

    /// Current config (for the API).
    pub async fn config(&self) -> McpConfig {
        self.config.read().await.clone()
    }

    /// Stored config for one server by name, if it exists.
    pub async fn server_config(&self, name: &str) -> Option<McpServerConfig> {
        self.config.read().await.mcp_servers.get(name).cloned()
    }

    /// Health-check one installed server by name: run the same
    /// one-shot live validation as [`validate_config`] against its
    /// stored config. Returns `None` when no server with that name
    /// is installed. Does not touch live manager state — validation
    /// shuts its probe connection down before returning.
    pub async fn health_check(&self, name: &str) -> Option<ValidationReport> {
        let cfg = self.server_config(name).await?;
        Some(validate_config(&cfg).await)
    }

    /// Test-only: replace the in-memory config without touching the disk.
    /// Also resets approval state: the mock-HTTP tests point the
    /// DEFAULT manager (real `$BOOM_HOME` approvals file) at
    /// ephemeral ports, so a baseline persisted by an earlier test
    /// would otherwise poison the next one — each test config is a
    /// fresh install that grandfathers on first connect.
    #[cfg(test)]
    async fn set_config_for_test(&self, cfg: McpConfig) {
        *self.config.write().await = cfg;
        self.approvals.write().await.clear();
        self.last_seen.write().await.clear();
    }

    /// Validate one server entry: the name and (unless disabled) the
    /// command / url must be non-blank. Shared by the whole-config
    /// [`Self::save_config`] and the per-server [`Self::upsert_server`].
    fn validate_server_entry(name: &str, srv: &McpServerConfig) -> Result<(), McpError> {
        if name.trim().is_empty() {
            return Err(McpError::InvalidArgs(
                "mcp: server name must not be blank".to_string(),
            ));
        }
        if !srv.disabled {
            if srv.is_remote() {
                if srv.url.trim().is_empty() {
                    return Err(McpError::InvalidArgs(format!(
                        "mcp: server '{name}' needs a url"
                    )));
                }
            } else if srv.command.trim().is_empty() {
                return Err(McpError::InvalidArgs(format!(
                    "mcp: server '{name}' needs a command"
                )));
            }
        }
        Ok(())
    }

    /// Merge stored secrets into `srv`: an empty env/header value means
    /// "keep the stored secret" from the previous entry `prev`. (Keys
    /// the client didn't send at all are NOT restored — the UI always
    /// sends the full key set, so a missing key means "removed".)
    fn merge_keep_on_empty(srv: &mut McpServerConfig, prev: &McpServerConfig) {
        for (k, v) in srv.env.iter_mut() {
            if v.is_empty() {
                if let Some(kept) = prev.env.get(k) {
                    *v = kept.clone();
                }
            }
        }
        // Same keep-the-stored-secret rule for HTTP headers, which may
        // carry API keys.
        for (k, v) in srv.headers.iter_mut() {
            if v.is_empty() {
                if let Some(kept) = prev.headers.get(k) {
                    *v = kept.clone();
                }
            }
        }
    }

    /// Persist `cfg` to `mcp.json` (atomic, 0600 on unix).
    fn persist_config(&self, cfg: &McpConfig) -> Result<(), McpError> {
        let text = serde_json::to_string_pretty(cfg)
            .map_err(|e| McpError::Other(format!("mcp: failed to encode config: {e}")))?;
        atomic_write_0600(&self.config_path, &text)
    }

    /// Persist the approval baselines to `mcp_approvals.json`
    /// (atomic, 0600 on unix, mirroring [`Self::persist_config`]).
    fn persist_approvals(&self, map: &HashMap<String, ApprovalRecord>) -> Result<(), McpError> {
        let text = serde_json::to_string_pretty(map)
            .map_err(|e| McpError::Other(format!("mcp: failed to encode approvals: {e}")))?;
        atomic_write_0600(&self.approvals_path, &text)
    }

    /// Hash-bound approval evaluation — THE choke point, called from
    /// [`Self::list_server_tools`] (file: see `evaluate_approval`
    /// call there), the single place every successful tool-list
    /// fetch flows through (`refresh`, `refresh_server`, and the
    /// background refreshes kicked by `save_config` / `upsert_server`
    /// all funnel into it). Computes the config hash (from the
    /// CURRENT stored config for the server) and the tools hash,
    /// records the fetch in `last_seen`, and returns `true` when
    /// the server is PAUSED (baseline exists and either hash
    /// diverges). Grandfather rule: when NO baseline exists — every
    /// pre-approval install, and every brand-new server — the first
    /// successful fetch BECOMES the baseline and the server is
    /// approved, so existing setups never break on upgrade; from
    /// then on, any executable-config or tool-list change pauses
    /// the server until a human approves it. (`disabled_tools` is
    /// excluded from the config hash by design — see
    /// [`canonical_config_value`] — so a per-tool toggle never
    /// pauses; legacy baselines that still hash it are migrated
    /// at load by [`migrate_legacy_approvals`].)
    async fn evaluate_approval(
        &self,
        name: &str,
        cfg: &McpServerConfig,
        fetched: &[McpToolDef],
    ) -> bool {
        let canonical_config = canonical_config_value(cfg);
        let canonical_tools = canonical_tools_value(fetched);
        let cfg_hash = config_hash(name, &canonical_config);
        let tls_hash = tools_hash(&canonical_tools);
        self.last_seen.write().await.insert(
            name.to_string(),
            LastSeen {
                config_hash: cfg_hash.clone(),
                tools_hash: tls_hash.clone(),
                canonical_config: canonical_config.clone(),
                canonical_tools: canonical_tools.clone(),
                defs: fetched.to_vec(),
            },
        );
        let mut approvals = self.approvals.write().await;
        match approvals.get(name) {
            None => {
                approvals.insert(
                    name.to_string(),
                    ApprovalRecord {
                        config_hash: cfg_hash,
                        tools_hash: tls_hash,
                        canonical_config,
                        canonical_tools,
                        approved_at: unix_now_secs(),
                    },
                );
                // Persist a snapshot; a failed write must not break
                // tool serving (the in-memory baseline still holds
                // for this session) — warn like the config loader.
                let snapshot = approvals.clone();
                drop(approvals);
                if let Err(e) = self.persist_approvals(&snapshot) {
                    eprintln!("mcp: warning: {e}");
                }
                false
            }
            Some(record) => {
                record.config_hash != cfg_hash || record.tools_hash != tls_hash
            }
        }
    }

    /// Snapshot one server's (baseline, last-seen) pair. The two
    /// maps are read under SEPARATE scoped locks, never nested —
    /// `evaluate_approval` takes the write locks in the opposite
    /// order, and nested reads could deadlock against it.
    async fn approval_snapshot(
        &self,
        name: &str,
    ) -> (Option<ApprovalRecord>, Option<LastSeen>) {
        let record = self.approvals.read().await.get(name).cloned();
        let seen = self.last_seen.read().await.get(name).cloned();
        (record, seen)
    }

    /// Derive one server's approval state string from
    /// `approvals` × `last_seen` (see [`ApprovalInfo`]).
    async fn approval_state_for(&self, name: &str) -> String {
        let (record, seen) = self.approval_snapshot(name).await;
        match (record, seen) {
            (Some(record), Some(s)) => {
                if record.config_hash == s.config_hash && record.tools_hash == s.tools_hash {
                    "approved".to_string()
                } else {
                    "pending_changes".to_string()
                }
            }
            // Baseline exists but nothing fetched this session yet:
            // nothing has diverged from the approved snapshot.
            (Some(_), None) => "approved".to_string(),
            // A fetch always writes its baseline inside
            // evaluate_approval, so this arm is unreachable in
            // practice; a seen server is served, hence approved.
            (None, Some(_)) => "approved".to_string(),
            (None, None) => "unapproved".to_string(),
        }
    }

    /// Sync twin of the pause check for the lock-free cache readers:
    /// `Some(true/false)` when both maps could be try-read,
    /// `None` under contention (callers then fall back to the
    /// cache, which refresh already wrote served-only).
    fn paused_sync(&self, name: &str) -> Option<bool> {
        let approvals = self.approvals.try_read().ok()?;
        let seen = self.last_seen.try_read().ok()?;
        match (approvals.get(name), seen.get(name)) {
            (Some(record), Some(s)) => Some(
                record.config_hash != s.config_hash || record.tools_hash != s.tools_hash,
            ),
            _ => Some(false),
        }
    }

    /// Approval snapshot for one server: `None` when the server is
    /// not in the config. `"unapproved"` = in config but never
    /// connected (no baseline, nothing seen). `"pending_changes"`
    /// carries the redacted diff (see [`ConfigChange`]).
    pub async fn approval(&self, name: &str) -> Option<ApprovalInfo> {
        if !self.config.read().await.mcp_servers.contains_key(name) {
            return None;
        }
        let state = self.approval_state_for(name).await;
        let diff = if state == "pending_changes" {
            let (record, seen) = self.approval_snapshot(name).await;
            match (record, seen) {
                (Some(record), Some(s)) => Some(build_approval_diff(&record, &s)),
                _ => None,
            }
        } else {
            None
        };
        Some(ApprovalInfo { state, diff })
    }

    /// Re-baseline one server from its last-seen state (current
    /// config + tools): the pause clears and the retained defs
    /// become the served defs IMMEDIATELY — they are merged into
    /// the tool cache here, so no restart or re-fetch is needed
    /// (the connection was never torn down by a pause; only the
    /// cache withheld the defs). `NotFound` for an unknown server.
    ///
    /// Connect-for-approval: when the server has never connected
    /// THIS session (fresh catalog install whose background refresh
    /// has not finished — or failed — yet, or a restart with a
    /// persisted baseline), approving first makes ONE synchronous
    /// connect attempt via [`Self::refresh_server`] and then
    /// approves against the state that fetch actually observed.
    /// The previous behaviour — 400 "has never connected" — was a
    /// deadlock: install returns before its fire-and-forget
    /// background refresh completes, and no read path ever retried
    /// a failed start, so a caller following the deterministic
    /// install → approve → tools flow could never get past
    /// approve. The security semantics are unchanged: the connect
    /// flows through the same hash-bound evaluation as any fetch
    /// (a server with no baseline grandfathers on first connect,
    /// exactly as designed; a fetch that DIVERGES from an existing
    /// baseline lands in `last_seen` as a pause, and this approve
    /// re-baselines precisely that observed state — which is what
    /// approve has always meant). A failed connect surfaces its
    /// real error from `refresh_server` instead of the misleading
    /// "nothing to approve", and stays retryable.
    pub async fn approve_server(&self, name: &str) -> Result<(), McpError> {
        let srv_cfg = {
            let cfg = self.config.read().await;
            cfg.mcp_servers.get(name).cloned().ok_or_else(|| {
                McpError::NotFound(format!("mcp: unknown server '{name}'"))
            })?
        };
        if !self.last_seen.read().await.contains_key(name) {
            if srv_cfg.disabled {
                return Err(McpError::InvalidArgs(format!(
                    "mcp: server '{name}' is disabled — nothing to approve"
                )));
            }
            // Synchronous connect-for-approval (see the doc comment
            // above). refresh_server records the outcome in
            // last_seen / last_error; its error IS the connect
            // error, reported verbatim.
            self.refresh_server(name).await?;
        } else {
            // Stale-seen guard: a `last_seen` entry can predate the
            // CURRENT stored config — after an edit, the upsert's
            // background refresh (a process spawn + handshake) may
            // not have landed yet when approve is called. Baselining
            // that stale snapshot approves the OLD config; when the
            // pending refresh then lands with the new one, the
            // server flips straight back to pending_changes and the
            // owner's approval is silently undone. When the seen
            // config hash differs from the stored config's, force
            // the same synchronous connect-for-approval first, so
            // the baseline is taken from the config actually in
            // effect. (`disabled_tools` is excluded from the config
            // hash, so a pure per-tool toggle never triggers this;
            // a disabled server keeps the old fall-through and is
            // simply re-baselined from its seen state.)
            let current_hash = config_hash(name, &canonical_config_value(&srv_cfg));
            let stale = {
                let seen_map = self.last_seen.read().await;
                seen_map
                    .get(name)
                    .map(|s| s.config_hash != current_hash)
                    .unwrap_or(false)
            };
            if stale && !srv_cfg.disabled {
                self.refresh_server(name).await?;
            }
        }
        let seen = {
            let seen_map = self.last_seen.read().await;
            match seen_map.get(name) {
                Some(s) => s.clone(),
                None => {
                    return Err(McpError::InvalidArgs(format!(
                        "mcp: server '{name}' has never connected — nothing to approve"
                    )));
                }
            }
        };
        {
            let mut approvals = self.approvals.write().await;
            approvals.insert(
                name.to_string(),
                ApprovalRecord {
                    config_hash: seen.config_hash.clone(),
                    tools_hash: seen.tools_hash.clone(),
                    canonical_config: seen.canonical_config.clone(),
                    canonical_tools: seen.canonical_tools.clone(),
                    approved_at: unix_now_secs(),
                },
            );
            let snapshot = approvals.clone();
            drop(approvals);
            self.persist_approvals(&snapshot)?;
        }
        // Serve the retained defs now (disabled_tools still hidden):
        // swap this server's cache entries for the last-seen set.
        // A disabled server stays unserved regardless.
        if !srv_cfg.disabled {
            let served: Vec<McpToolDef> = seen
                .defs
                .iter()
                .filter(|d| !srv_cfg.disabled_tools.contains(&d.tool))
                .cloned()
                .collect();
            let mut cache = self.tools_cache.write().await;
            cache.retain(|d| d.server != name);
            cache.extend(served);
            cache.sort_by(|a, b| a.boom_name.cmp(&b.boom_name));
        }
        Ok(())
    }

    /// Replace the whole config, persist it (0600), stop every server, and
    /// refresh tool definitions in the background.
    pub async fn save_config(self: &Arc<Self>, mut cfg: McpConfig) -> Result<(), McpError> {
        // Validate: names and commands must be non-blank.
        for (name, srv) in &cfg.mcp_servers {
            Self::validate_server_entry(name, srv)?;
        }
        // Merge: an empty env value means "keep the stored secret".
        {
            let old = self.config.read().await;
            for (name, srv) in cfg.mcp_servers.iter_mut() {
                if let Some(prev) = old.mcp_servers.get(name) {
                    Self::merge_keep_on_empty(srv, prev);
                }
            }
        }
        self.persist_config(&cfg)?;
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

    /// Add or update ONE server: validate the entry, apply the
    /// keep-on-empty secret merge against that server's previous entry
    /// only, persist, and stop + background-refresh ONLY that server.
    /// Every other server keeps its connection, cached tool defs, and
    /// recorded error.
    pub async fn upsert_server(
        self: &Arc<Self>,
        name: &str,
        mut srv: McpServerConfig,
    ) -> Result<(), McpError> {
        Self::validate_server_entry(name, &srv)?;
        let mut cfg = {
            let old = self.config.read().await;
            if let Some(prev) = old.mcp_servers.get(name) {
                Self::merge_keep_on_empty(&mut srv, prev);
            }
            old.clone()
        };
        cfg.mcp_servers.insert(name.to_string(), srv);
        self.persist_config(&cfg)?;
        *self.config.write().await = cfg;
        self.stop_server(name).await;
        let this = Arc::clone(self);
        let bg_name = name.to_string();
        tokio::spawn(async move {
            let _ = this.refresh_server(&bg_name).await;
        });
        Ok(())
    }

    /// Remove one server from the config, stopping ONLY that server
    /// (its connection, cached tool defs, and recorded error); every
    /// other server is untouched. Returns `false` when absent.
    pub async fn remove_server(self: &Arc<Self>, name: &str) -> Result<bool, McpError> {
        let mut cfg = self.config.read().await.clone();
        let removed = cfg.mcp_servers.remove(name);
        if removed.is_none() {
            return Ok(false);
        }
        self.persist_config(&cfg)?;
        *self.config.write().await = cfg;
        self.stop_server(name).await;
        // Removing the server also removes its OAuth connection:
        // tokens for a server the owner deleted must not linger
        // (a same-URL server re-added later starts from Connect,
        // not from a dead grant).
        if let Some(old) = removed {
            if !old.url.is_empty() {
                let _ = self.oauth.remove(&old.url);
            }
            // A removed vendored server's provisioned tree goes
            // with it — it is Boom-managed code + installed deps,
            // not user data, and a re-add re-provisions cleanly.
            if let Some(vendored_name) = &old.vendored {
                crate::vendored::remove_provisioned(vendored_name);
            }
        }
        self.auth_state.write().await.remove(name);
        Ok(true)
    }

    /// Stop ONE server: shut down its connection (if any) and drop its
    /// cached tool defs and recorded error. Other servers untouched.
    async fn stop_server(&self, name: &str) {
        if let Some(srv) = self.servers.write().await.remove(name) {
            srv.lock().await.shutdown().await;
        }
        self.tools_cache
            .write()
            .await
            .retain(|d| d.server != name);
        self.last_error.write().await.remove(name);
        // An explicit stop is the config-edit/removal path: the
        // next connect re-probes rather than trusting a verdict
        // earned by a possibly-different server binary.
        self.era_cache.write().await.remove(name);
    }

    /// Shut down every connected server (kill stdio processes, drop
    /// HTTP sessions) and clear the tool cache.
    async fn stop_all(&self) {
        let mut servers = self.servers.write().await;
        for (_, srv) in servers.drain() {
            srv.lock().await.shutdown().await;
        }
        self.tools_cache.write().await.clear();
    }

    /// Ensure the named server is running (spawn + handshake if needed).
    async fn ensure_running(
        &self,
        name: &str,
        cfg: &McpServerConfig,
    ) -> Result<Arc<Mutex<ServerConnection>>, McpError> {
        // Fast path: already running.
        if let Some(srv) = self.servers.read().await.get(name) {
            if srv.lock().await.is_alive() {
                return Ok(srv.clone());
            }
        }
        // Slow path: connect — spawn a subprocess or run the HTTP
        // handshake, per the configured transport. One automatic
        // retry on a failed CONNECT: a cold `npx` start can lose a
        // single attempt to a transient stall (slow registry, loaded
        // machine) or a server that crashes on first start, and a
        // failed start used to be sticky — nothing on the
        // status/approve/tools paths ever retried it, so one failure
        // deadlocked the server until an unrelated full refresh. The
        // retry lives HERE, where every error is by construction a
        // connect error: the classification cannot be done by the
        // caller because the connect paths wrap their failures in
        // `McpError::Other` ("initialize failed: …", "failed to
        // spawn …"), so an `Io`/`Timeout` predicate outside never
        // matches a stdio start failure. Only `InvalidArgs` (a
        // deterministic config error) is not retried — respawning
        // cannot change it. A failed attempt caches no connection,
        // so the retry is a genuinely fresh spawn.
        async fn connect_once(
            cfg: &McpServerConfig,
            era_hint: EraHint,
        ) -> Result<ServerConnection, McpError> {
            connect_any(cfg, era_hint).await
        }
        // OAuth (hosted remotes without a static Authorization
        // header): connect with an effective config carrying the
        // current access token from the OAuth store — refreshed
        // first when expired. The stored config is never mutated
        // (its canonical form feeds the approval hash; a rotating
        // token must not change it).
        let effective_cfg;
        let connect_cfg: &McpServerConfig =
            if cfg.is_remote() && !has_static_authorization(cfg) {
                match self.oauth_effective_config(name, cfg).await {
                    Some(eff) => {
                        effective_cfg = eff;
                        &effective_cfg
                    }
                    None => cfg,
                }
            } else {
                cfg
            };
        // The era cache's verdict rides the first attempt; if that
        // attempt fails, the retry drops the hint and re-probes —
        // a server replaced under the same name must not be stuck
        // with its predecessor's era.
        let hint = self.era_cache.read().await.get(name).cloned();
        let started = match connect_once(connect_cfg, hint.clone()).await {
            Ok(s) => Ok(s),
            Err(McpError::InvalidArgs(e)) => Err(McpError::InvalidArgs(e)),
            Err(_) => connect_once(connect_cfg, if hint.is_some() { None } else { hint }).await,
        };
        let running = match started {
            Ok(r) => r,
            Err(e) => {
                // A hosted server failing to start is very often an
                // OAuth wall, not a dead server: classify before the
                // raw error reaches the UI (see
                // [`Self::classify_connect_failure`]).
                if let Some(friendly) = self.classify_connect_failure(name, cfg).await {
                    return Err(McpError::Other(friendly));
                }
                return Err(McpError::Other(format!(
                    "mcp: server '{name}' failed to start: {e}"
                )));
            }
        };
        self.era_cache.write().await.insert(
            name.to_string(),
            (running.era(), running.server_capabilities()),
        );
        let arc = Arc::new(Mutex::new(running));
        // A replaced entry was by definition not alive (the fast
        // path would have returned it); shut it down properly so
        // its stream task stops instead of lingering.
        if let Some(old) = self
            .servers
            .write()
            .await
            .insert(name.to_string(), arc.clone())
        {
            if !Arc::ptr_eq(&old, &arc) {
                old.lock().await.shutdown().await;
            }
        }
        Ok(arc)
    }

    /// The OAuth store (routes drive the connect flow through it).
    pub fn oauth_store(&self) -> &crate::oauth::OAuthStore {
        &self.oauth
    }

    /// Record (or clear, with `None`) a server's OAuth requirement,
    /// e.g. after a completed connect flow.
    pub async fn set_oauth_state(
        &self,
        name: &str,
        state: Option<crate::oauth::ServerAuthState>,
    ) {
        let mut map = self.auth_state.write().await;
        match state {
            Some(s) => {
                map.insert(name.to_string(), s);
            }
            None => {
                map.remove(name);
            }
        }
    }

    /// Resolve the effective connect config for a hosted remote:
    /// the stored config plus `Authorization: Bearer <token>` from
    /// the OAuth store, refreshing first when the token is expired.
    /// `None` when no usable token exists (the caller then connects
    /// with the bare config and lets classification explain the
    /// resulting 401).
    async fn oauth_effective_config(
        &self,
        name: &str,
        cfg: &McpServerConfig,
    ) -> Option<McpServerConfig> {
        let mut rec = self.oauth.get(&cfg.url)?;
        rec.access_token.as_ref()?;
        if !rec.access_token_usable() {
            match self.oauth_refresh(name, &rec).await {
                Some(fresh) => rec = fresh,
                None => return None,
            }
        }
        let token = rec.access_token.clone()?;
        let mut eff = cfg.clone();
        eff.headers
            .insert("Authorization".to_string(), format!("Bearer {token}"));
        Some(eff)
    }

    /// Refresh `rec`'s grant. Returns the updated record on
    /// success; `None` when refresh is impossible (no refresh
    /// token/client), the grant is dead (`invalid_grant` → tokens
    /// cleared, state = needs_reconnect), or the AS call failed
    /// transiently (tokens kept; the connect attempt's own result
    /// decides what happens next).
    async fn oauth_refresh(
        &self,
        name: &str,
        rec: &crate::oauth::OAuthRecord,
    ) -> Option<crate::oauth::OAuthRecord> {
        let creds = rec.client.clone()?;
        let refresh = rec.refresh_token.clone()?;
        if rec.token_endpoint.is_empty() {
            return None;
        }
        match crate::oauth::refresh_tokens(
            &crate::oauth::http_client(),
            &rec.token_endpoint,
            &rec.resource,
            &creds,
            &refresh,
        )
        .await
        {
            Ok(set) => {
                if self
                    .oauth
                    .apply_token_set(&rec.resource, &rec.issuer, &rec.token_endpoint, &set)
                    .is_err()
                {
                    return None;
                }
                self.oauth.get(&rec.resource)
            }
            Err(crate::oauth::TokenError::InvalidGrant(_)) => {
                let _ = self.oauth.clear_tokens(&rec.resource);
                self.auth_state
                    .write()
                    .await
                    .insert(name.to_string(), crate::oauth::ServerAuthState::NeedsReconnect);
                None
            }
            Err(_) => None,
        }
    }

    /// Record a server's OAuth requirement and return the
    /// actionable sentence for the status surface.
    async fn note_auth_failure(
        &self,
        name: &str,
        state: crate::oauth::ServerAuthState,
    ) -> String {
        self.auth_state
            .write()
            .await
            .insert(name.to_string(), state);
        oauth_friendly_error(name, state)
    }

    /// Classify a failed connect for a hosted remote: is this an
    /// OAuth wall, and what must the owner do? Returns one
    /// actionable sentence for the status surface when the server
    /// is OAuth-protected; `None` leaves the raw error in place
    /// (a genuinely unreachable/broken server keeps its honest
    /// error). The verdict comes from a live discovery probe of
    /// the resource — never from parsing the connect error string.
    async fn classify_connect_failure(
        &self,
        name: &str,
        cfg: &McpServerConfig,
    ) -> Option<String> {
        use crate::oauth::ServerAuthState as S;
        if !cfg.is_remote() || has_static_authorization(cfg) {
            return None;
        }
        let rec = self.oauth.get(&cfg.url);
        let client_configured = rec.as_ref().and_then(|r| r.client.as_ref()).is_some();
        let has_tokens = rec
            .as_ref()
            .and_then(|r| r.access_token.as_ref())
            .is_some();
        if has_tokens {
            // Tokens were sent (or just refreshed) and the server
            // still refused: the grant is no longer accepted.
            return Some(self.note_auth_failure(name, S::NeedsReconnect).await);
        }
        if let Some(state) = self.auth_state.read().await.get(name).copied() {
            return Some(oauth_friendly_error(name, state));
        }
        match crate::oauth::discover(&crate::oauth::http_client(), &cfg.url).await {
            Ok(disc) => {
                let state = if disc.registration_endpoint.is_none() && !client_configured {
                    S::NeedsClient
                } else {
                    S::NeedsConnect
                };
                Some(self.note_auth_failure(name, state).await)
            }
            Err(_) => None,
        }
    }

    /// The `auth` field of [`McpServerStatus`] for one server:
    /// `None` whenever OAuth does not apply (stdio, or a remote
    /// with a static Authorization header — the pasted-PAT path).
    fn auth_status_for(
        &self,
        name: &str,
        cfg: &McpServerConfig,
        running: bool,
    ) -> Option<McpAuthStatus> {
        if !cfg.is_remote() || has_static_authorization(cfg) {
            return None;
        }
        let rec = self.oauth.get(&cfg.url);
        let client_configured = rec.as_ref().and_then(|r| r.client.as_ref()).is_some();
        let has_tokens = rec
            .as_ref()
            .and_then(|r| r.access_token.as_ref())
            .is_some();
        let state = if running && has_tokens {
            "connected".to_string()
        } else if let Ok(map) = self.auth_state.try_read() {
            match map.get(name) {
                Some(s) => s.as_str().to_string(),
                None if has_tokens => "needs_reconnect".to_string(),
                None if client_configured => "needs_connect".to_string(),
                None => return None,
            }
        } else if has_tokens {
            "needs_reconnect".to_string()
        } else if client_configured {
            "needs_connect".to_string()
        } else {
            return None;
        };
        Some(McpAuthStatus {
            kind: "oauth".to_string(),
            state,
            client_configured,
        })
    }

    /// Ensure `name` is running and build its tool defs from a fresh
    /// `tools/list`. `seen` carries the boom_name collision counts
    /// across servers (seeded by the caller) so dedupe suffixes match
    /// a full [`Self::refresh`]. Errors are returned, not recorded —
    /// the caller decides where they land.
    async fn list_server_tools(
        &self,
        name: &str,
        srv_cfg: &McpServerConfig,
        seen: &mut HashMap<String, usize>,
    ) -> Result<Vec<McpToolDef>, McpError> {
        // A failed connect is retried once inside `ensure_running`
        // (see there for why the retry lives at that layer).
        let running = self.ensure_running(name, srv_cfg).await?;
        let result = {
            let mut s = running.lock().await;
            s.rpc("tools/list", json!({}), HANDSHAKE_TIMEOUT).await
        }?;
        // SEP-2549: record the freshness hint riding this result
        // envelope (`ttlMs`/`cacheScope`) for refresh policy.
        self.list_cache
            .write()
            .await
            .insert(name.to_string(), parse_list_cache_hint(&result));
        // The list is fresh as of now: consume any pending
        // `notifications/tools/list_changed` dirty flag.
        if let Some(shared) = running.lock().await.http_shared() {
            shared
                .tools_dirty
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
        let tools = result
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut defs: Vec<McpToolDef> = Vec::new();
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
            // Drop the top-level `$schema` dialect marker: it is
            // metadata about the schema, never a constraint on the
            // arguments, and strict provider validators reject it
            // in function declarations — Gemini answers the WHOLE
            // turn with HTTP 400 "Unknown name \"$schema\"" when an
            // MCP tool carries one (the reference filesystem
            // server's zod-generated schemas all do; this is what
            // capability eval case 16 hit once its tools actually
            // reached a turn). Stripping happens here, at def
            // construction, so the approval tools hash covers the
            // schema exactly as served.
            if let Some(obj) = schema.as_object_mut() {
                obj.remove("$schema");
            }
            // SEP-2243 (`x-mcp-header`): on Streamable HTTP a tool
            // whose annotations violate the constraints MUST be
            // excluded from what the client serves, with the reason
            // logged where the user can see it (the server log).
            // Other transports ignore the annotations entirely, and
            // exclusion happens here — before the approval hash —
            // so the hash covers exactly the set that can be served.
            if srv_cfg.is_http() {
                if let Err(reason) = x_mcp_header_bindings(&schema) {
                    if let Some(shared) = running.lock().await.http_shared() {
                        shared.push_log(format!(
                            "mcp: excluded tool '{tool_name}' advertised by '{name}': \
                             invalid x-mcp-header annotation ({reason})"
                        ));
                    }
                    continue;
                }
            }
            defs.push(McpToolDef {
                boom_name,
                server: name.to_string(),
                tool: tool_name.clone(),
                description: if description.is_empty() {
                    format!("MCP tool '{tool_name}' from server '{name}'")
                } else {
                    format!("[mcp:{name}] {description}")
                },
                input_schema: schema,
            });
        }
        // Hash-bound approval choke point: EVERY successful fetch
        // lands here (refresh / refresh_server / upsert / save_config
        // background refreshes). The FULL fetched set (disabled
        // tools included) feeds the hashes and `last_seen`; only
        // the SERVED subset — not paused, not per-tool disabled —
        // is returned for the cache.
        let paused = self.evaluate_approval(name, srv_cfg, &defs).await;
        if paused {
            return Ok(Vec::new());
        }
        Ok(defs
            .into_iter()
            .filter(|d| !srv_cfg.disabled_tools.contains(&d.tool))
            .collect())
    }

    /// (Re)list every enabled server's tools into the cache. Failures are
    /// recorded per server; one bad server never blocks the others.
    pub async fn refresh(&self) -> Result<usize, McpError> {
        let _guard = self.refresh_lock.lock().await;
        let cfg = self.config.read().await.clone();
        let mut defs: Vec<McpToolDef> = Vec::new();
        let mut errors: HashMap<String, String> = HashMap::new();
        let mut seen: HashMap<String, usize> = HashMap::new();

        for (name, srv_cfg) in &cfg.mcp_servers {
            if srv_cfg.disabled {
                continue;
            }
            match self.list_server_tools(name, srv_cfg, &mut seen).await {
                Ok(mut server_defs) => defs.append(&mut server_defs),
                Err(e) => {
                    errors.insert(name.clone(), e.to_string());
                }
            }
        }

        defs.sort_by(|a, b| a.boom_name.cmp(&b.boom_name));
        *self.tools_cache.write().await = defs.clone();
        *self.last_error.write().await = errors;
        Ok(defs.len())
    }

    /// Restart ONE server and relist only its tools, merging the fresh
    /// defs into the cache alongside every other server's defs —
    /// unchanged, boom_names kept exactly. Collision dedupe is seeded
    /// from the other servers' taken names, so a fresh def can never
    /// steal or rename another server's tool. Only this server's
    /// `last_error` entry is set/cleared. Returns this server's tool
    /// count; `NotFound` when the name is not configured.
    pub async fn refresh_server(&self, name: &str) -> Result<usize, McpError> {
        let _guard = self.refresh_lock.lock().await;
        let srv_cfg = {
            let cfg = self.config.read().await;
            cfg.mcp_servers.get(name).cloned().ok_or_else(|| {
                McpError::NotFound(format!("mcp: unknown server '{name}'"))
            })?
        };
        if srv_cfg.disabled {
            // No tools, no error: drop any stale defs / connection.
            self.stop_server(name).await;
            return Ok(0);
        }
        // Fresh restart semantics: drop the current connection, defs,
        // and error for this server only, then start from scratch.
        self.stop_server(name).await;
        let others: Vec<McpToolDef> = self
            .tools_cache
            .read()
            .await
            .iter()
            .filter(|d| d.server != name)
            .cloned()
            .collect();
        let mut seen: HashMap<String, usize> =
            others.iter().map(|d| (d.boom_name.clone(), 1)).collect();
        match self.list_server_tools(name, &srv_cfg, &mut seen).await {
            Ok(fresh) => {
                let count = fresh.len();
                let mut merged = others;
                merged.extend(fresh);
                merged.sort_by(|a, b| a.boom_name.cmp(&b.boom_name));
                *self.tools_cache.write().await = merged;
                self.last_error.write().await.remove(name);
                Ok(count)
            }
            Err(e) => {
                let mut merged = others;
                merged.sort_by(|a, b| a.boom_name.cmp(&b.boom_name));
                *self.tools_cache.write().await = merged;
                self.last_error
                    .write()
                    .await
                    .insert(name.to_string(), e.to_string());
                Err(e)
            }
        }
    }

    /// Whether `def` may be served right now: its raw tool is not
    /// in the server's `disabled_tools`, and the server is not
    /// approval-paused. Sync/try-read based for the cache readers;
    /// under lock contention the pause check is skipped (the cache
    /// itself was already written served-only by refresh).
    fn def_is_served_sync(&self, def: &McpToolDef, cfg: Option<&McpConfig>) -> bool {
        if let Some(cfg) = cfg {
            if let Some(srv) = cfg.mcp_servers.get(&def.server) {
                if srv.disabled_tools.contains(&def.tool) {
                    return false;
                }
            }
        }
        if self.paused_sync(&def.server) == Some(true) {
            return false;
        }
        true
    }

    /// Cached tool definitions (no I/O) — SERVED tools only:
    /// per-tool disabled tools and tools of approval-paused servers
    /// are excluded. (Refresh already writes the cache served-only;
    /// the filters here keep the guarantee even if the config was
    /// swapped without a refresh.)
    pub fn cached_tools(&self) -> Vec<McpToolDef> {
        // Sync access: the cache is only written under refresh_lock.
        // Use try_read to stay sync-safe; fall back to empty on contention.
        let defs = self
            .tools_cache
            .try_read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let cfg = self.config.try_read().ok();
        defs.into_iter()
            .filter(|d| self.def_is_served_sync(d, cfg.as_deref()))
            .collect()
    }

    /// Full last-fetched tool definitions for ONE server,
    /// regardless of served state: per-tool disabled tools and
    /// tools of an approval-paused server are INCLUDED. This is
    /// the listing surface (the per-tool toggle list, approval
    /// review) — serving surfaces keep using [`Self::cached_tools`]
    /// / [`Self::get_tool_def`], which stay served-only.
    ///
    /// Semantics: when a `last_seen` snapshot exists for the
    /// server, its defs are returned wholesale (they are the full
    /// offered set from the most recent successful fetch, retained
    /// while the server is paused), sorted by raw tool name for
    /// stability and deduped by raw tool name. Only when no
    /// snapshot exists (the server has never connected this
    /// session) does this fall back to the served defs for that
    /// server from the tools cache — pre-first-connect there is
    /// nothing, so an empty vec is correct there too.
    /// The SEP-2549 freshness hint (`ttlMs`/`cacheScope`) from the
    /// server's latest `tools/list` result, if it has listed yet.
    pub async fn list_cache_hint(&self, name: &str) -> Option<ListCacheHint> {
        self.list_cache.read().await.get(name).cloned()
    }

    pub async fn server_tool_defs(&self, name: &str) -> Vec<McpToolDef> {
        if let Some(seen) = self.last_seen.read().await.get(name) {
            let mut defs = seen.defs.clone();
            defs.sort_by(|a, b| a.tool.cmp(&b.tool));
            let mut kept: Vec<McpToolDef> = Vec::with_capacity(defs.len());
            for def in defs {
                if !kept.iter().any(|d: &McpToolDef| d.tool == def.tool) {
                    kept.push(def);
                }
            }
            return kept;
        }
        let mut defs: Vec<McpToolDef> = self
            .cached_tools()
            .into_iter()
            .filter(|d| d.server == name)
            .collect();
        defs.sort_by(|a, b| a.tool.cmp(&b.tool));
        defs
    }

    /// Look up one cached tool by its Boom name — the routing table
    /// for `mcp_*` names (SEP-986: resolved here, never re-parsed).
    /// `None` for unknown, per-tool disabled, or approval-paused
    /// tools.
    pub fn get_tool_def(&self, boom_name: &str) -> Option<McpToolDef> {
        let def = self
            .tools_cache
            .try_read()
            .ok()?
            .iter()
            .find(|d| d.boom_name == boom_name)
            .cloned()?;
        let cfg = self.config.try_read().ok();
        if self.def_is_served_sync(&def, cfg.as_deref()) {
            Some(def)
        } else {
            None
        }
    }

    /// The shared preamble of every tool call: resolve the server
    /// config, enforce disabled / disabled-tool / approval-pause,
    /// and ensure the connection is running.
    async fn prepare_call(
        &self,
        server: &str,
        tool: &str,
    ) -> Result<Arc<Mutex<ServerConnection>>, McpError> {
        let cfg = self.config.read().await.clone();
        let srv_cfg = cfg.mcp_servers.get(server).ok_or_else(|| {
            McpError::NotFound(format!("mcp: unknown server '{server}'"))
        })?;
        if srv_cfg.disabled {
            return Err(McpError::Blocked(format!(
                "mcp: server '{server}' is disabled"
            )));
        }
        if srv_cfg.disabled_tools.iter().any(|t| t == tool) {
            return Err(McpError::Blocked(format!(
                "mcp: tool '{tool}' is disabled for server '{server}'"
            )));
        }
        if self.approval_state_for(server).await == "pending_changes" {
            return Err(McpError::Blocked(format!(
                "mcp: server '{server}' has unapproved changes — review and approve before use"
            )));
        }
        self.ensure_running(server, srv_cfg).await
    }

    /// The `Mcp-Param-*` headers for one `tools/call` (SEP-2243
    /// `x-mcp-header` mirroring): derived from the served tool
    /// def's `inputSchema` and the call arguments. Empty unless the
    /// server is Streamable HTTP — other transports ignore the
    /// annotations, and an unannotated tool binds nothing.
    async fn tool_call_headers(
        &self,
        server: &str,
        tool: &str,
        arguments: &Value,
    ) -> Vec<(String, String)> {
        {
            let cfg = self.config.read().await;
            match cfg.mcp_servers.get(server) {
                Some(c) if c.is_http() => {}
                _ => return Vec::new(),
            }
        }
        let defs = self.cached_tools();
        match defs.iter().find(|d| d.server == server && d.tool == tool) {
            Some(def) => x_mcp_param_headers(&def.input_schema, arguments),
            None => Vec::new(),
        }
    }

    /// Call an MCP tool, spawning its server on demand. The legacy
    /// contract: one call, one converted result. Modern outcomes
    /// flatten onto it — a materialized task comes back as a JSON
    /// description of its handle (this path never hangs on a
    /// background task), and an MRTR question with no answerer is a
    /// clear error. [`McpManager::call_tool_outcome`] is the full
    /// dual-era API.
    pub async fn call_tool(
        &self,
        server: &str,
        tool: &str,
        args: Value,
    ) -> Result<Value, McpError> {
        match self.call_tool_outcome(server, tool, args, None).await? {
            McpCallOutcome::Complete(v) => Ok(v),
            McpCallOutcome::Task(handle) => Ok(json!({
                "task": {
                    "taskId": handle.task_id,
                    "status": handle.status,
                    "pollIntervalMs": handle.poll_interval_ms,
                    "ttlMs": handle.ttl_ms,
                },
                "note": "the server turned this call into a background task instead of \
                         returning a result; this call path does not track tasks, so \
                         the handle above is all that is known about it",
            })),
            McpCallOutcome::InputRequired { .. } => Err(McpError::Other(
                "mcp: the server requires additional input (MRTR) to complete this \
                 call, and this call path cannot ask the owner"
                    .to_string(),
            )),
        }
    }

    /// Call an MCP tool and report the full dual-era outcome:
    /// a completed result, a materialized background task, or an
    /// MRTR request for more input. With an `answerer`, MRTR rounds
    /// are answered and the ORIGINAL call is retried with
    /// `inputResponses` (+ the echoed `requestState`), at most
    /// [`MAX_MRTR_ROUNDS`] times. A task outcome is only returned
    /// when the server advertised the Tasks extension at discover
    /// time; an unadvertised task-shaped result degrades to the raw
    /// converted result — nothing activates without the server's
    /// advertised capability.
    pub async fn call_tool_outcome(
        &self,
        server: &str,
        tool: &str,
        args: Value,
        answerer: Option<&dyn McpInputAnswerer>,
    ) -> Result<McpCallOutcome, McpError> {
        let running = self.prepare_call(server, tool).await?;
        let arguments = if args.is_null() { json!({}) } else { args };
        let mut params = json!({"name": tool, "arguments": arguments.clone()});
        // SEP-2243: the `Mcp-Param-*` mirrors for this call's
        // arguments (empty unless the server is Streamable HTTP and
        // the tool annotates parameters). Recomputed once — the
        // arguments never change across MRTR rounds.
        let call_headers = self.tool_call_headers(server, tool, &arguments).await;
        let mut rounds = 0usize;
        loop {
            let outcome = {
                let mut s = running.lock().await;
                s.set_call_headers(call_headers.clone());
                let oc = s.rpc_full("tools/call", params.clone(), CALL_TIMEOUT).await;
                s.set_call_headers(Vec::new());
                oc?
            };
            let result = match outcome {
                RpcOutcome::Result(v) => v,
                RpcOutcome::Error(e) => {
                    if e.code == ERR_HEADER_MISMATCH {
                        return Err(McpError::Other(format!(
                            "mcp: server '{server}' rejected the call with -32020 \
                             (header mismatch — the request's routing headers did \
                             not match its body): {}",
                            e.message
                        )));
                    }
                    if e.code == ERR_MISSING_REQUIRED_CLIENT_CAPABILITY {
                        return Err(McpError::Other(format!(
                            "mcp: server '{server}' rejected the call with -32021 \
                             (missing required client capability): {}",
                            e.message
                        )));
                    }
                    return Err(e.into_mcp_error());
                }
            };
            match discriminate_result(&result) {
                CallResult::Complete => {
                    return Ok(McpCallOutcome::Complete(mcp_result_to_json(&result)?));
                }
                CallResult::Task(handle) => {
                    let caps = running.lock().await.server_capabilities();
                    if capabilities_advertise_tasks(&caps) {
                        return Ok(McpCallOutcome::Task(handle));
                    }
                    return Ok(McpCallOutcome::Complete(mcp_result_to_json(&result)?));
                }
                CallResult::InputRequired {
                    input_requests,
                    request_state,
                } => {
                    rounds += 1;
                    if rounds > MAX_MRTR_ROUNDS {
                        return Err(McpError::Other(format!(
                            "mcp: server '{server}' kept asking for input after \
                             {MAX_MRTR_ROUNDS} MRTR rounds; giving up on this call"
                        )));
                    }
                    let Some(answerer) = answerer else {
                        return Ok(McpCallOutcome::InputRequired {
                            input_requests,
                            request_state,
                        });
                    };
                    let answers = answerer
                        .answer_mcp_input(
                            server,
                            tool,
                            &input_requests,
                            request_state.as_ref(),
                        )
                        .await?;
                    let mut retry = json!({"name": tool, "arguments": arguments.clone()});
                    retry["inputResponses"] = answers;
                    if let Some(state) = &request_state {
                        retry["requestState"] = state.clone();
                    }
                    params = retry;
                }
            }
        }
    }

    /// One Tasks-extension round trip (`tasks/get` / `tasks/update` /
    /// `tasks/cancel`). Deliberately NOT gated like a fresh tool
    /// call: polling or cancelling an already-created task is not a
    /// new invocation — but a disabled server's tasks are orphaned
    /// and report Blocked.
    async fn task_rpc(
        &self,
        server: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, McpError> {
        let cfg = self.config.read().await.clone();
        let srv_cfg = cfg.mcp_servers.get(server).ok_or_else(|| {
            McpError::NotFound(format!("mcp: unknown server '{server}'"))
        })?;
        if srv_cfg.disabled {
            return Err(McpError::Blocked(format!(
                "mcp: server '{server}' is disabled"
            )));
        }
        let running = self.ensure_running(server, srv_cfg).await?;
        let outcome = {
            let mut s = running.lock().await;
            s.rpc_full(method, params, CALL_TIMEOUT).await?
        };
        match outcome {
            RpcOutcome::Result(v) => Ok(v),
            RpcOutcome::Error(e) => Err(e.into_mcp_error()),
        }
    }

    fn parse_task(method: &str, server: &str, result: &Value) -> Result<McpTaskSnapshot, McpError> {
        parse_task_snapshot(result).ok_or_else(|| {
            McpError::Other(format!(
                "mcp: server '{server}' returned an unparseable {method} result"
            ))
        })
    }

    /// Poll one task's current state (`tasks/get`).
    pub async fn task_snapshot(
        &self,
        server: &str,
        task_id: &str,
    ) -> Result<McpTaskSnapshot, McpError> {
        let result = self
            .task_rpc(server, "tasks/get", json!({"taskId": task_id}))
            .await?;
        Self::parse_task("tasks/get", server, &result)
    }

    /// Answer a task that is waiting for input (`tasks/update`).
    pub async fn task_update(
        &self,
        server: &str,
        task_id: &str,
        input_responses: Value,
        request_state: Option<Value>,
    ) -> Result<McpTaskSnapshot, McpError> {
        let mut params = json!({"taskId": task_id, "inputResponses": input_responses});
        if let Some(state) = request_state {
            params["requestState"] = state;
        }
        let result = self.task_rpc(server, "tasks/update", params).await?;
        Self::parse_task("tasks/update", server, &result)
    }

    /// Cooperatively cancel one task (`tasks/cancel`).
    pub async fn task_cancel(
        &self,
        server: &str,
        task_id: &str,
    ) -> Result<McpTaskSnapshot, McpError> {
        let result = self
            .task_rpc(server, "tasks/cancel", json!({"taskId": task_id}))
            .await?;
        Self::parse_task("tasks/cancel", server, &result)
    }

    /// Per-server status for the API/UI.
    pub async fn statuses(&self) -> Vec<McpServerStatus> {
        let catalog_entries =
            crate::catalog::served_catalog(&crate::catalog::effective_catalog()).entries;
        let cfg = self.config.read().await.clone();
        let servers = self.servers.read().await;
        let errors = self.last_error.read().await;
        let cache = self.tools_cache.read().await;
        let eras = self.era_cache.read().await;
        let mut out: Vec<McpServerStatus> = Vec::new();
        for (name, srv_cfg) in &cfg.mcp_servers {
            let (running, shared, stderr_buf) = match servers.get(name) {
                Some(s) => {
                    let mut conn = s.lock().await;
                    (conn.is_alive(), conn.http_shared(), conn.stdio_log())
                }
                None => (false, None, None),
            };
            // Served tools only: the cache already excludes paused
            // servers' defs; per-tool disabled defs never enter it —
            // count what the cache actually serves for this server.
            let tool_count = cache
                .iter()
                .filter(|d| &d.server == name && !srv_cfg.disabled_tools.contains(&d.tool))
                .count();
            let mut env_keys: Vec<String> = srv_cfg.env.keys().cloned().collect();
            env_keys.sort();
            let mut header_keys: Vec<String> = srv_cfg.headers.keys().cloned().collect();
            header_keys.sort();
            // recent_log precedence (same as server_log): the HTTP
            // stream log when the server has one, else the stdio
            // stderr buffer when non-empty.
            let (stream_connected, tools_dirty, recent_log) = match &shared {
                Some(sh) => {
                    use std::sync::atomic::Ordering::SeqCst;
                    let log = sh.log_snapshot();
                    let tail = log
                        .iter()
                        .skip(log.len().saturating_sub(STATUS_LOG_LINES))
                        .cloned()
                        .collect();
                    (
                        sh.stream_connected.load(SeqCst),
                        sh.tools_dirty.load(SeqCst),
                        tail,
                    )
                }
                None => {
                    let tail = match &stderr_buf {
                        Some(buf) => {
                            let log = buf.snapshot();
                            if log.is_empty() {
                                Vec::new()
                            } else {
                                log.iter()
                                    .skip(log.len().saturating_sub(STATUS_LOG_LINES))
                                    .cloned()
                                    .collect()
                            }
                        }
                        None => Vec::new(),
                    };
                    (false, false, tail)
                }
            };
            let approval_state = self.approval_state_for(name).await;
            let auth = self.auth_status_for(name, srv_cfg, running);
            let catalog_match = match_catalog_entry(srv_cfg, &catalog_entries);
            out.push(McpServerStatus {
                name: name.clone(),
                command: srv_cfg.command.clone(),
                args: srv_cfg.args.clone(),
                transport: if srv_cfg.is_sse() {
                    "sse".to_string()
                } else if srv_cfg.is_http() {
                    "http".to_string()
                } else {
                    "stdio".to_string()
                },
                era: eras
                    .get(name)
                    .map(|(e, _)| era_name(*e).to_string()),
                url: srv_cfg.url.clone(),
                env_keys,
                header_keys,
                disabled_tools: srv_cfg.disabled_tools.clone(),
                disabled: srv_cfg.disabled,
                running,
                tool_count,
                error: errors.get(name).cloned(),
                stream_connected,
                tools_dirty,
                recent_log,
                approval_state,
                auth,
                catalog_id: catalog_match
                    .as_ref()
                    .map(|m| m.catalog_id.clone()),
                publisher: catalog_match
                    .as_ref()
                    .and_then(|m| m.publisher.clone()),
                license: catalog_match
                    .as_ref()
                    .and_then(|m| m.license.clone()),
                verified: catalog_match
                    .as_ref()
                    .map(|m| m.verified)
                    .unwrap_or(false),
                installed_version: catalog_match
                    .as_ref()
                    .and_then(|m| m.installed_version.clone()),
                catalog_version: catalog_match
                    .as_ref()
                    .and_then(|m| m.catalog_version.clone()),
                update_available: catalog_match
                    .as_ref()
                    .map(|m| m.update_available)
                    .unwrap_or(false),
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// The full log buffer for one server (oldest first).
    /// Precedence: the HTTP `notifications/message` stream log when
    /// the server has a live HTTP connection (an empty vec means
    /// "connected, nothing logged"); otherwise the stdio stderr
    /// capture buffer when it is non-empty; otherwise `None` —
    /// unknown server, no live connection, or nothing captured
    /// (routes keep their 404 contract for "no log at all").
    pub async fn server_log(&self, name: &str) -> Option<Vec<String>> {
        let servers = self.servers.read().await;
        let conn = servers.get(name)?;
        let conn = conn.lock().await;
        if let Some(shared) = conn.http_shared() {
            return Some(shared.log_snapshot());
        }
        if let Some(buf) = conn.stdio_log() {
            let snap = buf.snapshot();
            if !snap.is_empty() {
                return Some(snap);
            }
        }
        None
    }

    /// Ensure the portable Node.js runtime is installed, starting the
    /// download in the background when it is missing. Called by the
    /// server at startup: npx-based MCP servers work out of the box,
    /// with no installer UI and no user action. Returns `false` when
    /// an install is already running.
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
        }
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let result = node_runtime::install_node_runtime(|_| {}).await;
            this.node_install.write().await.installing = false;
            if result.is_ok() {
                // New runtime available — refresh MCP tools in case a
                // server was waiting on node.
                let bg = Arc::clone(&this);
                tokio::spawn(async move {
                    let _ = bg.refresh().await;
                });
            }
        });
        true
    }

    /// Provision the portable uv runtime. Called by the server at
    /// startup: PyPI-based (uvx) MCP servers work out of the box,
    /// with no installer UI and no user action. Returns `false` when
    /// an install is already running. Mirrors [`Self::install_node`].
    pub async fn install_uv(self: &Arc<Self>) -> bool {
        {
            let mut st = self.uv_install.write().await;
            if st.installing {
                return false;
            }
            if uv_runtime::uvx_exe_path().is_some() {
                return true; // already installed
            }
            st.installing = true;
        }
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let result = uv_runtime::install_uv_runtime(|_| {}).await;
            this.uv_install.write().await.installing = false;
            if result.is_ok() {
                // New runtime available — refresh MCP tools in case a
                // server was waiting on uv.
                let bg = Arc::clone(&this);
                tokio::spawn(async move {
                    let _ = bg.refresh().await;
                });
            }
        });
        true
    }
}

/// Convert an MCP `tools/call` result into plain JSON for the model.
pub fn mcp_result_to_json(result: &Value) -> Result<Value, McpError> {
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
        return Err(McpError::Other(format!("mcp: {msg}")));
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
                    ..Default::default()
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
    fn config_accepts_mcp_servers_alias() {
        let canonical = r#"{"mcp_servers":{"demo":{"command":"npx","args":["-y","srv"],"env":{"K":"V"}}}}"#;
        let aliased = r#"{"mcpServers":{"demo":{"command":"npx","args":["-y","srv"],"env":{"K":"V"}}}}"#;
        let a: McpConfig = serde_json::from_str(canonical).unwrap();
        let b: McpConfig = serde_json::from_str(aliased).unwrap();
        assert_eq!(b.mcp_servers.len(), 1);
        assert_eq!(
            b.mcp_servers.keys().collect::<Vec<_>>(),
            a.mcp_servers.keys().collect::<Vec<_>>()
        );
        assert_eq!(b.mcp_servers["demo"].command, a.mcp_servers["demo"].command);
        assert_eq!(b.mcp_servers["demo"].args, a.mcp_servers["demo"].args);
        assert_eq!(b.mcp_servers["demo"].env, a.mcp_servers["demo"].env);
    }

    #[test]
    fn config_serializes_canonical_spelling_only() {
        let cfg: McpConfig =
            serde_json::from_str(r#"{"mcpServers":{"s":{"command":"npx"}}}"#).unwrap();
        let out = serde_json::to_string(&cfg).unwrap();
        assert!(out.contains("\"mcp_servers\""), "canonical spelling: {out}");
        assert!(!out.contains("mcpServers"), "never the alias: {out}");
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
            ..Default::default()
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

    #[test]
    fn parse_list_cache_hint_reads_sep2549_fields() {
        let hint = parse_list_cache_hint(&json!({"tools": [], "ttlMs": 60000, "cacheScope": "private"}));
        assert_eq!(hint.ttl_ms, Some(60000));
        assert_eq!(hint.cache_scope.as_deref(), Some("private"));
        // Legacy envelope: no hint fields at all.
        let hint = parse_list_cache_hint(&json!({"tools": []}));
        assert_eq!(hint, ListCacheHint::default());
        // ttlMs: 0 is meaningful (do not cache), not absence.
        let hint = parse_list_cache_hint(&json!({"ttlMs": 0, "cacheScope": "public"}));
        assert_eq!(hint.ttl_ms, Some(0));
        assert_eq!(hint.cache_scope.as_deref(), Some("public"));
        // Mistyped fields are ignored, not errors.
        let hint = parse_list_cache_hint(&json!({"ttlMs": "soon", "cacheScope": 3}));
        assert_eq!(hint, ListCacheHint::default());
    }

    /// End to end through the manager: a server whose `tools/list`
    /// result carries SEP-2549 fields has its hint recorded and
    /// surfaced by `list_cache_hint`.
    #[tokio::test]
    async fn list_cache_hint_recorded_from_tools_list() {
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
        res = {'result': {'tools': [{'name': 'echo', 'description': 'echoes', 'inputSchema': {'type': 'object', 'properties': {}}}], 'ttlMs': 45000, 'cacheScope': 'private'}}
    elif method == 'tools/call':
        res = {'result': {'content': [{'type': 'text', 'text': 'ok'}]}}
    else:
        res = {'result': {}}
    if rid is not None: res['id'] = rid
    res['jsonrpc'] = '2.0'
    sys.stdout.write(json.dumps(res) + '\n'); sys.stdout.flush()
""#;
        let dir = tempfile::tempdir().unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        assert!(mgr.list_cache_hint("s").await.is_none());
        let cfg_srv = McpServerConfig {
            command: "sh".to_string(),
            args: vec!["-c".to_string(), script.to_string()],
            ..Default::default()
        };
        let mut cfg = McpConfig::default();
        cfg.mcp_servers.insert("s".to_string(), cfg_srv);
        mgr.save_config(cfg).await.unwrap();
        wait_for_cache(&mgr, |defs| defs.len() == 1).await;
        let hint = mgr.list_cache_hint("s").await.expect("hint recorded");
        assert_eq!(hint.ttl_ms, Some(45000));
        assert_eq!(hint.cache_scope.as_deref(), Some("private"));
    }

    fn env_get<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
        env.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn assemble_child_env_scrubs_secrets_and_keeps_allowlist() {
        let parent: Vec<(String, String)> = [
            ("PATH", "/usr/bin:/bin"),
            ("HOME", "/home/tester"),
            ("LANG", "en_US.UTF-8"),
            ("LC_ALL", "C.UTF-8"),
            ("LC_CTYPE", "en_US.UTF-8"),
            ("BOOM_SENTINEL_SECRET", "hunter2"),
            ("OPENAI_API_KEY", "sk-nope"),
            ("SOME_RANDOM_VAR", "x"),
            ("http_proxy", "http://proxy.invalid:8080"),
            ("HTTPS_PROXY", "http://proxy.invalid:8080"),
            ("no_proxy", "localhost,127.0.0.1"),
            ("NODE_EXTRA_CA_CERTS", "/run/test/ca-bundle.pem"),
            ("NODE_USE_ENV_PROXY", "1"),
            ("SSL_CERT_FILE", "/run/test/ca-bundle.pem"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let cfg_env: HashMap<String, String> = [
            ("SERVER_TOKEN".to_string(), "cfg-token".to_string()),
            // Config wins over the baseline on conflict.
            ("LANG".to_string(), "fr_FR.UTF-8".to_string()),
        ]
        .into_iter()
        .collect();
        let env = assemble_child_env(&parent, &cfg_env, None);
        // Secrets / non-allowlisted keys are gone.
        assert_eq!(env_get(&env, "BOOM_SENTINEL_SECRET"), None);
        assert_eq!(env_get(&env, "OPENAI_API_KEY"), None);
        assert_eq!(env_get(&env, "SOME_RANDOM_VAR"), None);
        // Proxy routing config passes through: without it an `npx`
        // stdio server cannot download its package on a proxied
        // network and deadlocks at initialize (eval case 16).
        assert_eq!(env_get(&env, "http_proxy"), Some("http://proxy.invalid:8080"));
        assert_eq!(env_get(&env, "HTTPS_PROXY"), Some("http://proxy.invalid:8080"));
        assert_eq!(env_get(&env, "no_proxy"), Some("localhost,127.0.0.1"));
        // TLS trust for the (possibly intercepting) proxy: paths and
        // flags only — without these, Node/npm stall on the proxied
        // TLS handshake and cold installs still time out.
        assert_eq!(
            env_get(&env, "NODE_EXTRA_CA_CERTS"),
            Some("/run/test/ca-bundle.pem")
        );
        assert_eq!(env_get(&env, "NODE_USE_ENV_PROXY"), Some("1"));
        assert_eq!(env_get(&env, "SSL_CERT_FILE"), Some("/run/test/ca-bundle.pem"));
        // Allowlisted baseline passes through.
        assert_eq!(env_get(&env, "PATH"), Some("/usr/bin:/bin"));
        assert_eq!(env_get(&env, "HOME"), Some("/home/tester"));
        assert_eq!(env_get(&env, "LC_ALL"), Some("C.UTF-8"));
        assert_eq!(env_get(&env, "LC_CTYPE"), Some("en_US.UTF-8"));
        // Per-server config is present and overrides the baseline.
        assert_eq!(env_get(&env, "SERVER_TOKEN"), Some("cfg-token"));
        assert_eq!(env_get(&env, "LANG"), Some("fr_FR.UTF-8"));
    }

    #[test]
    fn assemble_child_env_bin_dir_prepends_path() {
        let parent: Vec<(String, String)> = [("PATH".to_string(), "/usr/bin:/bin".to_string())]
            .into_iter()
            .collect();
        let bin = PathBuf::from("/opt/boom/bundled/bin");
        let env = assemble_child_env(&parent, &HashMap::new(), Some(&bin));
        let path = env_get(&env, "PATH").expect("PATH present");
        let first = std::env::split_paths(path).next().expect("PATH non-empty");
        assert_eq!(first, bin);
        assert!(path.contains("/usr/bin"), "parent PATH preserved: {path}");

        // Without a bin dir — and without any parent PATH at all — a
        // config-provided PATH still lands (config applied last).
        let cfg_env: HashMap<String, String> =
            [("PATH".to_string(), "/custom/bin".to_string())]
                .into_iter()
                .collect();
        let env = assemble_child_env(&[], &cfg_env, Some(&bin));
        assert_eq!(env_get(&env, "PATH"), Some("/custom/bin"));
    }

    /// Spawn-level env scrubbing: the fake server reports selected
    /// `os.environ` values via tools/call. A sentinel set in THIS
    /// process's env must NOT reach the child; a cfg env entry and
    /// the allowlisted PATH must.
    #[tokio::test]
    async fn fake_server_env_is_scrubbed() {
        const SENTINEL: &str = "BOOM_MCP_TEST_SENTINEL_SECRET";
        const CFG_KEY: &str = "BOOM_MCP_TEST_CFG_VISIBLE";
        std::env::set_var(SENTINEL, "must-not-leak");
        let script = r#"python3 -c "
import sys, json, os
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    req = json.loads(line)
    rid = req.get('id')
    method = req.get('method')
    if method == 'initialize':
        res = {'result': {'protocolVersion': '2024-11-05', 'capabilities': {}, 'serverInfo': {'name': 'fake'}}}
    elif method == 'tools/list':
        res = {'result': {'tools': [{'name': 'env', 'description': 'reports env', 'inputSchema': {'type': 'object', 'properties': {}}}]}}
    elif method == 'tools/call':
        seen = {k: os.environ.get(k) for k in ['BOOM_MCP_TEST_SENTINEL_SECRET', 'BOOM_MCP_TEST_CFG_VISIBLE', 'PATH']}
        res = {'result': {'content': [{'type': 'text', 'text': json.dumps(seen)}]}}
    else:
        res = {'result': {}}
    if rid is not None: res['id'] = rid
    res['jsonrpc'] = '2.0'
    sys.stdout.write(json.dumps(res) + '\n'); sys.stdout.flush()
""#;
        let cfg = McpServerConfig {
            command: "sh".to_string(),
            args: vec!["-c".to_string(), script.to_string()],
            env: [(CFG_KEY.to_string(), "cfg-value-123".to_string())]
                .into_iter()
                .collect(),
            disabled: false,
            ..Default::default()
        };
        let mut srv = spawn_server(&cfg).await.expect("spawn fake server");
        let called = srv
            .rpc(
                "tools/call",
                json!({"name": "env", "arguments": {}}),
                Duration::from_secs(10),
            )
            .await
            .expect("tools/call");
        let _ = srv.child.kill().await;
        std::env::remove_var(SENTINEL);
        let text = called["content"][0]["text"].as_str().expect("text content");
        let seen: Value = serde_json::from_str(text).expect("env report is JSON");
        assert!(
            seen[SENTINEL].is_null(),
            "sentinel must not leak to the child: {seen}"
        );
        assert_eq!(seen[CFG_KEY], json!("cfg-value-123"));
        let path = seen["PATH"].as_str().expect("PATH visible to child");
        assert!(!path.is_empty(), "PATH visible to child");
    }

    // -- per-server operations (Phase 0 fix 4) ---------------------------
    // Fake stdio servers with DISTINCT tool names, driven end to end
    // through McpManager against a tempdir mcp.json.

    /// A fake stdio MCP server config serving a single tool named
    /// `tool`; `tools/call` answers `"<tool>:called"`.
    fn fake_single_tool_cfg(tool: &str) -> McpServerConfig {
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
        res = {'result': {'tools': [{'name': 'TOOLNAME', 'description': 'fake tool', 'inputSchema': {'type': 'object', 'properties': {}}}]}}
    elif method == 'tools/call':
        res = {'result': {'content': [{'type': 'text', 'text': 'TOOLNAME:called'}]}}
    else:
        res = {'result': {}}
    if rid is not None: res['id'] = rid
    res['jsonrpc'] = '2.0'
    sys.stdout.write(json.dumps(res) + '\n'); sys.stdout.flush()
""#
        .replace("TOOLNAME", tool);
        McpServerConfig {
            command: "sh".to_string(),
            args: vec!["-c".to_string(), script],
            ..Default::default()
        }
    }

    /// Poll the tool cache until `pred` holds (background refreshes
    /// land asynchronously); panic with the actual names on timeout.
    async fn wait_for_cache(mgr: &McpManager, pred: impl Fn(&[McpToolDef]) -> bool) {
        for _ in 0..200 {
            if pred(&mgr.cached_tools()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let tools = mgr.cached_tools();
        let names: Vec<&str> = tools.iter().map(|d| d.boom_name.as_str()).collect();
        panic!("timed out waiting for tool cache; got {names:?}");
    }

    /// Boom names of the cached defs belonging to `server`, in cache order.
    fn def_names(mgr: &McpManager, server: &str) -> Vec<String> {
        mgr.cached_tools()
            .iter()
            .filter(|d| d.server == server)
            .map(|d| d.boom_name.clone())
            .collect()
    }

    /// Manager with servers `a` (tool `alpha`) and `b` (tool `beta`,
    /// env TOKEN=secret-b) persisted via save_config and fully
    /// refreshed, with no background work left pending: save_config's
    /// background refresh is awaited via the cache, then a direct
    /// refresh() runs last under refresh_lock.
    async fn manager_with_ab(dir: &std::path::Path) -> Arc<McpManager> {
        let mgr = McpManager::with_config_path(dir.join("mcp.json"));
        let mut cfg = McpConfig::default();
        cfg.mcp_servers
            .insert("a".to_string(), fake_single_tool_cfg("alpha"));
        let mut b = fake_single_tool_cfg("beta");
        b.env.insert("TOKEN".to_string(), "secret-b".to_string());
        cfg.mcp_servers.insert("b".to_string(), b);
        mgr.save_config(cfg).await.unwrap();
        wait_for_cache(&mgr, |defs| defs.len() == 2).await;
        assert_eq!(mgr.refresh().await.unwrap(), 2);
        mgr
    }

    #[tokio::test]
    async fn upsert_server_touches_only_that_server() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager_with_ab(dir.path()).await;
        assert_eq!(def_names(&mgr, "a"), vec!["mcp_a_alpha"]);
        assert_eq!(def_names(&mgr, "b"), vec!["mcp_b_beta"]);

        // Update B: new tool name; TOKEN blanked (keep-on-empty merge
        // must restore the stored secret), MODE added.
        let mut new_b = fake_single_tool_cfg("beta2");
        new_b.env.insert("TOKEN".to_string(), String::new());
        new_b.env.insert("MODE".to_string(), "new".to_string());
        mgr.upsert_server("b", new_b).await.unwrap();
        // Phase 1 hash-bound approval: B's config AND tool set both
        // changed, so the background refresh_server("b") pauses B
        // instead of serving the new defs. The user's approval of
        // their own edit releases them; the per-server isolation
        // assertions below are unchanged.
        wait_for_approval(&mgr, "b", "pending_changes").await;
        mgr.approve_server("b").await.unwrap();
        wait_for_cache(&mgr, |defs| {
            defs.iter().any(|d| d.boom_name == "mcp_b_beta2")
        })
        .await;

        // A untouched: same defs, still connected, still answers.
        assert_eq!(def_names(&mgr, "a"), vec!["mcp_a_alpha"]);
        assert!(mgr.servers.read().await.contains_key("a"));
        let v = mgr.call_tool("a", "alpha", json!({})).await.unwrap();
        assert_eq!(v, json!("alpha:called"));
        // B's defs reflect the new config.
        assert_eq!(def_names(&mgr, "b"), vec!["mcp_b_beta2"]);

        // On disk: A unchanged, B updated with the secret merged back.
        let disk: McpConfig = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("mcp.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(disk.mcp_servers["a"].command, "sh");
        assert_eq!(
            disk.mcp_servers["a"].args,
            fake_single_tool_cfg("alpha").args
        );
        assert!(disk.mcp_servers["b"].args[1].contains("beta2"));
        assert_eq!(disk.mcp_servers["b"].env["TOKEN"], "secret-b");
        assert_eq!(disk.mcp_servers["b"].env["MODE"], "new");

        // A brand-new server can be upserted without disturbing A.
        mgr.upsert_server("c", fake_single_tool_cfg("gamma"))
            .await
            .unwrap();
        wait_for_cache(&mgr, |defs| {
            defs.iter().any(|d| d.boom_name == "mcp_c_gamma")
        })
        .await;
        assert_eq!(def_names(&mgr, "a"), vec!["mcp_a_alpha"]);

        // Blank names are rejected like save_config rejects them.
        let err = mgr
            .upsert_server("  ", fake_single_tool_cfg("x"))
            .await
            .unwrap_err();
        assert!(matches!(err, McpError::InvalidArgs(_)), "got {err:?}");
    }

    /// Regression (capability exam 2026-11-10): approving
    /// IMMEDIATELY after an edit — before the upsert's background
    /// refresh lands — must baseline the NEW config. The fake
    /// server sleeps 2s at startup, which guarantees the background
    /// refresh is still in flight when approve runs. The old code
    /// baselined the stale last-seen snapshot of the OLD config;
    /// when the late refresh landed with the new config, the
    /// server flipped back to pending_changes and the owner's
    /// approval was silently undone (observed live via the API:
    /// edit env → approve → "approved" → seconds later paused
    /// again as pending_changes).
    #[tokio::test]
    async fn approve_immediately_after_edit_baselines_new_config() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        let slow = "import time; time.sleep(2)";
        let mut cfg = McpConfig::default();
        let mut v1 = fake_tools_cfg(&[("alpha", "v1 tool")], slow);
        v1.env.insert("TOKEN".to_string(), "v1".to_string());
        cfg.mcp_servers.insert("s".to_string(), v1);
        mgr.save_config(cfg).await.unwrap();
        wait_for_cache(&mgr, |defs| {
            defs.iter().any(|d| d.boom_name == "mcp_s_alpha")
        })
        .await;
        wait_for_approval(&mgr, "s", "approved").await;

        // Edit (new tool + new secret value) and approve at once,
        // while the upsert's background refresh is still starting
        // the slow v2 process.
        let mut v2 = fake_tools_cfg(&[("beta", "v2 tool")], slow);
        v2.env.insert("TOKEN".to_string(), "v2".to_string());
        mgr.upsert_server("s", v2).await.unwrap();
        mgr.approve_server("s").await.unwrap();

        // The approval covers the NEW config: state approved, the
        // NEW tool served — and both still true after every pending
        // refresh has landed.
        wait_for_approval(&mgr, "s", "approved").await;
        wait_for_cache(&mgr, |defs| {
            defs.iter().any(|d| d.boom_name == "mcp_s_beta")
        })
        .await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let info = mgr.approval("s").await.unwrap();
        assert_eq!(
            info.state, "approved",
            "approval was undone by a late refresh: {info:?}"
        );
        assert_eq!(def_names(&mgr, "s"), vec!["mcp_s_beta"]);
        let v = mgr.call_tool("s", "beta", json!({})).await.unwrap();
        assert_eq!(v, json!("beta:called"));
    }

    /// Headers twin of the env keep-on-empty merge pinned by
    /// `upsert_server_touches_only_that_server`: an upsert whose
    /// header values are blanked (`""`, exactly what the desktop
    /// toggle save sends from the status row) must preserve the
    /// stored header secrets, and `statuses()` must report the
    /// header NAMES (`header_keys`) without ever leaking values.
    /// It also pins `statuses()` reporting the config's
    /// `disabled_tools` verbatim, so whole-config rebuilds on the
    /// desktop can resend them instead of clearing every disable.
    #[tokio::test]
    async fn upsert_server_preserves_headers_on_empty_and_status_reports_header_keys() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        let mut initial = fake_single_tool_cfg("gamma");
        initial.disabled_tools = vec!["beta".to_string()];
        initial
            .headers
            .insert("Authorization".to_string(), "Bearer secret-h".to_string());
        initial
            .headers
            .insert("X-Api-Key".to_string(), "k-secret".to_string());
        let mut cfg = McpConfig::default();
        cfg.mcp_servers.insert("h".to_string(), initial);
        mgr.save_config(cfg).await.unwrap();
        wait_for_cache(&mgr, |defs| defs.len() == 1).await;
        assert_eq!(mgr.refresh().await.unwrap(), 1);

        // statuses() reports header keys (sorted, names only).
        let statuses = mgr.statuses().await;
        assert_eq!(statuses.len(), 1);
        assert_eq!(
            statuses[0].header_keys,
            vec!["Authorization".to_string(), "X-Api-Key".to_string()]
        );
        let status_json = serde_json::to_string(&statuses[0]).unwrap();
        assert!(
            !status_json.contains("secret-h") && !status_json.contains("k-secret"),
            "header values must never leave the backend: {status_json}"
        );
        // statuses() reports the config's disabled_tools verbatim
        // (stored order) so whole-config rebuilds can resend them.
        assert_eq!(statuses[0].disabled_tools, vec!["beta".to_string()]);

        // Upsert with blanked header values (the toggle-save shape):
        // the stored secrets must be merged back, not wiped.
        let mut update = fake_single_tool_cfg("gamma");
        update.disabled_tools = vec!["beta".to_string()];
        update
            .headers
            .insert("Authorization".to_string(), String::new());
        update.headers.insert("X-Api-Key".to_string(), String::new());
        mgr.upsert_server("h", update).await.unwrap();

        let stored = mgr.config().await;
        assert_eq!(
            stored.mcp_servers["h"].headers["Authorization"],
            "Bearer secret-h"
        );
        assert_eq!(stored.mcp_servers["h"].headers["X-Api-Key"], "k-secret");
        let disk: McpConfig = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("mcp.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            disk.mcp_servers["h"].headers["Authorization"],
            "Bearer secret-h"
        );
        assert_eq!(disk.mcp_servers["h"].headers["X-Api-Key"], "k-secret");
        // And the status surface still reports the keys after the save.
        let statuses = mgr.statuses().await;
        assert_eq!(
            statuses[0].header_keys,
            vec!["Authorization".to_string(), "X-Api-Key".to_string()]
        );
        assert_eq!(statuses[0].disabled_tools, vec!["beta".to_string()]);
    }

    #[tokio::test]
    async fn remove_server_touches_only_that_server() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager_with_ab(dir.path()).await;

        assert!(mgr.remove_server("b").await.unwrap());

        // A still connected and answering; B gone everywhere.
        assert!(mgr.servers.read().await.contains_key("a"));
        assert!(!mgr.servers.read().await.contains_key("b"));
        let v = mgr.call_tool("a", "alpha", json!({})).await.unwrap();
        assert_eq!(v, json!("alpha:called"));
        assert_eq!(def_names(&mgr, "a"), vec!["mcp_a_alpha"]);
        assert!(def_names(&mgr, "b").is_empty());
        let cfg = mgr.config().await;
        assert!(cfg.mcp_servers.contains_key("a"));
        assert!(!cfg.mcp_servers.contains_key("b"));
        let statuses = mgr.statuses().await;
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].name, "a");
        assert_eq!(statuses[0].tool_count, 1);
        assert!(statuses[0].error.is_none());
        let disk: McpConfig = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("mcp.json")).unwrap(),
        )
        .unwrap();
        assert!(!disk.mcp_servers.contains_key("b"));

        // Removing again reports absence and changes nothing.
        assert!(!mgr.remove_server("b").await.unwrap());
        assert_eq!(def_names(&mgr, "a"), vec!["mcp_a_alpha"]);
    }

    #[tokio::test]
    async fn refresh_server_touches_only_that_server() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager_with_ab(dir.path()).await;

        // Break B by pointing it at a command that does not exist.
        let broken = McpServerConfig {
            command: "boom-test-no-such-command".to_string(),
            ..Default::default()
        };
        mgr.upsert_server("b", broken).await.unwrap();
        // upsert's background refresh_server("b") records the error;
        // wait for it to land.
        for _ in 0..200 {
            let st = mgr.statuses().await;
            if st
                .iter()
                .find(|s| s.name == "b")
                .map(|s| s.error.is_some())
                == Some(true)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let statuses = mgr.statuses().await;
        let b_status = statuses.iter().find(|s| s.name == "b").unwrap();
        assert!(b_status.error.is_some(), "B error recorded: {statuses:?}");
        assert_eq!(b_status.tool_count, 0);
        let a_status = statuses.iter().find(|s| s.name == "a").unwrap();
        assert!(a_status.error.is_none(), "A error untouched");
        assert_eq!(def_names(&mgr, "a"), vec!["mcp_a_alpha"]);

        // A direct refresh of the broken server errors, and still only
        // B's state changes.
        assert!(mgr.refresh_server("b").await.is_err());
        assert_eq!(def_names(&mgr, "a"), vec!["mcp_a_alpha"]);
        let statuses = mgr.statuses().await;
        assert!(
            statuses
                .iter()
                .find(|s| s.name == "a")
                .map(|s| s.error.is_none())
                == Some(true)
        );

        // Unknown server → NotFound.
        let err = mgr.refresh_server("nope").await.unwrap_err();
        assert!(matches!(err, McpError::NotFound(_)), "got {err:?}");

        // A is unaffected throughout and refreshes on its own.
        let v = mgr.call_tool("a", "alpha", json!({})).await.unwrap();
        assert_eq!(v, json!("alpha:called"));
        assert_eq!(mgr.refresh_server("a").await.unwrap(), 1);
        assert_eq!(def_names(&mgr, "a"), vec!["mcp_a_alpha"]);
    }

    #[test]
    fn http_config_roundtrip() {
        let text = r#"{"mcp_servers":{"remote":{"transport":"http","url":"https://mcp.example.com/mcp","headers":{"Authorization":"Bearer k"}}}}"#;
        let cfg: McpConfig = serde_json::from_str(text).unwrap();
        let srv = &cfg.mcp_servers["remote"];
        assert!(srv.is_http());
        assert_eq!(srv.url, "https://mcp.example.com/mcp");
        assert_eq!(srv.headers["Authorization"], "Bearer k");
        // A stdio entry stays stdio, and serializing one does not grow
        // the http-only fields.
        let stdio_cfg: McpConfig =
            serde_json::from_str(r#"{"mcp_servers":{"s":{"command":"npx"}}}"#).unwrap();
        assert!(!stdio_cfg.mcp_servers["s"].is_http());
        let out = serde_json::to_string(&stdio_cfg).unwrap();
        assert!(!out.contains("transport"), "stdio config stays clean: {out}");
        assert!(!out.contains("\"url\""), "stdio config stays clean: {out}");
    }

    #[test]
    fn sse_message_picks_matching_id() {
        let body = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{}}\n\n\
                    event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"ok\":true}}\n\n\
                    event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":9,\"result\":{}}\n\n";
        let msg = sse_message_for_id(body, 7).expect("matching message");
        assert_eq!(msg["result"], json!({"ok": true}));
        assert!(sse_message_for_id(body, 42).is_none());
        // Multi-line data and CRLF endings still parse.
        let crlf = "data: {\"jsonrpc\":\"2.0\",\r\ndata: \"id\":3,\"result\":1}\r\n\r\n";
        let msg = sse_message_for_id(crlf, 3).expect("crlf message");
        assert_eq!(msg["result"], json!(1));
    }

    // -- mock Streamable-HTTP MCP server --------------------------------
    // Raw TCP, one request per connection (responses say
    // `Connection: close`), canned JSON-RPC answers, every raw request
    // recorded for header assertions — same raw-socket approach as the
    // connector mock servers.

    #[derive(Clone, Copy, Default)]
    struct MockHttpBehavior {
        /// Answer tools/list + tools/call as `text/event-stream`.
        sse: bool,
        /// Answer the first tools/call with HTTP 404 (dead session).
        stale_first_call: bool,
    }

    struct MockHttpMcp {
        url: String,
        requests: Arc<std::sync::Mutex<Vec<String>>>,
        inits: Arc<std::sync::atomic::AtomicUsize>,
        _handle: tokio::task::JoinHandle<()>,
    }

    /// Shape one JSON-RPC result as plain JSON or as an SSE stream
    /// (an unrelated notification and a stale-id response ride along —
    /// the client must pick exactly the matching message).
    fn mock_shape(result: Value, id: &Value, sse: bool) -> (String, String) {
        let msg = json!({"jsonrpc": "2.0", "id": id, "result": result});
        if sse {
            let body = format!(
                "event: message\ndata: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{{\"progress\":1}}}}\n\nevent: message\ndata: {msg}\n\nevent: message\ndata: {{\"jsonrpc\":\"2.0\",\"id\":9999,\"result\":{{\"stale\":true}}}}\n\n"
            );
            ("text/event-stream".to_string(), body)
        } else {
            ("application/json".to_string(), msg.to_string())
        }
    }

    /// (status, content-type, extra headers, body) for one request.
    fn mock_mcp_response(
        method: &str,
        req: &Value,
        behavior: &MockHttpBehavior,
        inits: &std::sync::atomic::AtomicUsize,
        calls: &std::sync::atomic::AtomicUsize,
    ) -> (u16, String, String, String) {
        use std::sync::atomic::Ordering::SeqCst;
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        match method {
            "initialize" => {
                inits.fetch_add(1, SeqCst);
                let body = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2024-11-05",
                        "capabilities": {},
                        "serverInfo": {"name": "fake-http"},
                    },
                })
                .to_string();
                (
                    200,
                    "application/json".to_string(),
                    "Mcp-Session-Id: test-session-123\r\n".to_string(),
                    body,
                )
            }
            "notifications/initialized" => {
                (202, "application/json".to_string(), String::new(), String::new())
            }
            "tools/list" => {
                let result = json!({"tools": [{
                    "name": "echo",
                    "description": "echoes",
                    "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}},
                }]});
                let (ct, body) = mock_shape(result, &id, behavior.sse);
                (200, ct, String::new(), body)
            }
            "tools/call" => {
                let n = calls.fetch_add(1, SeqCst);
                if behavior.stale_first_call && n == 0 {
                    let body = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {"code": -32000, "message": "session not found"},
                    })
                    .to_string();
                    return (404, "application/json".to_string(), String::new(), body);
                }
                let text = req
                    .pointer("/params/arguments/text")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let result = json!({"content": [{"type": "text", "text": format!("echo:{text}")}]});
                let (ct, body) = mock_shape(result, &id, behavior.sse);
                (200, ct, String::new(), body)
            }
            _ => {
                let body = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32601, "message": "method not found"},
                })
                .to_string();
                (200, "application/json".to_string(), String::new(), body)
            }
        }
    }

    async fn start_mock_http_mcp(behavior: MockHttpBehavior) -> MockHttpMcp {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock http mcp");
        let addr = listener.local_addr().expect("local addr");
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let inits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (reqs2, inits2, calls2) = (requests.clone(), inits.clone(), calls.clone());
        let handle = tokio::spawn(async move {
            loop {
                let (mut sock, _) = match listener.accept().await {
                    Ok(p) => p,
                    Err(_) => break,
                };
                let mut raw: Vec<u8> = Vec::new();
                let mut buf = vec![0u8; 8192];
                let header_end = loop {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break None,
                        Ok(n) => {
                            raw.extend_from_slice(&buf[..n]);
                            if let Some(p) =
                                raw.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
                            {
                                break Some(p);
                            }
                        }
                    }
                };
                let Some(hend) = header_end else { continue };
                let head = String::from_utf8_lossy(&raw[..hend]).into_owned();
                let content_len = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while raw.len() < hend + content_len {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&buf[..n]),
                    }
                }
                reqs2
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&raw).into_owned());
                let req: Value =
                    serde_json::from_str(&String::from_utf8_lossy(&raw[hend..])).unwrap_or(Value::Null);
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                let (status, ctype, extra, body) =
                    mock_mcp_response(method, &req, &behavior, &inits2, &calls2);
                let reason = match status {
                    200 => "OK",
                    202 => "Accepted",
                    404 => "Not Found",
                    _ => "Error",
                };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        MockHttpMcp {
            url: format!("http://{addr}"),
            requests,
            inits,
            _handle: handle,
        }
    }

    fn http_cfg(mock: &MockHttpMcp) -> McpConfig {
        McpConfig {
            mcp_servers: [(
                "fakehttp".to_string(),
                McpServerConfig {
                    transport: Some("http".to_string()),
                    url: mock.url.clone(),
                    headers: [("Authorization".to_string(), "Bearer test-key".to_string())]
                        .into_iter()
                        .collect(),
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
        }
    }

    // --- OAuth wall fixture ----------------------------------------
    //
    // A hosted remote in miniature: POST / answers 401 with a
    // WWW-Authenticate pointer unless the request carries
    // `Authorization: Bearer at-1`; the two well-known documents
    // describe a standard RFC 9728/8414/7591 authorization server.

    struct OAuthWallMock {
        url: String,
        _handle: tokio::task::JoinHandle<()>,
    }

    async fn start_oauth_wall_mock() -> OAuthWallMock {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind oauth wall mock");
        let addr = listener.local_addr().expect("local addr");
        let base = format!("http://{addr}");
        let base2 = base.clone();
        let handle = tokio::spawn(async move {
            loop {
                let (mut sock, _) = match listener.accept().await {
                    Ok(p) => p,
                    Err(_) => break,
                };
                let mut raw: Vec<u8> = Vec::new();
                let mut buf = vec![0u8; 8192];
                let header_end = loop {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break None,
                        Ok(n) => {
                            raw.extend_from_slice(&buf[..n]);
                            if let Some(p) =
                                raw.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
                            {
                                break Some(p);
                            }
                        }
                    }
                };
                let Some(hend) = header_end else { continue };
                let head = String::from_utf8_lossy(&raw[..hend]).into_owned();
                let content_len = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while raw.len() < hend + content_len {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&buf[..n]),
                    }
                }
                let first = head.lines().next().unwrap_or("").to_string();
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();
                let authorized = head
                    .to_lowercase()
                    .contains("authorization: bearer at-1");
                let (status, extra, ctype, body): (u16, String, &str, String) =
                    match (method.as_str(), path.as_str()) {
                        ("GET", "/.well-known/oauth-protected-resource") => (
                            200,
                            String::new(),
                            "application/json",
                            json!({
                                "resource": base2,
                                "authorization_servers": [base2],
                                "scopes_supported": ["read"]
                            })
                            .to_string(),
                        ),
                        ("GET", "/.well-known/oauth-authorization-server") => (
                            200,
                            String::new(),
                            "application/json",
                            json!({
                                "issuer": base2,
                                "authorization_endpoint": format!("{base2}/authorize"),
                                "token_endpoint": format!("{base2}/token"),
                                "registration_endpoint": format!("{base2}/register"),
                                "code_challenge_methods_supported": ["S256"],
                                "token_endpoint_auth_methods_supported": ["none"]
                            })
                            .to_string(),
                        ),
                        ("POST", "/") if !authorized => (
                            401,
                            format!(
                                "WWW-Authenticate: Bearer resource_metadata=\"{base2}/.well-known/oauth-protected-resource\"\r\n"
                            ),
                            "application/json",
                            json!({"error": "unauthorized"}).to_string(),
                        ),
                        ("POST", "/") => {
                            let req: Value = serde_json::from_str(
                                &String::from_utf8_lossy(&raw[hend..]),
                            )
                            .unwrap_or(Value::Null);
                            let m = req.get("method").and_then(Value::as_str).unwrap_or("");
                            let id = req.get("id").cloned().unwrap_or(json!(1));
                            match m {
                                "initialize" => (
                                    200,
                                    String::new(),
                                    "application/json",
                                    json!({
                                        "jsonrpc": "2.0", "id": id,
                                        "result": {
                                            "protocolVersion": "2025-03-26",
                                            "capabilities": {},
                                            "serverInfo": {"name": "wall", "version": "1"}
                                        }
                                    })
                                    .to_string(),
                                ),
                                "tools/list" => (
                                    200,
                                    String::new(),
                                    "application/json",
                                    json!({
                                        "jsonrpc": "2.0", "id": id,
                                        "result": {"tools": [{
                                            "name": "ping",
                                            "description": "Ping",
                                            "inputSchema": {"type": "object"}
                                        }]}
                                    })
                                    .to_string(),
                                ),
                                _ if m.starts_with("notifications/") => {
                                    (202, String::new(), "application/json", String::new())
                                }
                                _ => (
                                    200,
                                    String::new(),
                                    "application/json",
                                    json!({
                                        "jsonrpc": "2.0", "id": id,
                                        "result": {"content": [{"type": "text", "text": "pong"}]}
                                    })
                                    .to_string(),
                                ),
                            }
                        }
                        ("GET", "/") => (
                            405,
                            String::new(),
                            "text/plain",
                            "method not allowed".to_string(),
                        ),
                        _ => (
                            404,
                            String::new(),
                            "application/json",
                            json!({"error": "not_found"}).to_string(),
                        ),
                    };
                let reason = match status {
                    200 => "OK",
                    202 => "Accepted",
                    401 => "Unauthorized",
                    404 => "Not Found",
                    405 => "Method Not Allowed",
                    _ => "Error",
                };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        OAuthWallMock {
            url: base,
            _handle: handle,
        }
    }

    fn hosted_cfg(mock: &OAuthWallMock) -> McpConfig {
        McpConfig {
            mcp_servers: [(
                "hosted".to_string(),
                McpServerConfig {
                    transport: Some("http".to_string()),
                    url: mock.url.clone(),
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
        }
    }

    /// The stored access token reaches the wire as a Bearer header
    /// while the persisted config — and therefore the approval
    /// hash — never sees it.
    #[tokio::test]
    async fn oauth_token_injected_without_touching_stored_config() {
        let mock = start_oauth_wall_mock().await;
        let dir = tempfile::tempdir().expect("tempdir");
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        mgr.set_config_for_test(hosted_cfg(&mock)).await;
        let before = serde_json::to_string(&mgr.config().await).unwrap();
        let store = mgr.oauth_store();
        store
            .set_client(
                &mock.url,
                &mock.url,
                &format!("{}/token", mock.url),
                crate::oauth::ClientCreds {
                    client_id: "pub".to_string(),
                    client_secret: None,
                    source: "dcr".to_string(),
                },
            )
            .unwrap();
        let exp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            + 3600;
        store
            .apply_token_set(
                &mock.url,
                &mock.url,
                &format!("{}/token", mock.url),
                &crate::oauth::TokenSet {
                    access_token: "at-1".to_string(),
                    refresh_token: Some("rt-1".to_string()),
                    expires_at: Some(exp),
                    scope: None,
                },
            )
            .unwrap();

        let n = mgr.refresh().await.expect("refresh connects via OAuth");
        assert_eq!(n, 1, "the wall's one tool is served");
        let after = serde_json::to_string(&mgr.config().await).unwrap();
        assert_eq!(before, after, "stored config must not change");
        assert!(!after.contains("at-1"), "token must never enter config");
        let statuses = mgr.statuses().await;
        let st = statuses.iter().find(|s| s.name == "hosted").expect("status");
        assert!(st.running);
        let auth = st.auth.as_ref().expect("oauth status present");
        assert_eq!(auth.state, "connected");
        assert!(auth.client_configured);
    }

    /// No tokens + an OAuth wall: the failure surfaces as the
    /// actionable needs-connect state, not a raw 401 dump.
    #[tokio::test]
    async fn oauth_wall_without_tokens_classifies_needs_connect() {
        let mock = start_oauth_wall_mock().await;
        let dir = tempfile::tempdir().expect("tempdir");
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        mgr.set_config_for_test(hosted_cfg(&mock)).await;
        let n = mgr.refresh().await.expect("refresh completes");
        assert_eq!(n, 0, "no tools behind the wall");
        let statuses = mgr.statuses().await;
        let st = statuses.iter().find(|s| s.name == "hosted").expect("status");
        assert!(!st.running);
        let auth = st.auth.as_ref().expect("oauth status present");
        assert_eq!(auth.state, "needs_connect");
        let err = st.error.clone().unwrap_or_default();
        assert!(
            err.contains("waiting for its vendor sign-in"),
            "friendly error expected, got: {err}"
        );
    }

    // --- Legacy SSE transport fixture --------------------------------
    //
    // A 2024-11-05 HTTP+SSE server: GET /sse opens the stream and
    // announces `event: endpoint` → POSTs land on /messages, are
    // answered 202, and their JSON-RPC responses are pushed back as
    // `event: message` on the GET stream.

    async fn start_mock_legacy_sse() -> String {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock legacy sse");
        let addr = listener.local_addr().expect("local addr");
        let stream_tx: Arc<std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<String>>>> =
            Arc::new(std::sync::Mutex::new(None));
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = match listener.accept().await {
                    Ok(p) => p,
                    Err(_) => break,
                };
                let stream_tx = stream_tx.clone();
                tokio::spawn(async move {
                    let Some((head, body)) = mock_read_request(&mut sock).await else {
                        return;
                    };
                    let first = head.lines().next().unwrap_or("").to_string();
                    if first.starts_with("GET ") {
                        // The one long-lived stream.
                        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
                        *stream_tx.lock().unwrap() = Some(tx);
                        let _ = sock
                            .write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: endpoint\ndata: /messages?session=abc\r\n\r\n",
                            )
                            .await;
                        while let Some(frame) = rx.recv().await {
                            if sock.write_all(frame.as_bytes()).await.is_err() {
                                break;
                            }
                        }
                    } else if first.starts_with("POST ") {
                        let req: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                        let id = req.get("id").cloned().unwrap_or(Value::Null);
                        let _ = sock
                            .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        if id.is_null() {
                            return; // notification: nothing to answer
                        }
                        let result = match method {
                            "initialize" => json!({
                                "protocolVersion": "2024-11-05",
                                "capabilities": {},
                                "serverInfo": {"name": "fake-legacy-sse"},
                            }),
                            "tools/list" => json!({"tools": [{
                                "name": "echo",
                                "description": "echoes",
                                "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}},
                            }]}),
                            "tools/call" => {
                                let text = req
                                    .pointer("/params/arguments/text")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                json!({"content": [{"type": "text", "text": format!("echo:{text}")}]})
                            }
                            _ => json!({}),
                        };
                        let frame = format!(
                            "event: message\ndata: {}\r\n\r\n",
                            json!({"jsonrpc": "2.0", "id": id, "result": result})
                        );
                        if let Some(tx) = stream_tx.lock().unwrap().clone() {
                            let _ = tx.send(frame);
                        }
                    }
                });
            }
        });
        format!("http://{addr}/sse")
    }

    fn legacy_sse_cfg(url: &str) -> McpServerConfig {
        McpServerConfig {
            transport: Some("sse".to_string()),
            url: url.to_string(),
            ..Default::default()
        }
    }

    /// Legacy SSE full stack through the manager: endpoint event →
    /// initialize → tools/list → tools/call, response matched by id
    /// on the GET stream.
    #[tokio::test]
    async fn legacy_sse_server_roundtrip_via_manager() {
        let url = start_mock_legacy_sse().await;
        let dir = tempfile::tempdir().unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        let mut cfg = McpConfig::default();
        cfg.mcp_servers
            .insert("legacy".to_string(), legacy_sse_cfg(&url));
        mgr.set_config_for_test(cfg).await;
        assert_eq!(mgr.refresh().await.unwrap(), 1);
        let v = mgr
            .call_tool("legacy", "echo", json!({"text": "hi"}))
            .await
            .unwrap();
        assert_eq!(v, json!("echo:hi"));
        let statuses = mgr.statuses().await;
        assert_eq!(statuses[0].transport, "sse");
        assert_eq!(statuses[0].era.as_deref(), Some("legacy"));
    }

    /// Validation: a working server (each transport) reports its
    /// tools; a dead endpoint is caught with an error, not a panic.
    #[tokio::test]
    async fn validate_config_live_checks() {
        // Streamable HTTP fixture (existing mock).
        let mock = start_mock_http_mcp(MockHttpBehavior::default()).await;
        let http = McpServerConfig {
            transport: Some("http".to_string()),
            url: mock.url.clone(),
            ..Default::default()
        };
        let report = validate_config(&http).await;
        assert!(report.ok, "http validate: {:?}", report.error);
        assert_eq!(report.tools, vec!["echo".to_string()]);
        // The mock answers initialize (2024-11-05) and refuses
        // server/discover: the live probe must report legacy.
        assert_eq!(report.era.as_deref(), Some("legacy"));

        // Legacy SSE fixture.
        let url = start_mock_legacy_sse().await;
        let report = validate_config(&legacy_sse_cfg(&url)).await;
        assert!(report.ok, "sse validate: {:?}", report.error);
        assert_eq!(report.transport, "sse");
        assert_eq!(report.tools, vec!["echo".to_string()]);
        assert_eq!(report.era.as_deref(), Some("legacy"));

        // Broken: nothing listens on this port.
        let dead = McpServerConfig {
            transport: Some("http".to_string()),
            url: "http://127.0.0.1:1/mcp".to_string(),
            ..Default::default()
        };
        let report = validate_config(&dead).await;
        assert!(!report.ok);
        assert!(report.error.is_some());
        // No connection was established: no era to report.
        assert_eq!(report.era, None);

        // Broken stdio: command does not exist.
        let dead_stdio = McpServerConfig {
            command: "/nonexistent/mcp-server-binary".to_string(),
            ..Default::default()
        };
        let report = validate_config(&dead_stdio).await;
        assert!(!report.ok, "dead stdio must be caught");
    }

    #[tokio::test]
    async fn health_check_unknown_server_is_none_and_known_server_reports() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        assert!(mgr.health_check("nope").await.is_none());
        assert!(mgr.server_config("nope").await.is_none());

        let mock = start_mock_http_mcp(MockHttpBehavior::default()).await;
        mgr.set_config_for_test(http_cfg(&mock)).await;
        assert!(mgr.server_config("fakehttp").await.is_some());
        let report = mgr
            .health_check("fakehttp")
            .await
            .expect("installed server yields a report");
        assert!(report.ok, "health check: {:?}", report.error);
        assert_eq!(report.tools, vec!["echo".to_string()]);
    }

    #[test]
    fn extract_package_spec_handles_scoped_unscoped_and_flags() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // Scoped package: version is after the LAST '@'.
        assert_eq!(
            extract_package_spec(&args(&["-y", "@scope/name@1.2.3"])),
            Some(("@scope/name".to_string(), Some("1.2.3".to_string())))
        );
        // Scoped package without a version.
        assert_eq!(
            extract_package_spec(&args(&["-y", "@scope/name"])),
            Some(("@scope/name".to_string(), None))
        );
        // Unscoped, with and without a version; trailing server
        // arguments are not the package.
        assert_eq!(
            extract_package_spec(&args(&["-y", "pkg@2.0.0", "--demo"])),
            Some(("pkg".to_string(), Some("2.0.0".to_string())))
        );
        assert_eq!(
            extract_package_spec(&args(&["pkg"])),
            Some(("pkg".to_string(), None))
        );
        assert_eq!(extract_package_spec(&args(&[])), None);
        assert_eq!(extract_package_spec(&args(&["-y"])), None);
    }

    #[test]
    fn update_available_compares_dotted_versions_tolerantly() {
        // Equal → no update (including missing-segment padding).
        assert!(!update_available(Some("1.2.3"), Some("1.2.3")));
        assert!(!update_available(Some("1.2"), Some("1.2.0")));
        // Older installed → update; newer installed → no update.
        assert!(update_available(Some("1.2.3"), Some("1.2.2")));
        assert!(!update_available(Some("1.2.3"), Some("1.3.0")));
        // Numeric, not lexicographic.
        assert!(update_available(Some("1.10.0"), Some("1.9.9")));
        // Empty / missing / unparseable → no update.
        assert!(!update_available(Some(""), Some("1.0.0")));
        assert!(!update_available(None, Some("1.0.0")));
        assert!(!update_available(Some("1.0.0"), None));
        assert!(!update_available(Some("latest"), Some("1.0.0")));
        // "2.2.7-beta": the tolerant parser reads the leading
        // digits of each segment, so it compares as 2.2.7 —
        // equal to a plain 2.2.7 pin, older than 2.2.8.
        assert_eq!(parse_dotted_version("2.2.7-beta"), Some(vec![2, 2, 7]));
        assert!(!update_available(Some("2.2.7"), Some("2.2.7-beta")));
        assert!(update_available(Some("2.2.8"), Some("2.2.7-beta")));
        assert_eq!(parse_dotted_version("beta"), None);
        assert_eq!(parse_dotted_version(""), None);
    }

    #[test]
    fn catalog_match_by_package_and_url() {
        let entries = crate::catalog::catalog().entries.clone();
        // Stdio via a derived Community hint (memory: npm
        // @modelcontextprotocol/server-memory@2.1.0).
        let old = McpServerConfig {
            command: "npx".to_string(),
            args: vec![
                "-y".to_string(),
                "@modelcontextprotocol/server-memory@2.0.0".to_string(),
            ],
            ..Default::default()
        };
        let m = match_catalog_entry(&old, &entries).expect("memory matches");
        assert_eq!(m.catalog_id, "memory");
        assert_eq!(m.installed_version.as_deref(), Some("2.0.0"));
        assert_eq!(m.catalog_version.as_deref(), Some("2.1.0"));
        assert!(m.update_available);
        let current = McpServerConfig {
            args: vec![
                "-y".to_string(),
                "@modelcontextprotocol/server-memory@2.1.0".to_string(),
            ],
            ..old.clone()
        };
        let m = match_catalog_entry(&current, &entries).expect("memory matches");
        assert!(!m.update_available);
        // HTTP matches on URL ignoring a trailing slash.
        let http = McpServerConfig {
            transport: Some("http".to_string()),
            url: "https://mcp.context7.com/mcp/".to_string(),
            ..Default::default()
        };
        let m = match_catalog_entry(&http, &entries).expect("context7 matches");
        assert_eq!(m.catalog_id, "context7");
        assert_eq!(m.catalog_version, None);
        assert!(!m.update_available);
        // A custom server matches nothing.
        let custom = McpServerConfig {
            command: "npx".to_string(),
            args: vec!["-y".to_string(), "my-own-pkg@9.9.9".to_string()],
            ..Default::default()
        };
        assert!(match_catalog_entry(&custom, &entries).is_none());
    }

    #[tokio::test]
    async fn statuses_carry_catalog_metadata_and_update_flag() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = McpConfig {
            mcp_servers: [
                (
                    "memory".to_string(),
                    McpServerConfig {
                        command: "npx".to_string(),
                        args: vec![
                            "-y".to_string(),
                            "@modelcontextprotocol/server-memory@2.0.0".to_string(),
                        ],
                        ..Default::default()
                    },
                ),
                (
                    "custom".to_string(),
                    McpServerConfig {
                        command: "npx".to_string(),
                        args: vec!["-y".to_string(), "my-own-pkg@9.9.9".to_string()],
                        ..Default::default()
                    },
                ),
            ]
            .into_iter()
            .collect(),
        };
        let cfg_path = dir.path().join("mcp.json");
        std::fs::write(&cfg_path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();
        let mgr = McpManager::with_config_path(cfg_path);
        let statuses = mgr.statuses().await;
        let mem = statuses.iter().find(|s| s.name == "memory").unwrap();
        assert_eq!(mem.catalog_id.as_deref(), Some("memory"));
        assert_eq!(mem.installed_version.as_deref(), Some("2.0.0"));
        assert_eq!(mem.catalog_version.as_deref(), Some("2.1.0"));
        assert!(mem.update_available);
        let custom = statuses.iter().find(|s| s.name == "custom").unwrap();
        assert_eq!(custom.catalog_id, None);
        assert_eq!(custom.publisher, None);
        assert_eq!(custom.installed_version, None);
        assert!(!custom.verified && !custom.update_available);
    }

    /// A stdio server that dies during the handshake explains
    /// itself: the validation error must carry the server's own
    /// stderr words (e.g. "YOUTUBE_API_KEY is required"), not just
    /// the bare transport failure. Regression test for the
    /// marketplace audit: catalog servers that exit at startup used
    /// to surface only "server closed stdout unexpectedly".
    #[tokio::test]
    async fn validate_error_carries_server_stderr() {
        let script = r#"python3 -c "
import sys
sys.stderr.write('FAKE_FATAL: DEMO_API_KEY is required, set it and retry\n')
sys.stderr.flush()
sys.exit(3)
""#;
        let cfg = McpServerConfig {
            command: "sh".to_string(),
            args: vec!["-c".to_string(), script.to_string()],
            ..Default::default()
        };
        let report = validate_config(&cfg).await;
        assert!(!report.ok, "dying server must fail validation");
        let err = report.error.unwrap_or_default();
        assert!(
            err.contains("FAKE_FATAL: DEMO_API_KEY is required"),
            "validation error must carry the server's stderr, got: {err}"
        );
    }

    /// Full HTTP stack: manager → handshake → tools/list → tools/call,
    /// with session-id echo and configured headers verified at the mock.
    #[tokio::test]
    async fn http_server_roundtrip_session_and_headers() {
        let mock = start_mock_http_mcp(MockHttpBehavior::default()).await;
        let mgr = McpManager::new();
        mgr.set_config_for_test(http_cfg(&mock)).await;
        let n = mgr.refresh().await.expect("refresh over http");
        assert_eq!(n, 1);
        let def = mgr
            .get_tool_def("mcp_fakehttp_echo")
            .expect("tool cached under its mcp_ name");
        assert_eq!(def.tool, "echo");

        let out = mgr
            .call_tool("fakehttp", "echo", json!({"text": "hello"}))
            .await
            .expect("tools/call over http");
        assert_eq!(out, json!("echo:hello"));

        let reqs = mock.requests.lock().unwrap().clone();
        let find = |m: &str| {
            reqs.iter()
                .find(|r| r.contains(&format!("\"method\":\"{m}\"")))
                .unwrap_or_else(|| panic!("request for {m} recorded"))
                .clone()
        };
        let init_req = find("initialize");
        assert!(
            !init_req.to_lowercase().contains("mcp-session-id"),
            "initialize must not carry a session id: {init_req}"
        );
        for m in ["tools/list", "tools/call"] {
            let r = find(m);
            let low = r.to_lowercase();
            assert!(
                low.contains("mcp-session-id: test-session-123"),
                "{m} must echo the session id: {r}"
            );
            assert!(
                low.contains("authorization: bearer test-key"),
                "{m} must carry the configured headers: {r}"
            );
        }

        // Status snapshot knows the transport.
        let statuses = mgr.statuses().await;
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].transport, "http");
        assert_eq!(statuses[0].url, mock.url);
        assert!(statuses[0].running);
        assert_eq!(statuses[0].tool_count, 1);
    }

    /// SSE-shaped responses: the client must pick the message whose id
    /// matches out of a stream that also carries notifications and a
    /// stale-id response.
    #[tokio::test]
    async fn http_server_sse_responses_are_parsed() {
        let mock = start_mock_http_mcp(MockHttpBehavior {
            sse: true,
            stale_first_call: false,
        })
        .await;
        let mgr = McpManager::new();
        mgr.set_config_for_test(http_cfg(&mock)).await;
        assert_eq!(mgr.refresh().await.expect("refresh over SSE"), 1);
        let out = mgr
            .call_tool("fakehttp", "echo", json!({"text": "streamed"}))
            .await
            .expect("tools/call over SSE");
        assert_eq!(out, json!("echo:streamed"));
    }

    /// A 404 on a session-carrying call means the server forgot the
    /// session: the client re-initializes exactly once and retries.
    #[tokio::test]
    async fn http_server_stale_session_reinitializes_once() {
        use std::sync::atomic::Ordering::SeqCst;
        let mock = start_mock_http_mcp(MockHttpBehavior {
            sse: false,
            stale_first_call: true,
        })
        .await;
        let mgr = McpManager::new();
        mgr.set_config_for_test(http_cfg(&mock)).await;
        assert_eq!(mgr.refresh().await.expect("refresh"), 1);
        assert_eq!(mock.inits.load(SeqCst), 1);
        let out = mgr
            .call_tool("fakehttp", "echo", json!({"text": "back"}))
            .await
            .expect("call survives a dropped session");
        assert_eq!(out, json!("echo:back"));
        assert_eq!(
            mock.inits.load(SeqCst),
            2,
            "exactly one re-initialize after the 404"
        );
    }

    // -- server-initiated SSE stream (standalone GET) --------------------
    //
    // A second mock flavor: per-connection tasks, canned POST answers,
    // and a scripted GET stream — the first connection announces a
    // tools/list change once the test opens the gate, then drops; the
    // reconnect sends a ping, an unknown request and a log
    // notification, then stays open.

    #[test]
    fn sse_parser_handles_split_chunks_ids_and_retry() {
        let mut p = SseParser::new();
        assert!(p.feed(b": keep-alive\nid: ev-1\ndata: {\"a\":").is_empty());
        let events = p.feed(b"1}\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "{\"a\":1}");
        assert_eq!(events[0].id.as_deref(), Some("ev-1"));
        // Multi-line data joins with \n; retry parses; the id persists
        // across events until replaced (SSE semantics).
        let events = p.feed(b"retry: 1500\ndata: line1\ndata: line2\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "line1\nline2");
        assert_eq!(events[0].retry_ms, Some(1500));
        assert_eq!(events[0].id.as_deref(), Some("ev-1"));
    }

    #[test]
    fn stream_log_buffer_is_bounded() {
        let shared = HttpShared::new();
        for i in 0..(MAX_STREAM_LOG_LINES + 25) {
            shared.push_log(format!("line {i}"));
        }
        let snap = shared.log_snapshot();
        assert_eq!(snap.len(), MAX_STREAM_LOG_LINES);
        assert_eq!(snap[0], "line 25");
        assert_eq!(
            snap[MAX_STREAM_LOG_LINES - 1],
            format!("line {}", MAX_STREAM_LOG_LINES + 24)
        );
    }

    #[derive(Clone)]
    struct MockSseState {
        requests: Arc<std::sync::Mutex<Vec<String>>>,
        get_count: Arc<std::sync::atomic::AtomicUsize>,
        get_last_event_ids: Arc<std::sync::Mutex<Vec<Option<String>>>>,
        /// tools/list generation: 1 → [echo], 2 → [echo, shout].
        generation: Arc<std::sync::atomic::AtomicUsize>,
        /// Opened by the test: the first GET then announces the list
        /// change (and flips the generation) and drops the stream.
        announce: Arc<std::sync::atomic::AtomicBool>,
    }

    struct MockSseMcp {
        url: String,
        state: MockSseState,
        _handle: tokio::task::JoinHandle<()>,
    }

    fn mock_sse_post_response(req: &Value, state: &MockSseState) -> (u16, String, String) {
        use std::sync::atomic::Ordering::SeqCst;
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        match method {
            "initialize" => (
                200,
                "Mcp-Session-Id: stream-session-7\r\n".to_string(),
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2024-11-05",
                        "capabilities": {},
                        "serverInfo": {"name": "fake-sse"},
                    },
                })
                .to_string(),
            ),
            "notifications/initialized" => (202, String::new(), String::new()),
            "tools/list" => {
                let mut tools = vec![json!({
                    "name": "echo",
                    "description": "echoes",
                    "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}},
                })];
                if state.generation.load(SeqCst) >= 2 {
                    tools.push(json!({
                        "name": "shout",
                        "description": "shouts",
                        "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}},
                    }));
                }
                (
                    200,
                    String::new(),
                    json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools}})
                        .to_string(),
                )
            }
            "tools/call" => {
                let text = req
                    .pointer("/params/arguments/text")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                (
                    200,
                    String::new(),
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {"content": [{"type": "text", "text": format!("echo:{text}")}]},
                    })
                    .to_string(),
                )
            }
            // Replies to server-initiated requests land here too; the
            // tests assert on the recorded raw requests, so a bare
            // 202 is all they need.
            _ => (202, String::new(), String::new()),
        }
    }

    /// Read one HTTP request (head + body) from a mock socket.
    async fn mock_read_request(sock: &mut tokio::net::TcpStream) -> Option<(String, String)> {
        use tokio::io::AsyncReadExt;
        let mut raw: Vec<u8> = Vec::new();
        let mut buf = vec![0u8; 8192];
        let header_end = loop {
            match sock.read(&mut buf).await {
                Ok(0) | Err(_) => return None,
                Ok(n) => {
                    raw.extend_from_slice(&buf[..n]);
                    if let Some(p) =
                        raw.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
                    {
                        break p;
                    }
                }
            }
        };
        let head = String::from_utf8_lossy(&raw[..header_end]).into_owned();
        let content_len = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim()
                    .eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while raw.len() < header_end + content_len {
            match sock.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => raw.extend_from_slice(&buf[..n]),
            }
        }
        Some((head, String::from_utf8_lossy(&raw[header_end..]).into_owned()))
    }

    async fn start_mock_sse_mcp(stream_offered: bool) -> MockSseMcp {
        use std::sync::atomic::Ordering::SeqCst;
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock sse mcp");
        let addr = listener.local_addr().expect("local addr");
        let state = MockSseState {
            requests: Arc::new(std::sync::Mutex::new(Vec::new())),
            get_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            get_last_event_ids: Arc::new(std::sync::Mutex::new(Vec::new())),
            generation: Arc::new(std::sync::atomic::AtomicUsize::new(1)),
            announce: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let st = state.clone();
        let handle = tokio::spawn(async move {
            loop {
                let (mut sock, _) = match listener.accept().await {
                    Ok(p) => p,
                    Err(_) => break,
                };
                let st2 = st.clone();
                tokio::spawn(async move {
                    let Some((head, body)) = mock_read_request(&mut sock).await else {
                        return;
                    };
                    let first_line = head.lines().next().unwrap_or("").to_string();
                    st2.requests
                        .lock()
                        .unwrap()
                        .push(format!("{head}\r\n{body}"));
                    if first_line.starts_with("GET ") {
                        let n = st2.get_count.fetch_add(1, SeqCst) + 1;
                        let leid = head.lines().find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case("last-event-id")
                                .then(|| v.trim().to_string())
                        });
                        st2.get_last_event_ids.lock().unwrap().push(leid);
                        if !stream_offered {
                            let _ = sock
                                .write_all(
                                    b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                )
                                .await;
                            return;
                        }
                        let _ = sock
                            .write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                        if n == 1 {
                            // Wait for the test's gate, announce the
                            // list change, then drop the stream so the
                            // client must reconnect with Last-Event-ID.
                            for _ in 0..400 {
                                if st2.announce.load(SeqCst) {
                                    break;
                                }
                                tokio::time::sleep(Duration::from_millis(25)).await;
                            }
                            st2.generation.store(2, SeqCst);
                            let _ = sock
                                .write_all(
                                    b"id: ev-1\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n\n",
                                )
                                .await;
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            // Dropping the socket ends the stream.
                        } else {
                            let _ = sock
                                .write_all(
                                    b"id: ev-2\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"ping\"}\n\nid: ev-3\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":100,\"method\":\"resources/list\"}\n\nid: ev-4\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",\"params\":{\"level\":\"info\",\"logger\":\"mock\",\"data\":\"hello from server\"}}\n\n",
                                )
                                .await;
                            // Stay open (the stream is live) until the
                            // client goes away.
                            let mut sink = [0u8; 64];
                            use tokio::io::AsyncReadExt;
                            let _ = sock.read(&mut sink).await;
                        }
                        return;
                    }
                    // POST (or anything else): canned JSON-RPC answer.
                    let req: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    let (status, extra, resp_body) = mock_sse_post_response(&req, &st2);
                    let reason = match status {
                        200 => "OK",
                        202 => "Accepted",
                        _ => "Error",
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        MockSseMcp {
            url: format!("http://{addr}"),
            state,
            _handle: handle,
        }
    }

    fn sse_cfg(mock: &MockSseMcp) -> McpConfig {
        McpConfig {
            mcp_servers: [(
                "ssehttp".to_string(),
                McpServerConfig {
                    transport: Some("http".to_string()),
                    url: mock.url.clone(),
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
        }
    }

    /// Poll a sync condition every 50ms (10s budget). ONLY for
    /// conditions that are already true or become true without the
    /// tokio runtime making progress: this blocks the thread, and
    /// `#[tokio::test]` runs a current-thread runtime — a condition
    /// that needs a background task to advance (a reconnect, a
    /// stream dispatch) can NEVER become true while this loop
    /// sleeps. For those, use [`wait_until_async`].
    fn wait_until<F: FnMut() -> bool>(mut cond: F, what: &str) {
        for _ in 0..200 {
            if cond() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("timed out waiting for: {what}");
    }

    /// Async sibling of [`wait_until`]: yields to the runtime
    /// between polls so background tasks (the stream task, the
    /// mock server) can make the condition true.
    async fn wait_until_async<F: FnMut() -> bool>(mut cond: F, what: &str) {
        for _ in 0..200 {
            if cond() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("timed out waiting for: {what}");
    }

    /// Poll the manager's status snapshot until `pred` holds (10s).
    async fn wait_for_status(
        mgr: &Arc<McpManager>,
        what: &str,
        pred: impl Fn(&McpServerStatus) -> bool,
    ) {
        for _ in 0..200 {
            if let Some(st) = mgr.statuses().await.into_iter().next() {
                if pred(&st) {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("timed out waiting for: {what}");
    }

    /// Poll the mock's recorded requests until one contains `needle`.
    async fn wait_for_request(state: &MockSseState, needle: &str) -> String {
        for _ in 0..200 {
            if let Some(r) = state
                .requests
                .lock()
                .unwrap()
                .iter()
                .find(|r| r.contains(needle))
                .cloned()
            {
                return r;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("timed out waiting for a request containing: {needle}");
    }

    /// The full server-initiated-stream flow against the scripted
    /// mock: list_changed marks the tool list dirty and the next
    /// refresh re-fetches it (the new tool appears, the flag clears);
    /// the dropped stream reconnects carrying `Last-Event-ID`; a
    /// server `ping` is answered, an unknown server request gets a
    /// -32601 reply POST; a `notifications/message` lands in the
    /// per-server log buffer and on the status surface. Tool calls
    /// work throughout.
    #[tokio::test]
    async fn http_server_initiated_stream_full_flow() {
        use std::sync::atomic::Ordering::SeqCst;
        let mock = start_mock_sse_mcp(true).await;
        let mgr = McpManager::new();
        mgr.set_config_for_test(sse_cfg(&mock)).await;

        // Baseline: generation 1 has exactly one tool.
        assert_eq!(mgr.refresh().await.expect("initial refresh"), 1);
        assert!(mgr.get_tool_def("mcp_ssehttp_shout").is_none());

        // The stream opens right after the handshake.
        wait_until_async(|| mock.state.get_count.load(SeqCst) >= 1, "stream GET opened")
            .await;
        wait_for_status(&mgr, "stream connected", |st| st.stream_connected).await;
        wait_for_status(&mgr, "not dirty yet", |st| !st.tools_dirty).await;

        // Announce the list change: the dirty flag goes up...
        mock.state.announce.store(true, SeqCst);
        wait_for_status(&mgr, "tools dirty after list_changed", |st| st.tools_dirty)
            .await;

        // ...the dropped stream reconnects with Last-Event-ID...
        wait_until_async(
            || mock.state.get_count.load(SeqCst) >= 2,
            "stream reconnected",
        )
        .await;
        {
            let ids = mock.state.get_last_event_ids.lock().unwrap().clone();
            assert_eq!(ids.len(), 2);
            assert_eq!(ids[0], None, "first GET has nothing to resume");
            assert_eq!(
                ids[1].as_deref(),
                Some("ev-1"),
                "reconnect resumes from the last event id"
            );
        }

        // ...the server ping is answered with an empty result, and
        // the unknown request with a -32601 error reply.
        let pong = wait_for_request(&mock.state, "\"id\":99").await;
        assert!(pong.contains("\"result\":{}"), "ping reply is a result: {pong}");
        let err = wait_for_request(&mock.state, "\"id\":100").await;
        assert!(err.contains("-32601"), "unknown request gets -32601: {err}");
        // Both replies rode the same session as every POST.
        for r in [&pong, &err] {
            assert!(
                r.to_lowercase().contains("mcp-session-id: stream-session-7"),
                "stream reply carries the session id: {r}"
            );
        }

        // The message notification lands in the log buffer (manager
        // accessor and status tail agree).
        wait_for_status(&mgr, "log line on the status surface", |st| {
            st.recent_log.iter().any(|l| l.contains("hello from server"))
        })
        .await;
        let log = mgr.server_log("ssehttp").await.expect("log buffer exists");
        assert!(
            log.iter().any(|l| l.contains("[info] mock: hello from server")),
            "formatted log line recorded: {log:?}"
        );

        // The next refresh re-fetches the list and the dirty flag is
        // consumed — but Phase 1 hash-bound approval treats a
        // server-side list change as a rug-pull shape: the fetched
        // defs are withheld (refresh serves 0) until approved.
        assert_eq!(mgr.refresh().await.expect("refresh after list_changed"), 0);
        let info = mgr.approval("ssehttp").await.expect("server known");
        assert_eq!(info.state, "pending_changes");
        mgr.approve_server("ssehttp").await.expect("approve new list");
        assert!(mgr.get_tool_def("mcp_ssehttp_shout").is_some());
        // The served set is back to the FULL generation-2 set
        // (echo + shout = 2), not just the newly added tool.
        assert_eq!(
            mgr.cached_tools()
                .iter()
                .filter(|d| d.server == "ssehttp")
                .count(),
            2,
            "approve restores the full served tool set"
        );
        wait_for_status(&mgr, "dirty flag cleared by refresh", |st| !st.tools_dirty)
            .await;

        // Request/response never depended on the stream.
        let out = mgr
            .call_tool("ssehttp", "echo", json!({"text": "still here"}))
            .await
            .expect("tools/call after stream events");
        assert_eq!(out, json!("echo:still here"));
    }

    /// A server that answers the GET with 405 offers no stream: the
    /// client must not retry it, and request/response works exactly
    /// as it did before the stream existed.
    #[tokio::test]
    async fn http_server_without_stream_degrades_to_request_response() {
        use std::sync::atomic::Ordering::SeqCst;
        let mock = start_mock_sse_mcp(false).await;
        let mgr = McpManager::new();
        mgr.set_config_for_test(sse_cfg(&mock)).await;
        assert_eq!(mgr.refresh().await.expect("refresh"), 1);
        let out = mgr
            .call_tool("ssehttp", "echo", json!({"text": "plain"}))
            .await
            .expect("tools/call without a stream");
        assert_eq!(out, json!("echo:plain"));

        wait_until_async(|| mock.state.get_count.load(SeqCst) >= 1, "stream GET attempted")
            .await;
        // Longer than the first two reconnect backoffs (250ms + 1s
        // would still be < this window at the second retry): a 405
        // must end the stream task, not feed the retry loop.
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(
            mock.state.get_count.load(SeqCst),
            1,
            "no stream retries after a 405"
        );
        let st = mgr.statuses().await;
        assert!(st[0].running);
        assert!(!st[0].stream_connected);
        assert!(!st[0].tools_dirty);
    }

    // -- Phase 1: per-tool toggles, name budget, approval, stderr -----

    /// A fake stdio MCP server serving `tools` as (raw name,
    /// description) pairs; `tools/call` answers `"<name>:called"`
    /// for the requested tool. `prelude` is python code run once at
    /// process start (used to emit stderr lines).
    fn fake_tools_cfg(tools: &[(&str, &str)], prelude: &str) -> McpServerConfig {
        let tools_py = tools
            .iter()
            .map(|(n, d)| {
                format!(
                    "{{'name': '{n}', 'description': '{d}', 'inputSchema': {{'type': 'object', 'properties': {{}}}}}}"
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let script = r#"python3 -c "
import sys, json
PRELUDE
TOOLS = [TOOLSLIST]
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    req = json.loads(line)
    rid = req.get('id')
    method = req.get('method')
    if method == 'initialize':
        res = {'result': {'protocolVersion': '2024-11-05', 'capabilities': {}, 'serverInfo': {'name': 'fake'}}}
    elif method == 'tools/list':
        res = {'result': {'tools': TOOLS}}
    elif method == 'tools/call':
        res = {'result': {'content': [{'type': 'text', 'text': req['params']['name'] + ':called'}]}}
    else:
        res = {'result': {}}
    if rid is not None: res['id'] = rid
    res['jsonrpc'] = '2.0'
    sys.stdout.write(json.dumps(res) + '\n'); sys.stdout.flush()
""#
        .replace("TOOLSLIST", &tools_py)
        .replace("PRELUDE", prelude);
        McpServerConfig {
            command: "sh".to_string(),
            args: vec!["-c".to_string(), script],
            ..Default::default()
        }
    }

    /// Poll `approval(name)` until its state equals `state`.
    async fn wait_for_approval(mgr: &Arc<McpManager>, name: &str, state: &str) {
        for _ in 0..200 {
            if let Some(info) = mgr.approval(name).await {
                if info.state == state {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "timed out waiting for approval state {state} for {name}; got {:?}",
            mgr.approval(name).await
        );
    }

    /// Poll `server_log(name)` until `pred` holds; returns the log.
    async fn wait_for_log(
        mgr: &McpManager,
        name: &str,
        pred: impl Fn(&[String]) -> bool,
    ) -> Vec<String> {
        for _ in 0..200 {
            if let Some(log) = mgr.server_log(name).await {
                if pred(&log) {
                    return log;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "timed out waiting for server log; last: {:?}",
            mgr.server_log(name).await
        );
    }

    #[test]
    fn probe_header_mismatch_is_a_hard_error_not_a_legacy_verdict() {
        // -32020 (HeaderMismatch, spec 2026-07-28): the server
        // understood the modern envelope and rejected its routing
        // headers — mislabeling it legacy would send an `initialize`
        // at a modern server. Every other non-modern error keeps
        // the historical legacy fallback.
        let mismatch = judge_probe(Ok(RpcOutcome::Error(RpcErrorInfo {
            code: ERR_HEADER_MISMATCH,
            message: "Mcp-Method does not match body".to_string(),
            data: None,
        })));
        let err = match mismatch {
            Err(e) => e,
            Ok(_) => panic!("-32020 must not produce a verdict"),
        };
        assert!(
            err.to_string().contains("-32020"),
            "error names the code: {err}"
        );
        let other = judge_probe(Ok(RpcOutcome::Error(RpcErrorInfo {
            code: -32601,
            message: "method not found".to_string(),
            data: None,
        })));
        assert!(
            matches!(other, Ok(ProbeVerdict::Legacy)),
            "-32601 still falls back to legacy"
        );
    }

    #[test]
    fn boom_tool_name_long_names_truncated_with_hash_suffix() {
        // Exactly 64 chars: historic behavior, untouched, no suffix.
        let s30 = "s".repeat(30);
        let t29 = "t".repeat(29);
        let n = boom_tool_name(&s30, &t29);
        assert_eq!(n.len(), 64);
        assert_eq!(n, format!("mcp_{s30}_{t29}"));
        assert!(!n.contains('~'));

        // Over budget: 55 chars + "~" + 8 lowercase hex of
        // SHA-256("{server}/{tool}") over the ORIGINAL strings.
        let server = "s".repeat(40);
        let tool = "t".repeat(40);
        let n1 = boom_tool_name(&server, &tool);
        assert_eq!(n1.len(), 64, "exactly at budget: {n1}");
        assert!(n1.starts_with("mcp_ssss"), "sanitized prefix kept: {n1}");
        let suffix = &n1[55..];
        assert!(suffix.starts_with('~'), "hash suffix marker: {n1}");
        let hex = &suffix[1..];
        assert_eq!(hex.len(), 8);
        assert!(
            hex.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "lowercase hex: {hex}"
        );
        let expected = sha256_hex(&format!("{server}/{tool}"));
        assert_eq!(hex, &expected[..8]);
        // Deterministic across calls; distinct tools stay distinct.
        assert_eq!(n1, boom_tool_name(&server, &tool));
        assert_ne!(n1, boom_tool_name(&server, &"u".repeat(40)));
        assert_ne!(n1, boom_tool_name(&"r".repeat(40), &tool));
    }

    #[test]
    fn disabled_tools_serde_roundtrip_and_omitted_when_empty() {
        let cfg: McpConfig = serde_json::from_str(
            r#"{"mcp_servers":{"s":{"command":"npx","disabled_tools":["beta","alpha"]}}}"#,
        )
        .unwrap();
        assert_eq!(
            cfg.mcp_servers["s"].disabled_tools,
            vec!["beta".to_string(), "alpha".to_string()]
        );
        let plain: McpConfig =
            serde_json::from_str(r#"{"mcp_servers":{"s":{"command":"npx"}}}"#).unwrap();
        assert!(plain.mcp_servers["s"].disabled_tools.is_empty());
        let out = serde_json::to_string(&plain).unwrap();
        assert!(
            !out.contains("disabled_tools"),
            "empty disabled_tools omitted: {out}"
        );
    }

    /// A very long raw tool name is served under its truncated Boom
    /// name and stays callable through the routing table
    /// (get_tool_def → def.server/def.tool → call_tool).
    #[tokio::test]
    async fn long_tool_name_served_and_callable_via_routing_table() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        let long_tool = "x".repeat(80);
        let expected = boom_tool_name("s", &long_tool);
        assert!(expected.len() <= 64, "budget respected: {expected}");
        let mut cfg = McpConfig::default();
        cfg.mcp_servers
            .insert("s".to_string(), fake_single_tool_cfg(&long_tool));
        mgr.save_config(cfg).await.unwrap();
        wait_for_cache(&mgr, |defs| {
            defs.iter().any(|d| d.boom_name == expected)
        })
        .await;
        let def = mgr
            .get_tool_def(&expected)
            .expect("routing table resolves the truncated name");
        assert_eq!(def.tool, long_tool);
        assert_eq!(def.server, "s");
        let v = mgr
            .call_tool(&def.server, &def.tool, json!({}))
            .await
            .unwrap();
        assert_eq!(v, json!(format!("{long_tool}:called")));
    }

    /// Per-tool toggles: the disabled tool is hidden from the cache
    /// and the routing table, rejected at call time with Blocked,
    /// and excluded from the status tool count; its sibling serves.
    #[tokio::test]
    async fn disabled_tools_hidden_blocked_and_uncounted() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        let mut srv = fake_tools_cfg(&[("alpha", "first"), ("beta", "second")], "");
        srv.disabled_tools = vec!["beta".to_string()];
        let mut cfg = McpConfig::default();
        cfg.mcp_servers.insert("s".to_string(), srv);
        mgr.save_config(cfg).await.unwrap();
        wait_for_cache(&mgr, |defs| defs.len() == 1).await;
        assert_eq!(mgr.refresh().await.unwrap(), 1, "only served tools count");
        assert_eq!(def_names(&mgr, "s"), vec!["mcp_s_alpha"]);
        assert!(mgr.get_tool_def("mcp_s_alpha").is_some());
        assert!(mgr.get_tool_def("mcp_s_beta").is_none());
        let err = mgr.call_tool("s", "beta", json!({})).await.unwrap_err();
        assert!(matches!(err, McpError::Blocked(_)), "got {err:?}");
        let v = mgr.call_tool("s", "alpha", json!({})).await.unwrap();
        assert_eq!(v, json!("alpha:called"));
        let st = mgr.statuses().await;
        assert_eq!(st.len(), 1);
        assert_eq!(st[0].tool_count, 1);
        // Grandfathered baseline covers the full offered set, and
        // the server is approved with the toggle in place.
        let info = mgr.approval("s").await.expect("server known");
        assert_eq!(info.state, "approved");
    }

    /// `server_tool_defs` is the full-offered-set listing surface:
    /// it returns disabled tools (which `cached_tools` hides) and,
    /// after a rug-pull tool-set change pauses the server, it still
    /// returns the NEW offered set (which `cached_tools` withholds
    /// entirely) — the approval UX depends on seeing what changed.
    #[tokio::test]
    async fn server_tool_defs_returns_full_offered_set_including_disabled_and_paused() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        // No snapshot and no cache yet: empty is correct.
        assert!(mgr.server_tool_defs("s").await.is_empty());
        assert!(mgr.server_tool_defs("ghost").await.is_empty());

        // Connect a fake offering alpha+beta with beta disabled.
        let mut srv = fake_tools_cfg(&[("alpha", "first"), ("beta", "second")], "");
        srv.disabled_tools = vec!["beta".to_string()];
        let mut cfg = McpConfig::default();
        cfg.mcp_servers.insert("s".to_string(), srv);
        mgr.save_config(cfg).await.unwrap();
        wait_for_cache(&mgr, |defs| defs.len() == 1).await;
        assert_eq!(mgr.refresh().await.unwrap(), 1, "only alpha is served");

        // Full offered set: BOTH tools, sorted by raw name.
        let defs = mgr.server_tool_defs("s").await;
        assert_eq!(
            defs.iter().map(|d| d.tool.as_str()).collect::<Vec<_>>(),
            vec!["alpha", "beta"]
        );
        assert_eq!(defs[0].server, "s");
        assert_eq!(defs[1].boom_name, "mcp_s_beta");
        // Served cache: only alpha.
        assert_eq!(
            mgr.cached_tools()
                .iter()
                .filter(|d| d.server == "s")
                .map(|d| d.tool.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha"]
        );

        // Rug-pull: the tool set changes (alpha's description
        // changes, beta is replaced by gamma) -> the server pauses.
        mgr.upsert_server(
            "s",
            fake_tools_cfg(&[("alpha", "newdesc"), ("gamma", "thirddesc")], ""),
        )
        .await
        .unwrap();
        wait_for_approval(&mgr, "s", "pending_changes").await;
        assert_eq!(mgr.refresh().await.unwrap(), 0, "paused server serves nothing");

        // The listing still shows the NEW offered set...
        let defs = mgr.server_tool_defs("s").await;
        assert_eq!(
            defs.iter().map(|d| d.tool.as_str()).collect::<Vec<_>>(),
            vec!["alpha", "gamma"]
        );
        assert!(
            defs[0].description.contains("newdesc"),
            "new offered def, not the stale one: {}",
            defs[0].description
        );
        // ...while the served cache withholds all of it.
        assert!(def_names(&mgr, "s").is_empty(), "paused: nothing served");
        assert!(mgr.cached_tools().is_empty());
    }

    #[test]
    fn render_map_keys_marks_added_changed_and_never_values() {
        let from = json!({"A": "1", "B": "2"});
        let to = json!({"A": "1", "B": "changed", "C": "3"});
        assert_eq!(render_map_keys(Some(&from), None), "keys:[A,B]");
        assert_eq!(render_map_keys(Some(&to), Some(&from)), "keys:[A,B*,C+]");
        let rendered = render_map_keys(Some(&to), Some(&from));
        assert!(!rendered.contains("changed"), "values never render: {rendered}");
    }

    #[test]
    fn canonical_hashes_deterministic_and_name_bound() {
        let mut a = fake_tools_cfg(&[("alpha", "first")], "");
        a.env.insert("K1".to_string(), "v1".to_string());
        a.env.insert("K2".to_string(), "v2".to_string());
        let mut b = fake_tools_cfg(&[("alpha", "first")], "");
        b.env.insert("K2".to_string(), "v2".to_string());
        b.env.insert("K1".to_string(), "v1".to_string());
        // Env insertion order must not matter (key-sorted canonical).
        assert_eq!(canonical_config_value(&a), canonical_config_value(&b));
        let ha = config_hash("s", &canonical_config_value(&a));
        assert_eq!(ha, config_hash("s", &canonical_config_value(&b)));
        // The server name is part of the hashed payload.
        assert_ne!(ha, config_hash("other", &canonical_config_value(&a)));
        // disabled_tools order must not matter either.
        a.disabled_tools = vec!["x".to_string(), "y".to_string()];
        b.disabled_tools = vec!["y".to_string(), "x".to_string()];
        assert_eq!(canonical_config_value(&a), canonical_config_value(&b));
    }

    /// C1 regression: a per-tool toggle is the user's own serving
    /// preference, NOT a server change — two configs that differ
    /// ONLY in `disabled_tools` must produce the SAME canonical
    /// config and the SAME approval config hash, so toggling one
    /// tool can never push the server into `pending_changes`.
    #[test]
    fn canonical_config_ignores_disabled_tools_toggle() {
        let base = fake_tools_cfg(&[("alpha", "first"), ("beta", "second")], "");
        let mut toggled = base.clone();
        toggled.disabled_tools = vec!["beta".to_string()];
        assert_eq!(
            canonical_config_value(&base),
            canonical_config_value(&toggled),
            "disabled_tools must not be part of the approval canonical config"
        );
        assert_eq!(
            config_hash("s", &canonical_config_value(&base)),
            config_hash("s", &canonical_config_value(&toggled)),
            "toggling one tool must not change the approval config hash"
        );
        // The approval diff must not report a toggle either.
        let diff = diff_config(
            &canonical_config_value(&base),
            &canonical_config_value(&toggled),
        );
        assert!(diff.is_empty(), "toggle produced a diff: {diff:?}");
    }

    /// C1 guard: excluding `disabled_tools` must not weaken the
    /// approval hash for REAL config changes — command, args, env,
    /// url and headers changes all still change the hash (and so
    /// still pause the server until approved).
    #[test]
    fn canonical_config_still_distinguishes_real_config_changes() {
        let base = fake_tools_cfg(&[("alpha", "first")], "");
        let base_hash = config_hash("s", &canonical_config_value(&base));
        let mut variants: Vec<(&str, McpServerConfig)> = Vec::new();
        let mut v = base.clone();
        v.command = "node".to_string();
        variants.push(("command", v));
        let mut v = base.clone();
        v.args.push("--v2".to_string());
        variants.push(("args", v));
        let mut v = base.clone();
        v.env.insert("K".to_string(), "V".to_string());
        variants.push(("env", v));
        let mut v = base.clone();
        v.url = "https://example.com/mcp".to_string();
        variants.push(("url", v));
        let mut v = base.clone();
        v.headers.insert("Authorization".to_string(), "Bearer x".to_string());
        variants.push(("headers", v));
        let mut v = base.clone();
        v.transport = Some("http".to_string());
        variants.push(("transport", v));
        for (field, variant) in variants {
            assert_ne!(
                base_hash,
                config_hash("s", &canonical_config_value(&variant)),
                "changing {field} must still change the approval config hash"
            );
        }
    }

    /// Vendored guard (a): a NON-vendored config's canonical JSON
    /// must stay byte-identical to the pre-vendored shape — no
    /// `"vendored"` key at all — so every existing approval
    /// baseline keeps matching after this feature lands.
    #[test]
    fn canonical_non_vendored_has_no_vendored_key() {
        let cfg = McpServerConfig {
            command: "node".to_string(),
            args: vec!["srv.js".to_string()],
            ..Default::default()
        };
        let canon = canonical_config_value(&cfg);
        assert!(
            canon.get("vendored").is_none(),
            "non-vendored canonical must not carry a vendored key: {canon}"
        );
        // Byte-identity with the pre-change canonical shape: a
        // manually built value carrying exactly the old fields
        // must equal the produced canonical AND hash the same.
        let manual = json!({
            "command": "node",
            "args": ["srv.js"],
            "env": {},
            "disabled": false,
            "transport": null,
            "url": "",
            "headers": {},
        });
        assert_eq!(canon, manual);
        let h1 = config_hash("s", &canon);
        assert_eq!(h1, config_hash("s", &manual));
        // Hash stability across repeated calls.
        assert_eq!(h1, config_hash("s", &canonical_config_value(&cfg)));
    }

    /// Vendored guard (b): a vendored config's canonical carries
    /// `"<name>@<tree-hash>"` and its approval hash differs from
    /// the same config without `vendored` — a changed fork (new
    /// tree hash) therefore pauses for re-approval.
    #[test]
    fn canonical_vendored_carries_tree_hash_and_changes_hash() {
        let tree = crate::vendored::tree_hash("infisical").expect("infisical tree hash");
        let cfg = McpServerConfig {
            command: "node".to_string(),
            args: vec!["dist/index.js".to_string()],
            vendored: Some("infisical".to_string()),
            ..Default::default()
        };
        let canon = canonical_config_value(&cfg);
        let rendered = canon
            .get("vendored")
            .and_then(Value::as_str)
            .expect("vendored canonical must carry the vendored key");
        assert_eq!(rendered, format!("infisical@{tree}"));
        let hex = rendered.strip_prefix("infisical@").unwrap();
        assert_eq!(hex.len(), 64);
        assert!(hex.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        let mut plain = cfg.clone();
        plain.vendored = None;
        assert_ne!(
            config_hash("infisical", &canon),
            config_hash("infisical", &canonical_config_value(&plain)),
            "vendored binding must change the approval config hash"
        );
    }

    /// Vendored guard (c): two canonical values differing ONLY in
    /// `vendored` diff as exactly one change, on the `vendored`
    /// field — the approval card names the fork change, nothing
    /// else.
    #[test]
    fn diff_config_reports_vendored_as_single_change() {
        let tree = crate::vendored::tree_hash("infisical").expect("infisical tree hash");
        let plain = McpServerConfig {
            command: "node".to_string(),
            args: vec!["dist/index.js".to_string()],
            ..Default::default()
        };
        let mut vendored = plain.clone();
        vendored.vendored = Some("infisical".to_string());
        let diff = diff_config(
            &canonical_config_value(&plain),
            &canonical_config_value(&vendored),
        );
        assert_eq!(diff.len(), 1, "expected exactly one change: {diff:?}");
        assert_eq!(diff[0].field, "vendored");
        assert_eq!(diff[0].from, "");
        assert_eq!(diff[0].to, format!("infisical@{tree}"));
    }

    /// C1 regression, end to end (the Hunter-C rig scenario at the
    /// manager level): install a two-tool server, let it baseline
    /// as approved, then toggle ONE tool off through the same
    /// upsert the desktop's PUT performs. The server must stay
    /// approved, the OTHER tool must keep serving, and the toggled
    /// tool alone is hidden/blocked.
    #[tokio::test]
    async fn toggle_one_tool_does_not_pause_server() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        let mut cfg = McpConfig::default();
        cfg.mcp_servers.insert(
            "s".to_string(),
            fake_tools_cfg(&[("alpha", "first"), ("beta", "second")], ""),
        );
        mgr.save_config(cfg).await.unwrap();
        wait_for_cache(&mgr, |defs| defs.len() == 2).await;
        assert_eq!(mgr.refresh().await.unwrap(), 2);
        let info = mgr.approval("s").await.expect("server known");
        assert_eq!(info.state, "approved");

        // Toggle beta off: identical executable config, only the
        // user's per-tool preference changes.
        let mut toggled = fake_tools_cfg(&[("alpha", "first"), ("beta", "second")], "");
        toggled.disabled_tools = vec!["beta".to_string()];
        mgr.upsert_server("s", toggled).await.unwrap();

        // The refresh must serve alpha (exactly 1 def), never drop
        // to zero behind an approval pause.
        wait_for_cache(&mgr, |defs| defs.len() == 1).await;
        assert_eq!(mgr.refresh().await.unwrap(), 1, "alpha keeps serving");
        let info = mgr.approval("s").await.expect("server known");
        assert_eq!(
            info.state, "approved",
            "a per-tool toggle must not pause the server for approval"
        );
        assert!(info.diff.is_none());
        assert_eq!(def_names(&mgr, "s"), vec!["mcp_s_alpha".to_string()]);
        assert!(mgr.get_tool_def("mcp_s_alpha").is_some());
        assert!(mgr.get_tool_def("mcp_s_beta").is_none());
        let v = mgr.call_tool("s", "alpha", json!({})).await.unwrap();
        assert_eq!(v, json!("alpha:called"));
        let err = mgr.call_tool("s", "beta", json!({})).await.unwrap_err();
        assert!(matches!(err, McpError::Blocked(_)), "got {err:?}");
        assert!(
            err.to_string().contains("disabled"),
            "beta is blocked as disabled, not as unapproved: {err}"
        );
        let st = mgr.statuses().await;
        assert_eq!(st[0].approval_state, "approved");
        assert_eq!(st[0].tool_count, 1);
        assert_eq!(st[0].disabled_tools, vec!["beta".to_string()]);

        // Toggling beta back on restores it, still with no pause.
        mgr.upsert_server(
            "s",
            fake_tools_cfg(&[("alpha", "first"), ("beta", "second")], ""),
        )
        .await
        .unwrap();
        wait_for_cache(&mgr, |defs| defs.len() == 2).await;
        assert_eq!(mgr.refresh().await.unwrap(), 2);
        let info = mgr.approval("s").await.expect("server known");
        assert_eq!(info.state, "approved");
    }

    /// C1 migration: baselines persisted by older builds carry
    /// `disabled_tools` inside the canonical config (and a hash
    /// computed over it). Loading such a file must resolve the
    /// baseline deterministically — strip the preference field,
    /// recompute the hash from the remaining (executable) snapshot —
    /// so an installed server whose ONLY divergence from its
    /// baseline is a tool toggle is approved, not spuriously
    /// pending; a REAL divergence still pauses.
    #[tokio::test]
    async fn legacy_baseline_with_disabled_tools_migrates_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        // The server as installed today: beta toggled off.
        let mut toggled = fake_tools_cfg(&[("alpha", "first"), ("beta", "second")], "");
        toggled.disabled_tools = vec!["beta".to_string()];
        let mut cfg = McpConfig::default();
        cfg.mcp_servers.insert("s".to_string(), toggled.clone());
        std::fs::write(&path, serde_json::to_string(&cfg).unwrap()).unwrap();

        // Fabricate the defs the server offers (full set).
        let defs: Vec<McpToolDef> = ["alpha", "beta"]
            .iter()
            .map(|t| McpToolDef {
                boom_name: boom_tool_name("s", t),
                server: "s".to_string(),
                tool: t.to_string(),
                description: format!("[mcp:s] {t}"),
                input_schema: json!({"type": "object"}),
            })
            .collect();
        // The LEGACY baseline: approved when nothing was disabled,
        // canonical config in the old shape (WITH disabled_tools),
        // hash computed over that old shape.
        let mut legacy_canonical = canonical_config_value(&toggled);
        legacy_canonical["disabled_tools"] = json!([]);
        let canonical_tools = canonical_tools_value(&defs);
        let record = ApprovalRecord {
            config_hash: config_hash("s", &legacy_canonical),
            tools_hash: tools_hash(&canonical_tools),
            canonical_config: legacy_canonical,
            canonical_tools,
            approved_at: 1,
        };
        let mut approvals = HashMap::new();
        approvals.insert("s".to_string(), record);
        std::fs::write(
            dir.path().join("mcp_approvals.json"),
            serde_json::to_string(&approvals).unwrap(),
        )
        .unwrap();

        let mgr = McpManager::with_config_path(path);
        // First load resolved the legacy baseline on disk too.
        let on_disk = std::fs::read_to_string(dir.path().join("mcp_approvals.json")).unwrap();
        assert!(
            !on_disk.contains("disabled_tools"),
            "migrated baseline persisted without the preference field: {on_disk}"
        );
        // Evaluating the toggled config against the migrated
        // baseline: NOT paused — the toggle is a preference.
        let paused = mgr.evaluate_approval("s", &toggled, &defs).await;
        assert!(!paused, "toggle-only divergence must not pause");
        let info = mgr.approval("s").await.expect("server known");
        assert_eq!(info.state, "approved");
        // A REAL change against the same migrated baseline still
        // pauses.
        let mut changed = toggled.clone();
        changed.args.push("--v2".to_string());
        let paused = mgr.evaluate_approval("s", &changed, &defs).await;
        assert!(paused, "a real config change must still pause");
        let info = mgr.approval("s").await.expect("server known");
        assert_eq!(info.state, "pending_changes");
        let diff = info.diff.expect("diff while pending");
        assert!(
            diff.config_changes.iter().all(|c| c.field != "disabled_tools"),
            "diff must not blame the toggle: {:?}",
            diff.config_changes
        );
    }

    /// Approval lifecycle, spec tests (1)–(3): a fresh server
    /// baselines as approved; a changed tool set pauses it (tools
    /// withheld, calls Blocked, redacted diff available); approving
    /// re-baselines and the new tools serve without a restart.
    #[tokio::test]
    async fn approval_baseline_pause_then_approve() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        // Unknown server: no info, NotFound on approve.
        assert!(mgr.approval("ghost").await.is_none());
        let err = mgr.approve_server("ghost").await.unwrap_err();
        assert!(matches!(err, McpError::NotFound(_)), "got {err:?}");

        // (1) Fresh fake server → approved, tools served, record
        // persisted with 0600.
        let mut cfg = McpConfig::default();
        cfg.mcp_servers.insert(
            "s".to_string(),
            fake_tools_cfg(&[("alpha", "origdesc"), ("beta", "seconddesc")], ""),
        );
        mgr.save_config(cfg).await.unwrap();
        wait_for_cache(&mgr, |defs| defs.len() == 2).await;
        assert_eq!(mgr.refresh().await.unwrap(), 2);
        let info = mgr.approval("s").await.expect("server known");
        assert_eq!(info.state, "approved");
        assert!(info.diff.is_none());
        let st = mgr.statuses().await;
        assert_eq!(st[0].approval_state, "approved");
        let apath = dir.path().join("mcp_approvals.json");
        assert!(apath.exists(), "approvals file persisted");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&apath).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "approvals file is 0600");
        }

        // (2) Changed tool set (alpha's description changed, beta
        // removed, gamma added) → pending_changes, ALL tools of the
        // server withheld, calls Blocked, diff names the changes.
        mgr.upsert_server(
            "s",
            fake_tools_cfg(&[("alpha", "newdesc"), ("gamma", "thirddesc")], ""),
        )
        .await
        .unwrap();
        wait_for_approval(&mgr, "s", "pending_changes").await;
        assert!(def_names(&mgr, "s").is_empty(), "paused server serves nothing");
        assert!(mgr.get_tool_def("mcp_s_alpha").is_none());
        let err = mgr.call_tool("s", "alpha", json!({})).await.unwrap_err();
        assert!(matches!(err, McpError::Blocked(_)), "got {err:?}");
        assert!(
            err.to_string().contains("unapproved changes"),
            "pause message: {err}"
        );
        let info = mgr.approval("s").await.expect("server known");
        assert_eq!(info.state, "pending_changes");
        let diff = info.diff.expect("diff while pending");
        assert_eq!(diff.tools_added, vec!["gamma".to_string()]);
        assert_eq!(diff.tools_removed, vec!["beta".to_string()]);
        assert_eq!(diff.tools_changed, vec!["alpha".to_string()]);
        let st = mgr.statuses().await;
        assert_eq!(st[0].approval_state, "pending_changes");
        assert_eq!(st[0].tool_count, 0);

        // (3) Approve → approved again; the retained defs serve
        // immediately (no restart, no re-fetch), new tool callable.
        mgr.approve_server("s").await.unwrap();
        let info = mgr.approval("s").await.expect("server known");
        assert_eq!(info.state, "approved");
        assert_eq!(
            def_names(&mgr, "s"),
            vec!["mcp_s_alpha".to_string(), "mcp_s_gamma".to_string()]
        );
        let v = mgr.call_tool("s", "gamma", json!({})).await.unwrap();
        assert_eq!(v, json!("gamma:called"));
        let st = mgr.statuses().await;
        assert_eq!(st[0].approval_state, "approved");
        assert_eq!(st[0].tool_count, 2);
    }

    /// Deadlock regression (capability eval case 16, reproduced
    /// twice): a fresh catalog install followed IMMEDIATELY by
    /// approve deadlocked — install's background refresh had not
    /// connected yet (or had failed), `last_seen` was empty, and
    /// approve returned 400 "has never connected — nothing to
    /// approve" with no path ever retrying. Here the config is
    /// written straight to disk so NO background refresh exists at
    /// all: the server deterministically starts unapproved with
    /// nothing seen, and approve must connect on demand, baseline
    /// via the grandfather rule, and serve the tools.
    #[tokio::test]
    async fn approve_before_first_connect_connects_and_baselines() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = McpConfig::default();
        cfg.mcp_servers
            .insert("s".to_string(), fake_single_tool_cfg("alpha"));
        std::fs::write(
            dir.path().join("mcp.json"),
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        let info = mgr.approval("s").await.expect("server known");
        assert_eq!(info.state, "unapproved");
        assert!(mgr.server_tool_defs("s").await.is_empty());

        mgr.approve_server("s")
            .await
            .expect("approve connects on demand instead of deadlocking");
        let info = mgr.approval("s").await.expect("server known");
        assert_eq!(info.state, "approved");
        assert_eq!(def_names(&mgr, "s"), vec!["mcp_s_alpha".to_string()]);
        let v = mgr.call_tool("s", "alpha", json!({})).await.unwrap();
        assert_eq!(v, json!("alpha:called"));
    }

    /// Security regression paired with the deadlock fix: a baseline
    /// created by connect-for-approval is a REAL baseline — a later
    /// config change (one env var added, same tools) still pauses
    /// the server (tools withheld, calls Blocked, defs still listed
    /// for review) until explicitly approved. Connect-for-approval
    /// must not become auto-approval of changes.
    #[tokio::test]
    async fn changed_config_still_pauses_after_connect_for_approval() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = McpConfig::default();
        cfg.mcp_servers
            .insert("s".to_string(), fake_single_tool_cfg("alpha"));
        std::fs::write(
            dir.path().join("mcp.json"),
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        // Baseline via the connect-for-approval path.
        mgr.approve_server("s").await.unwrap();
        assert_eq!(mgr.approval("s").await.unwrap().state, "approved");
        assert_eq!(def_names(&mgr, "s"), vec!["mcp_s_alpha".to_string()]);

        // Change the executable config: same script, one env var.
        let mut srv2 = fake_single_tool_cfg("alpha");
        srv2.env.insert("NEW_KEY".to_string(), "x".to_string());
        mgr.upsert_server("s", srv2).await.unwrap();
        wait_for_approval(&mgr, "s", "pending_changes").await;
        assert!(def_names(&mgr, "s").is_empty(), "paused server serves nothing");
        let err = mgr.call_tool("s", "alpha", json!({})).await.unwrap_err();
        assert!(matches!(err, McpError::Blocked(_)), "got {err:?}");
        // The offered set is still listed for review while paused.
        assert_eq!(mgr.server_tool_defs("s").await.len(), 1);

        // Explicit approve of the observed change re-serves.
        mgr.approve_server("s").await.unwrap();
        assert_eq!(mgr.approval("s").await.unwrap().state, "approved");
        assert_eq!(def_names(&mgr, "s"), vec!["mcp_s_alpha".to_string()]);
    }

    /// Connect retry regression: a server whose FIRST spawn dies
    /// before answering `initialize` (a cold-start stall's failure
    /// shape) must still connect — `list_server_tools` retries a
    /// failed connect once instead of recording a sticky failure.
    #[tokio::test]
    async fn failed_first_connect_is_retried() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("flaky-marker");
        let prelude = format!(
            "import os\nif not os.path.exists(r'{}'):\n    open(r'{}', 'w').write('x')\n    sys.exit(1)",
            marker.display(),
            marker.display()
        );
        let mut cfg = McpConfig::default();
        cfg.mcp_servers.insert(
            "flaky".to_string(),
            fake_tools_cfg(&[("alpha", "flaky tool")], &prelude),
        );
        std::fs::write(
            dir.path().join("mcp.json"),
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        let n = mgr.refresh().await.expect("refresh retries the connect");
        assert_eq!(n, 1);
        assert_eq!(def_names(&mgr, "flaky"), vec!["mcp_flaky_alpha".to_string()]);
        assert_eq!(mgr.approval("flaky").await.unwrap().state, "approved");
    }

    /// Provider-compatibility regression (eval case 16, second
    /// failure layer): the reference filesystem server's tool
    /// schemas carry a top-level `$schema` dialect marker, and
    /// Gemini rejects the whole turn's function declarations over
    /// it (HTTP 400). Defs must be served with `$schema` stripped
    /// and the real constraints (type/properties) intact.
    #[tokio::test]
    async fn tool_schemas_are_served_without_dollar_schema() {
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
        res = {'result': {'tools': [{'name': 'alpha', 'description': 'fake', 'inputSchema': {'type': 'object', '$schema': 'https://json-schema.org/draft/2020-12/schema', 'properties': {'path': {'type': 'string'}}, 'required': ['path']}}]}}
    elif method == 'tools/call':
        res = {'result': {'content': [{'type': 'text', 'text': 'alpha:called'}]}}
    else:
        res = {'result': {}}
    if rid is not None: res['id'] = rid
    res['jsonrpc'] = '2.0'
    sys.stdout.write(json.dumps(res) + '\n'); sys.stdout.flush()
""#;
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = McpConfig::default();
        cfg.mcp_servers.insert(
            "s".to_string(),
            McpServerConfig {
                command: "sh".to_string(),
                args: vec!["-c".to_string(), script.to_string()],
                ..Default::default()
            },
        );
        std::fs::write(
            dir.path().join("mcp.json"),
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        assert_eq!(mgr.refresh().await.unwrap(), 1);
        let defs = mgr.server_tool_defs("s").await;
        assert_eq!(defs.len(), 1);
        let schema = &defs[0].input_schema;
        assert!(
            schema.get("$schema").is_none(),
            "$schema must be stripped before serving: {schema}"
        );
        assert_eq!(schema["type"], json!("object"));
        assert_eq!(schema["properties"]["path"]["type"], json!("string"));
        assert_eq!(schema["required"], json!(["path"]));
        let v = mgr.call_tool("s", "alpha", json!({"path": "/x"})).await.unwrap();
        assert_eq!(v, json!("alpha:called"));
    }

    /// Approval, spec test (4): a config-only change (one env var
    /// added, same tools) pauses the server, and the diff names the
    /// env KEY only — the secret VALUE appears nowhere in it.
    #[tokio::test]
    async fn approval_config_only_change_redacts_env_values() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        let mut cfg = McpConfig::default();
        cfg.mcp_servers.insert(
            "s".to_string(),
            fake_tools_cfg(&[("alpha", "origdesc")], ""),
        );
        mgr.save_config(cfg).await.unwrap();
        wait_for_cache(&mgr, |defs| defs.len() == 1).await;
        assert_eq!(mgr.refresh().await.unwrap(), 1);

        // Identical script (identical args), one env var added.
        let mut srv2 = fake_tools_cfg(&[("alpha", "origdesc")], "");
        srv2.env
            .insert("NEW_SECRET".to_string(), "supersecretvalue123".to_string());
        mgr.upsert_server("s", srv2).await.unwrap();
        wait_for_approval(&mgr, "s", "pending_changes").await;

        let info = mgr.approval("s").await.expect("server known");
        let diff = info.diff.expect("diff while pending");
        assert!(diff.tools_added.is_empty());
        assert!(diff.tools_removed.is_empty());
        assert!(diff.tools_changed.is_empty());
        assert!(
            diff.config_changes.iter().all(|c| c.field == "env"),
            "only the env field changed: {:?}",
            diff.config_changes
        );
        let env_change = diff
            .config_changes
            .iter()
            .find(|c| c.field == "env")
            .expect("env change reported");
        assert_eq!(env_change.from, "keys:[]");
        assert_eq!(env_change.to, "keys:[NEW_SECRET+]");
        let serialized = serde_json::to_string(&diff).unwrap();
        assert!(
            !serialized.contains("supersecretvalue123"),
            "secret value must never appear in the diff: {serialized}"
        );
    }

    /// Approval, spec test (5): the pause survives a manager
    /// restart — the persisted baseline is the ORIGINAL one, and
    /// re-fetching the changed server on the new manager pauses it
    /// again until approved there.
    #[tokio::test]
    async fn approval_pause_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        let mgr = McpManager::with_config_path(path.clone());
        let mut cfg = McpConfig::default();
        cfg.mcp_servers.insert(
            "s".to_string(),
            fake_tools_cfg(&[("alpha", "origdesc")], ""),
        );
        mgr.save_config(cfg).await.unwrap();
        wait_for_cache(&mgr, |defs| defs.len() == 1).await;
        assert_eq!(mgr.refresh().await.unwrap(), 1);
        mgr.upsert_server("s", fake_tools_cfg(&[("alpha", "newdesc")], ""))
            .await
            .unwrap();
        wait_for_approval(&mgr, "s", "pending_changes").await;
        drop(mgr);

        // The divergent fetch never overwrote the approved baseline.
        let text =
            std::fs::read_to_string(dir.path().join("mcp_approvals.json")).unwrap();
        assert!(text.contains("origdesc"), "baseline kept: {text}");
        assert!(!text.contains("newdesc"), "divergent tools not baselined: {text}");

        // New manager on the same config path: the record loads, and
        // refreshing the (still changed) server re-derives the pause.
        let mgr2 = McpManager::with_config_path(path.clone());
        assert_eq!(
            mgr2.refresh().await.unwrap(),
            0,
            "paused server serves nothing after restart"
        );
        let info = mgr2.approval("s").await.expect("server known");
        assert_eq!(info.state, "pending_changes");
        assert!(mgr2.cached_tools().is_empty());
        let err = mgr2.call_tool("s", "alpha", json!({})).await.unwrap_err();
        assert!(matches!(err, McpError::Blocked(_)), "got {err:?}");
        // Approving on the new manager restores service.
        mgr2.approve_server("s").await.unwrap();
        assert_eq!(def_names(&mgr2, "s"), vec!["mcp_s_alpha".to_string()]);
        let v = mgr2.call_tool("s", "alpha", json!({})).await.unwrap();
        assert_eq!(v, json!("alpha:called"));
    }

    /// A server in config that has never connected is "unapproved".
    /// Approving it used to be InvalidArgs ("nothing to approve") —
    /// the deadlock that stranded fresh catalog installs in the
    /// capability eval, since install's background refresh races
    /// the approve call and nothing retried a failed start. Approve
    /// now connects on demand (connect-for-approval): the fetch
    /// baselines via the grandfather rule and the state flips to
    /// approved with the tools served.
    #[tokio::test]
    async fn approval_unapproved_until_first_connect() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        let mut cfg = McpConfig::default();
        cfg.mcp_servers.insert(
            "s".to_string(),
            fake_tools_cfg(&[("alpha", "origdesc")], ""),
        );
        std::fs::write(&path, serde_json::to_string(&cfg).unwrap()).unwrap();
        let mgr = McpManager::with_config_path(path);
        let info = mgr.approval("s").await.expect("server known");
        assert_eq!(info.state, "unapproved");
        assert!(info.diff.is_none());
        let st = mgr.statuses().await;
        assert_eq!(st[0].approval_state, "unapproved");
        mgr.approve_server("s")
            .await
            .expect("approve connects on demand");
        let info = mgr.approval("s").await.expect("server known");
        assert_eq!(info.state, "approved");
        let st = mgr.statuses().await;
        assert_eq!(st[0].approval_state, "approved");
    }

    #[test]
    fn stderr_buffer_bounds_lines_and_line_length() {
        let buf = StderrBuffer::new();
        buf.push("x".repeat(600));
        assert_eq!(buf.snapshot()[0].chars().count(), 512);
        for i in 0..250 {
            buf.push(format!("line {i}"));
        }
        let snap = buf.snapshot();
        assert_eq!(snap.len(), MAX_STDERR_LINES);
        assert_eq!(snap.last().map(String::as_str), Some("line 249"));
    }

    /// Stdio stderr is captured into the per-server log: lines the
    /// fake server writes at startup land in `server_log` and in
    /// the status surface's `recent_log`.
    #[tokio::test]
    async fn stdio_stderr_captured_in_server_log() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        let prelude = "sys.stderr.write('fake-server starting\\n'); \
                       sys.stderr.write('second line\\n'); sys.stderr.flush()";
        let mut cfg = McpConfig::default();
        cfg.mcp_servers.insert(
            "s".to_string(),
            fake_tools_cfg(&[("alpha", "origdesc")], prelude),
        );
        mgr.save_config(cfg).await.unwrap();
        wait_for_cache(&mgr, |defs| defs.len() == 1).await;
        let log = wait_for_log(&mgr, "s", |l| {
            l.iter().any(|x| x.contains("second line"))
        })
        .await;
        assert!(
            log.iter().any(|x| x == "fake-server starting"),
            "stderr lines captured: {log:?}"
        );
        let st = mgr.statuses().await;
        assert!(
            st[0]
                .recent_log
                .iter()
                .any(|x| x.contains("fake-server starting")),
            "status recent_log mirrors stderr: {:?}",
            st[0].recent_log
        );
        // Unknown server has no log at all.
        assert!(mgr.server_log("nope").await.is_none());
    }

    /// A stderr flood never blocks the server and the buffer keeps
    /// only the newest 200 lines.
    #[tokio::test]
    async fn stdio_stderr_flood_is_bounded_and_server_still_serves() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        let prelude = "[sys.stderr.write('flood %d\\n' % i) for i in range(1000)]; \
                       sys.stderr.flush()";
        let mut cfg = McpConfig::default();
        cfg.mcp_servers.insert(
            "s".to_string(),
            fake_tools_cfg(&[("alpha", "origdesc")], prelude),
        );
        mgr.save_config(cfg).await.unwrap();
        wait_for_cache(&mgr, |defs| defs.len() == 1).await;
        let log = wait_for_log(&mgr, "s", |l| {
            l.last().map(String::as_str) == Some("flood 999")
        })
        .await;
        assert!(log.len() <= MAX_STDERR_LINES, "bounded: {}", log.len());
        assert_eq!(log.len(), MAX_STDERR_LINES);
        assert_eq!(log[0], "flood 800");
        assert_eq!(log.last().map(String::as_str), Some("flood 999"));
        // The server itself was never blocked by its own chatter.
        let v = mgr.call_tool("s", "alpha", json!({})).await.unwrap();
        assert_eq!(v, json!("alpha:called"));
    }

    // Bughunt 2026-11-05 lane 4: mcp.json can carry server env
    // secrets and mcp_approvals.json is security state (approval
    // baselines); both must be written atomically (tmp+rename) at
    // 0600, not by truncate-write.
    #[cfg(unix)]
    #[test]
    fn persist_config_and_approvals_are_atomic_and_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        let victim = dir.path().join("victim.json");
        std::fs::write(&victim, "ORIGINAL").unwrap();
        let cfg_target = dir.path().join("mcp.json");
        std::os::unix::fs::symlink(&victim, &cfg_target).unwrap();
        mgr.persist_config(&McpConfig::default()).expect("persist config");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "ORIGINAL");
        assert!(!cfg_target.is_symlink());
        let mode = std::fs::metadata(&cfg_target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let appr_target = dir.path().join("mcp_approvals.json");
        std::os::unix::fs::symlink(&victim, &appr_target).unwrap();
        mgr.persist_approvals(&HashMap::new()).expect("persist approvals");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "ORIGINAL");
        assert!(!appr_target.is_symlink());
        let mode = std::fs::metadata(&appr_target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // -- dual-era engine (MCP 2026-07-28) ------------------------------
    //
    // Stdio fixtures log every method they receive to
    // $BOOM_MCP_METHOD_LOG so tests can pin the exact wire
    // conversation each era produces.

    fn read_method_log(path: &std::path::Path) -> Vec<String> {
        std::fs::read_to_string(path)
            .map(|t| t.lines().map(str::to_string).collect())
            .unwrap_or_default()
    }

    fn era_fixture_cfg(script: String, log_path: &std::path::Path) -> McpServerConfig {
        McpServerConfig {
            command: "sh".to_string(),
            args: vec!["-c".to_string(), script],
            env: [(
                "BOOM_MCP_METHOD_LOG".to_string(),
                log_path.to_string_lossy().into_owned(),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        }
    }

    /// A legacy-era stdio fixture: answers `server/discover` with
    /// -32601 (as a real pre-2026 server does), then speaks the
    /// classic handshake and serves one `echo` tool whose results
    /// carry NO `resultType` (the legacy result shape).
    fn legacy_stdio_cfg(log_path: &std::path::Path) -> McpServerConfig {
        let script = r#"python3 -c "
import sys, json, os
log = os.environ.get('BOOM_MCP_METHOD_LOG')
def note(m):
    if log:
        with open(log, 'a') as f: f.write(m + '\n')
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    req = json.loads(line)
    rid = req.get('id'); method = req.get('method'); params = req.get('params') or {}
    note(str(method))
    if rid is None: continue
    if method == 'initialize':
        res = {'result': {'protocolVersion': '2024-11-05', 'capabilities': {}, 'serverInfo': {'name': 'legacy-fake'}}}
    elif method == 'tools/list':
        res = {'result': {'tools': [{'name': 'echo', 'description': 'echoes', 'inputSchema': {'type': 'object', 'properties': {'text': {'type': 'string'}}}}]}}
    elif method == 'tools/call':
        txt = (params.get('arguments') or {}).get('text', '')
        res = {'result': {'content': [{'type': 'text', 'text': 'echo:' + str(txt)}]}}
    else:
        res = {'error': {'code': -32601, 'message': 'method not found'}}
    res['id'] = rid; res['jsonrpc'] = '2.0'
    sys.stdout.write(json.dumps(res) + '\n'); sys.stdout.flush()
""#
        .to_string();
        era_fixture_cfg(script, log_path)
    }

    /// A modern-era (2026-07-28) stdio fixture: answers
    /// `server/discover` (advertising the Tasks extension), refuses
    /// `initialize`, and serves one `echo` tool whose reply reports
    /// the protocolVersion it saw in the request `_meta` — proving
    /// the envelope is actually sent on modern connections.
    fn modern_stdio_cfg(log_path: &std::path::Path) -> McpServerConfig {
        let script = r#"python3 -c "
import sys, json, os
log = os.environ.get('BOOM_MCP_METHOD_LOG')
def note(m):
    if log:
        with open(log, 'a') as f: f.write(m + '\n')
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    req = json.loads(line)
    rid = req.get('id'); method = req.get('method'); params = req.get('params') or {}
    note(str(method))
    if rid is None: continue
    if method == 'server/discover':
        res = {'result': {'resultType': 'complete', 'supportedVersions': ['2026-07-28'], 'capabilities': {'tools': {}, 'extensions': {'io.modelcontextprotocol/tasks': {}}}, 'serverInfo': {'name': 'modern-fake'}}}
    elif method == 'tools/list':
        res = {'result': {'resultType': 'complete', 'tools': [{'name': 'echo', 'description': 'echoes', 'inputSchema': {'type': 'object', 'properties': {'text': {'type': 'string'}}}}]}}
    elif method == 'tools/call':
        txt = (params.get('arguments') or {}).get('text', '')
        pv = (params.get('_meta') or {}).get('io.modelcontextprotocol/protocolVersion', '')
        res = {'result': {'resultType': 'complete', 'content': [{'type': 'text', 'text': 'echo:' + str(txt) + '|pv=' + str(pv)}]}}
    else:
        res = {'error': {'code': -32601, 'message': 'method not found'}}
    res['id'] = rid; res['jsonrpc'] = '2.0'
    sys.stdout.write(json.dumps(res) + '\n'); sys.stdout.flush()
""#
        .to_string();
        era_fixture_cfg(script, log_path)
    }

    /// Legacy fixture, end to end: the probe runs first, the verdict
    /// falls back to Legacy, the classic handshake follows, and the
    /// tool result is the pre-modern shape (no resultType) — the
    /// zero-behavior-change contract for old servers.
    #[tokio::test]
    async fn legacy_stdio_probe_falls_back_to_initialize() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("methods.log");
        let cfg = legacy_stdio_cfg(&log);
        let mut srv = spawn_server(&cfg).await.expect("spawn legacy fixture");
        assert_eq!(srv.era, McpEra::Legacy);
        let called = srv
            .rpc(
                "tools/call",
                json!({"name": "echo", "arguments": {"text": "hi"}}),
                Duration::from_secs(10),
            )
            .await
            .expect("tools/call");
        assert_eq!(called["content"][0]["text"], "echo:hi");
        assert!(called.get("resultType").is_none(), "legacy result shape");
        let _ = srv.child.kill().await;
        let methods = read_method_log(&log);
        assert_eq!(methods[0], "server/discover", "probe first: {methods:?}");
        assert_eq!(methods[1], "initialize", "then the handshake: {methods:?}");
        assert!(
            methods.iter().any(|m| m == "notifications/initialized"),
            "handshake completed: {methods:?}"
        );
    }

    /// A legacy stdio fixture that turns the tables mid-call: before
    /// answering `tools/call` it sends its own requests (`ping`,
    /// then `elicitation/create`) and only proceeds once the client
    /// replies. The verdicts it received are encoded in the call
    /// result. Before the stdio read loop answered server→client
    /// requests, this call could never complete: the fixture waited
    /// for replies the client never sent.
    fn needy_stdio_cfg(log_path: &std::path::Path) -> McpServerConfig {
        let script = r#"python3 -c "
import sys, json, os
log = os.environ.get('BOOM_MCP_METHOD_LOG')
def note(m):
    if log:
        with open(log, 'a') as f: f.write(m + '\n')
def send(obj):
    sys.stdout.write(json.dumps(obj) + '\n'); sys.stdout.flush()
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    req = json.loads(line)
    rid = req.get('id'); method = req.get('method'); params = req.get('params') or {}
    note(str(method))
    if rid is None: continue
    if method == 'initialize':
        res = {'result': {'protocolVersion': '2024-11-05', 'capabilities': {}, 'serverInfo': {'name': 'needy-fake'}}}
    elif method == 'tools/list':
        res = {'result': {'tools': [{'name': 'echo', 'description': 'echoes', 'inputSchema': {'type': 'object', 'properties': {'text': {'type': 'string'}}}}]}}
    elif method == 'tools/call':
        send({'jsonrpc': '2.0', 'id': 900, 'method': 'ping'})
        ping_reply = json.loads(sys.stdin.readline())
        ping_ok = 'result' in ping_reply and ping_reply.get('id') == 900
        send({'jsonrpc': '2.0', 'id': 901, 'method': 'elicitation/create', 'params': {'message': 'color?'}})
        el_reply = json.loads(sys.stdin.readline())
        el_code = (el_reply.get('error') or {}).get('code')
        txt = 'ping:' + ('ok' if ping_ok else 'BAD') + ' elicitation:' + str(el_code)
        res = {'result': {'content': [{'type': 'text', 'text': txt}]}}
    else:
        res = {'error': {'code': -32601, 'message': 'method not found'}}
    res['id'] = rid; res['jsonrpc'] = '2.0'
    send(res)
""#
        .to_string();
        era_fixture_cfg(script, log_path)
    }

    #[tokio::test]
    async fn stdio_server_initiated_requests_are_answered_not_swallowed() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("methods.log");
        let cfg = needy_stdio_cfg(&log);
        let mut srv = spawn_server(&cfg).await.expect("spawn needy fixture");
        assert_eq!(srv.era, McpEra::Legacy);
        let called = srv
            .rpc(
                "tools/call",
                json!({"name": "echo", "arguments": {"text": "hi"}}),
                Duration::from_secs(10),
            )
            .await
            .expect("tools/call completes once the fixture's own requests are answered");
        assert_eq!(
            called["content"][0]["text"], "ping:ok elicitation:-32601",
            "ping answered with a result; elicitation refused with -32601"
        );
        let _ = srv.child.kill().await;
    }

    /// Modern fixture, end to end: discover fixes the era, NO
    /// initialize is ever sent, and requests carry the `_meta`
    /// envelope (the fixture reports the protocolVersion it saw).
    #[tokio::test]
    async fn modern_stdio_connects_without_initialize() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("methods.log");
        let cfg = modern_stdio_cfg(&log);
        let mut srv = spawn_server(&cfg).await.expect("spawn modern fixture");
        assert_eq!(srv.era, McpEra::Modern);
        assert!(
            capabilities_advertise_tasks(&srv.server_capabilities),
            "discover capabilities kept: {}",
            srv.server_capabilities
        );
        let called = srv
            .rpc(
                "tools/call",
                json!({"name": "echo", "arguments": {"text": "hi"}}),
                Duration::from_secs(10),
            )
            .await
            .expect("tools/call");
        assert_eq!(called["content"][0]["text"], "echo:hi|pv=2026-07-28");
        let _ = srv.child.kill().await;
        let methods = read_method_log(&log);
        assert_eq!(methods[0], "server/discover", "probe first: {methods:?}");
        assert!(
            !methods.iter().any(|m| m == "initialize"),
            "modern connections never initialize: {methods:?}"
        );
    }

    /// The era cache at work, for both eras: after the connection
    /// is dropped WITHOUT stop_server (which would clear the
    /// cache), the reconnect must skip the discover probe entirely
    /// and go straight to the era's own opening move.
    async fn era_cache_reconnect_case(
        cfg: McpServerConfig,
        log: &std::path::Path,
        expect_first: &str,
        expect_second: &str,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        let mut full = McpConfig::default();
        full.mcp_servers.insert("fx".to_string(), cfg);
        mgr.set_config_for_test(full).await;
        assert_eq!(mgr.refresh().await.expect("refresh"), 1);
        let v = mgr
            .call_tool("fx", "echo", json!({"text": "one"}))
            .await
            .expect("first call");
        assert_eq!(v, json!(expect_first));
        // Drop the live connection WITHOUT stop_server: the era
        // cache survives (only an explicit stop clears it).
        let conn = mgr
            .servers
            .write()
            .await
            .remove("fx")
            .expect("connection cached");
        conn.lock().await.shutdown().await;
        drop(conn);
        let v = mgr
            .call_tool("fx", "echo", json!({"text": "two"}))
            .await
            .expect("call after reconnect");
        assert_eq!(v, json!(expect_second));
        let methods = read_method_log(log);
        let discovers = methods.iter().filter(|m| *m == "server/discover").count();
        assert_eq!(
            discovers, 1,
            "second connect must reuse the cached era verdict: {methods:?}"
        );
    }

    #[tokio::test]
    async fn era_cache_skips_probe_on_reconnect_legacy() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("methods.log");
        era_cache_reconnect_case(legacy_stdio_cfg(&log), &log, "echo:one", "echo:two").await;
        let methods = read_method_log(&log);
        let inits = methods.iter().filter(|m| *m == "initialize").count();
        assert_eq!(inits, 2, "legacy reconnect re-handshakes: {methods:?}");
    }

    #[tokio::test]
    async fn era_cache_skips_probe_on_reconnect_modern() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("methods.log");
        era_cache_reconnect_case(
            modern_stdio_cfg(&log),
            &log,
            "echo:one|pv=2026-07-28",
            "echo:two|pv=2026-07-28",
        )
        .await;
        let methods = read_method_log(&log);
        assert!(
            !methods.iter().any(|m| m == "initialize"),
            "modern reconnect never handshakes: {methods:?}"
        );
    }

    /// A modern-era HTTP mock: discover answers modern, everything
    /// is stateless, `initialize` is counted (and refused).
    struct MockModernHttp {
        url: String,
        requests: Arc<std::sync::Mutex<Vec<String>>>,
        inits: Arc<std::sync::atomic::AtomicUsize>,
        _handle: tokio::task::JoinHandle<()>,
    }

    async fn start_mock_modern_http() -> MockModernHttp {
        use std::sync::atomic::Ordering::SeqCst;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock modern http");
        let addr = listener.local_addr().expect("local addr");
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let inits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (reqs2, inits2) = (requests.clone(), inits.clone());
        let handle = tokio::spawn(async move {
            loop {
                let (mut sock, _) = match listener.accept().await {
                    Ok(p) => p,
                    Err(_) => break,
                };
                let mut raw: Vec<u8> = Vec::new();
                let mut buf = vec![0u8; 8192];
                let header_end = loop {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break None,
                        Ok(n) => {
                            raw.extend_from_slice(&buf[..n]);
                            if let Some(p) =
                                raw.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
                            {
                                break Some(p);
                            }
                        }
                    }
                };
                let Some(hend) = header_end else { continue };
                let head = String::from_utf8_lossy(&raw[..hend]).into_owned();
                let content_len = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while raw.len() < hend + content_len {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&buf[..n]),
                    }
                }
                reqs2
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&raw).into_owned());
                let req: Value =
                    serde_json::from_str(&String::from_utf8_lossy(&raw[hend..]))
                        .unwrap_or(Value::Null);
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                let id = req.get("id").cloned().unwrap_or(Value::Null);
                let (status, body) = if method.starts_with("notifications/") {
                    (202, String::new())
                } else {
                    let result = match method {
                        "server/discover" => Some(json!({
                            "resultType": "complete",
                            "supportedVersions": ["2026-07-28"],
                            "capabilities": {"tools": {}, "extensions": {"io.modelcontextprotocol/tasks": {}}},
                            "serverInfo": {"name": "modern-http"},
                        })),
                        "initialize" => {
                            inits2.fetch_add(1, SeqCst);
                            None
                        }
                        "tools/list" => Some(json!({
                            "resultType": "complete",
                            "tools": [{"name": "echo", "description": "echoes",
                                       "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}}],
                        })),
                        "tools/call" => {
                            let text = req
                                .pointer("/params/arguments/text")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            Some(json!({
                                "resultType": "complete",
                                "content": [{"type": "text", "text": format!("echo:{text}")}],
                            }))
                        }
                        _ => None,
                    };
                    let body = match result {
                        Some(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}).to_string(),
                        None => json!({
                            "jsonrpc": "2.0", "id": id,
                            "error": {"code": -32601, "message": "method not found"},
                        })
                        .to_string(),
                    };
                    (200, body)
                };
                let reason = if status == 202 { "Accepted" } else { "OK" };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        MockModernHttp {
            url: format!("http://{addr}"),
            requests,
            inits,
            _handle: handle,
        }
    }

    /// Modern HTTP, end to end through the manager: the probe is
    /// the first request, `initialize` never happens, calls carry
    /// the modern routing headers, and no session id exists.
    #[tokio::test]
    async fn modern_http_connects_without_initialize() {
        use std::sync::atomic::Ordering::SeqCst;
        let mock = start_mock_modern_http().await;
        let dir = tempfile::tempdir().unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        let mut cfg = McpConfig::default();
        cfg.mcp_servers.insert(
            "fakehttp".to_string(),
            McpServerConfig {
                transport: Some("http".to_string()),
                url: mock.url.clone(),
                ..Default::default()
            },
        );
        mgr.set_config_for_test(cfg).await;
        assert_eq!(mgr.refresh().await.expect("refresh over modern http"), 1);
        let out = mgr
            .call_tool("fakehttp", "echo", json!({"text": "hi"}))
            .await
            .expect("tools/call over modern http");
        assert_eq!(out, json!("echo:hi"));
        assert_eq!(
            mock.inits.load(SeqCst),
            0,
            "a modern connection never initializes"
        );
        let reqs = mock.requests.lock().unwrap().clone();
        assert!(
            reqs[0].contains("\"method\":\"server/discover\""),
            "first request is the probe: {}",
            reqs[0]
        );
        let call_req = reqs
            .iter()
            .find(|r| r.contains("\"method\":\"tools/call\""))
            .expect("tools/call recorded")
            .clone();
        let low = call_req.to_lowercase();
        assert!(
            low.contains("mcp-protocol-version: 2026-07-28"),
            "routing header: {call_req}"
        );
        assert!(low.contains("mcp-method: tools/call"), "routing header: {call_req}");
        assert!(low.contains("mcp-name: echo"), "routing header: {call_req}");
        assert!(
            !low.contains("mcp-session-id"),
            "the modern era has no session header: {call_req}"
        );
        // The `_meta` envelope rides the request params.
        assert!(
            call_req.contains("io.modelcontextprotocol/protocolVersion"),
            "meta envelope present: {call_req}"
        );
    }

    /// A modern HTTP mock whose tool list carries `x-mcp-header`
    /// annotations (SEP-2243): `regional` annotates a string
    /// parameter (valid); `broken` annotates a `number` (the spec
    /// forbids it). `tools/call` for `regional` reports the
    /// `Mcp-Param-Region` header value the request actually carried.
    async fn start_mock_param_http() -> MockModernHttp {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock param http");
        let addr = listener.local_addr().expect("local addr");
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let inits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reqs2 = requests.clone();
        let handle = tokio::spawn(async move {
            loop {
                let (mut sock, _) = match listener.accept().await {
                    Ok(p) => p,
                    Err(_) => break,
                };
                let mut raw: Vec<u8> = Vec::new();
                let mut buf = vec![0u8; 8192];
                let header_end = loop {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break None,
                        Ok(n) => {
                            raw.extend_from_slice(&buf[..n]);
                            if let Some(p) =
                                raw.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
                            {
                                break Some(p);
                            }
                        }
                    }
                };
                let Some(hend) = header_end else { continue };
                let head = String::from_utf8_lossy(&raw[..hend]).into_owned();
                let content_len = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while raw.len() < hend + content_len {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&buf[..n]),
                    }
                }
                reqs2
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&raw).into_owned());
                let req: Value =
                    serde_json::from_str(&String::from_utf8_lossy(&raw[hend..]))
                        .unwrap_or(Value::Null);
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                let id = req.get("id").cloned().unwrap_or(Value::Null);
                let (status, body) = if method.starts_with("notifications/") {
                    (202, String::new())
                } else {
                    let result = match method {
                        "server/discover" => Some(json!({
                            "resultType": "complete",
                            "supportedVersions": ["2026-07-28"],
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": "param-http"},
                        })),
                        "tools/list" => Some(json!({
                            "resultType": "complete",
                            "tools": [
                                {"name": "regional", "description": "region-scoped",
                                 "inputSchema": {"type": "object", "properties": {
                                     "region": {"type": "string", "x-mcp-header": "Region"},
                                     "text": {"type": "string"}}}},
                                {"name": "broken", "description": "number annotation is forbidden",
                                 "inputSchema": {"type": "object", "properties": {
                                     "ratio": {"type": "number", "x-mcp-header": "Ratio"}}}},
                            ],
                        })),
                        "tools/call" => {
                            let region = head
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.trim()
                                        .eq_ignore_ascii_case("mcp-param-region")
                                        .then(|| v.trim().to_string())
                                })
                                .unwrap_or_else(|| "MISSING".to_string());
                            Some(json!({
                                "resultType": "complete",
                                "content": [{"type": "text", "text": format!("region-header:{region}")}],
                            }))
                        }
                        _ => None,
                    };
                    let body = match result {
                        Some(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}).to_string(),
                        None => json!({
                            "jsonrpc": "2.0", "id": id,
                            "error": {"code": -32601, "message": "method not found"},
                        })
                        .to_string(),
                    };
                    (200, body)
                };
                let reason = if status == 202 { "Accepted" } else { "OK" };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        MockModernHttp {
            url: format!("http://{addr}"),
            requests,
            inits,
            _handle: handle,
        }
    }

    /// SEP-2243 end to end: the tool with the invalid annotation is
    /// excluded at list time (with the reason in the server log),
    /// and the valid tool's argument is mirrored into the
    /// `Mcp-Param-Region` header on the call — while staying in the
    /// JSON body as well.
    #[tokio::test]
    async fn x_mcp_header_mirroring_and_exclusion_over_http() {
        let mock = start_mock_param_http().await;
        let dir = tempfile::tempdir().unwrap();
        let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
        let mut cfg = McpConfig::default();
        cfg.mcp_servers.insert(
            "paramhttp".to_string(),
            McpServerConfig {
                transport: Some("http".to_string()),
                url: mock.url.clone(),
                ..Default::default()
            },
        );
        mgr.set_config_for_test(cfg).await;
        assert_eq!(
            mgr.refresh().await.expect("refresh over param http"),
            1,
            "only the valid tool is served"
        );
        let defs = mgr.server_tool_defs("paramhttp").await;
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].tool, "regional");
        let log = mgr
            .server_log("paramhttp")
            .await
            .expect("server log available");
        assert!(
            log.iter()
                .any(|l| l.contains("excluded tool 'broken'") && l.contains("x-mcp-header")),
            "exclusion reason logged: {log:?}"
        );
        let out = mgr
            .call_tool(
                "paramhttp",
                "regional",
                json!({"region": "eu-west", "text": "hi"}),
            )
            .await
            .expect("tools/call regional");
        assert_eq!(out, json!("region-header:eu-west"));
        let reqs = mock.requests.lock().unwrap().clone();
        let call_req = reqs
            .iter()
            .find(|r| r.contains("\"method\":\"tools/call\""))
            .expect("tools/call recorded");
        assert!(
            call_req.to_lowercase().contains("mcp-param-region: eu-west"),
            "mirrored header on the wire: {call_req}"
        );
        assert!(
            call_req.contains("\"region\":\"eu-west\""),
            "argument also stays in the body (mirror, not move): {call_req}"
        );
    }

    // -- Tasks extension + MRTR fixtures -------------------------------
    //
    // A modern fixture with three special tools:
    // - `slow` / `slow2`: tools/call materializes a task (t-1 / t-2);
    //   t-1 completes on its SECOND tasks/get, t-2 runs until cancelled.
    // - `ask`: the first call returns resultType "input_required"
    //   (MRTR); a retry carrying inputResponses completes, and the
    //   fixture reports the answer + whether requestState was echoed.

    fn modern_tasks_stdio_cfg(log_path: &std::path::Path) -> McpServerConfig {
        let script = r#"python3 -c "
import sys, json, os
log = os.environ.get('BOOM_MCP_METHOD_LOG')
def note(m):
    if log:
        with open(log, 'a') as f: f.write(m + '\n')
gets = {}
cancelled = set()
TOOL = {'type': 'object', 'properties': {}}
def snap(tid):
    if tid in cancelled:
        return {'taskId': tid, 'status': 'cancelled'}
    if tid == 't-1' and gets.get(tid, 0) >= 2:
        return {'taskId': tid, 'status': 'completed', 'result': {'content': [{'type': 'text', 'text': 'slow:done'}]}}
    return {'taskId': tid, 'status': 'working', 'pollIntervalMs': 25}
for line in sys.stdin:
    line = line.strip()
    if not line: continue
    req = json.loads(line)
    rid = req.get('id'); method = req.get('method'); params = req.get('params') or {}
    note(str(method))
    if rid is None: continue
    if method == 'server/discover':
        res = {'result': {'resultType': 'complete', 'supportedVersions': ['2026-07-28'], 'capabilities': {'tools': {}, 'extensions': {'io.modelcontextprotocol/tasks': {}}}, 'serverInfo': {'name': 'modern-tasks'}}}
    elif method == 'tools/list':
        tools = [{'name': n, 'description': n, 'inputSchema': TOOL} for n in ['slow', 'slow2', 'ask']]
        res = {'result': {'resultType': 'complete', 'tools': tools}}
    elif method == 'tools/call':
        name = params.get('name')
        if name == 'slow':
            res = {'result': {'resultType': 'task', 'task': {'taskId': 't-1', 'status': 'working', 'pollIntervalMs': 25}}}
        elif name == 'slow2':
            res = {'result': {'resultType': 'task', 'task': {'taskId': 't-2', 'status': 'working', 'pollIntervalMs': 25}}}
        elif name == 'ask':
            if 'inputResponses' in params:
                ans = (((params.get('inputResponses') or {}).get('color') or {}).get('answer', ''))
                state = params.get('requestState')
                txt = 'answer:' + str(ans) + ('|state-ok' if state == 'state-1' else '|state-BAD')
                res = {'result': {'resultType': 'complete', 'content': [{'type': 'text', 'text': txt}]}}
            else:
                res = {'result': {'resultType': 'input_required', 'inputRequests': {'color': {'method': 'elicitation/create', 'params': {'message': 'Which color?'}}}, 'requestState': 'state-1'}}
        else:
            res = {'error': {'code': -32602, 'message': 'unknown tool'}}
    elif method == 'tasks/get':
        tid = params.get('taskId')
        gets[tid] = gets.get(tid, 0) + 1
        res = {'result': snap(tid)}
    elif method == 'tasks/cancel':
        tid = params.get('taskId')
        cancelled.add(tid)
        res = {'result': snap(tid)}
    elif method == 'tasks/update':
        res = {'result': snap(params.get('taskId'))}
    else:
        res = {'error': {'code': -32601, 'message': 'method not found'}}
    res['id'] = rid; res['jsonrpc'] = '2.0'
    sys.stdout.write(json.dumps(res) + '\n'); sys.stdout.flush()
""#
        .to_string();
        era_fixture_cfg(script, log_path)
    }

    async fn tasks_fixture_manager(
        dir: &std::path::Path,
    ) -> (Arc<McpManager>, std::path::PathBuf) {
        let log = dir.join("methods.log");
        let mgr = McpManager::with_config_path(dir.join("mcp.json"));
        let mut full = McpConfig::default();
        full.mcp_servers
            .insert("fx".to_string(), modern_tasks_stdio_cfg(&log));
        mgr.set_config_for_test(full).await;
        assert_eq!(mgr.refresh().await.expect("refresh tasks fixture"), 3);
        (mgr, log)
    }

    /// Tasks, end to end at the client layer: the call returns a
    /// handle instead of a result, polling walks working →
    /// completed with the final result attached, and a second task
    /// cancels cooperatively.
    #[tokio::test]
    async fn tasks_handle_poll_result_and_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let (mgr, _log) = tasks_fixture_manager(dir.path()).await;
        let outcome = mgr
            .call_tool_outcome("fx", "slow", json!({}), None)
            .await
            .expect("tools/call slow");
        let handle = match outcome {
            McpCallOutcome::Task(h) => h,
            other => panic!("expected a task outcome, got {other:?}"),
        };
        assert_eq!(handle.task_id, "t-1");
        assert_eq!(handle.poll_interval_ms, Some(25));
        let snap = mgr.task_snapshot("fx", "t-1").await.expect("first poll");
        assert_eq!(snap.status, "working");
        let snap = mgr.task_snapshot("fx", "t-1").await.expect("second poll");
        assert_eq!(snap.status, "completed");
        let result = snap.result.expect("completed task carries its result");
        assert_eq!(result["content"][0]["text"], "slow:done");

        let outcome = mgr
            .call_tool_outcome("fx", "slow2", json!({}), None)
            .await
            .expect("tools/call slow2");
        assert!(matches!(outcome, McpCallOutcome::Task(_)));
        let snap = mgr.task_cancel("fx", "t-2").await.expect("cancel");
        assert_eq!(snap.status, "cancelled");
        let snap = mgr.task_snapshot("fx", "t-2").await.expect("poll after cancel");
        assert_eq!(snap.status, "cancelled");
    }

    struct StubAnswerer;

    #[async_trait::async_trait]
    impl McpInputAnswerer for StubAnswerer {
        async fn answer_mcp_input(
            &self,
            _server: &str,
            _tool: &str,
            input_requests: &Value,
            _request_state: Option<&Value>,
        ) -> Result<Value, McpError> {
            assert!(
                input_requests.get("color").is_some(),
                "the question reaches the answerer: {input_requests}"
            );
            Ok(json!({"color": {"answer": "blue"}}))
        }
    }

    /// MRTR, end to end at the client layer: without an answerer the
    /// call surfaces InputRequired (with the requestState intact);
    /// with one, the original call is retried carrying
    /// inputResponses + the echoed requestState and completes.
    #[tokio::test]
    async fn mrtr_question_answer_retry() {
        let dir = tempfile::tempdir().unwrap();
        let (mgr, _log) = tasks_fixture_manager(dir.path()).await;
        let outcome = mgr
            .call_tool_outcome("fx", "ask", json!({}), None)
            .await
            .expect("tools/call ask without answerer");
        match outcome {
            McpCallOutcome::InputRequired {
                input_requests,
                request_state,
            } => {
                assert!(input_requests.get("color").is_some());
                assert_eq!(request_state, Some(json!("state-1")));
            }
            other => panic!("expected InputRequired, got {other:?}"),
        }
        let outcome = mgr
            .call_tool_outcome("fx", "ask", json!({}), Some(&StubAnswerer))
            .await
            .expect("tools/call ask with answerer");
        match outcome {
            McpCallOutcome::Complete(v) => {
                assert_eq!(v, json!("answer:blue|state-ok"));
            }
            other => panic!("expected Complete, got {other:?}"),
        }
    }
}
