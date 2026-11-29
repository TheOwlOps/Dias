//! MCP server management routes.
//!
//! `GET /api/mcp/servers` → `{servers, count}` (env values never leave
//! the backend — only key names are reported).
//! `PUT /api/mcp/servers` — body `{mcp_servers: {name: {command, args,
//! env, disabled}}}` (the Claude-style `mcpServers` key is accepted as
//! an alias) → `{ok: true}`. An empty env value keeps the stored
//! secret, so the UI can round-trip configs without seeing secrets.
//! HTTP-transport entries instead carry `{transport: "http", url,
//! headers}`; an empty header value likewise keeps the stored secret.
//! `PUT /api/mcp/servers/{name}` — body is a single server config
//! object (same fields as one entry of the whole-config PUT) →
//! `{ok: true}`; touches only that server.
//! Both PUT routes run the same hygiene gate as install
//! (`install_gate`: blocklist → 403, `@latest` → 400) before
//! writing, so a manual edit cannot bypass it.
//! `DELETE /api/mcp/servers/{name}` → `{ok: true}`.
//! `POST /api/mcp/servers/{name}/refresh` — restart the server and relist
//! its tools → `{ok: true, tool_count}`.
//! `POST /api/mcp/servers/{name}/health` — one-shot live health check
//! of an installed server by name → validation report (404 when the
//! server is not installed).
//! `GET /api/mcp/servers/{name}/log` → `{name, log}` — the server's
//! log lines: the streamed `notifications/message` lines for HTTP
//! servers, or the captured stderr lines for stdio servers (404
//! when the server has no log at all).

use std::path::{Path as FsPath, PathBuf};

use axum::{
    extract::{Path, Query, State},
    Json,
};
use serde_json::{json, Value};

use boom_mcp::{McpConfig, McpServerConfig};

use super::super::{state::AppState, ApiError, JsonBody};

/// Map a storage failure to the route error (NotFound → 404,
/// Invalid → 400, Internal → 500), mirroring `routes::bots`.
pub(crate) fn storage_api_error(e: super::super::state::StorageError) -> ApiError {
    use super::super::state::StorageError as SE;
    match e {
        SE::NotFound(m) => ApiError::not_found(m),
        SE::Invalid(m) => ApiError::bad_request(m),
        SE::Internal(m) => ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            m,
        ),
    }
}

fn tool_error(e: boom_mcp::McpError) -> ApiError {
    use boom_mcp::McpError as TE;
    match e {
        TE::InvalidArgs(m) => ApiError::bad_request(m),
        TE::NotFound(m) => ApiError::not_found(m),
        TE::Blocked(m) => ApiError::new(axum::http::StatusCode::FORBIDDEN, m),
        TE::Timeout(s) => ApiError::new(
            axum::http::StatusCode::GATEWAY_TIMEOUT,
            format!("mcp: timed out after {s}s"),
        ),
        other => ApiError::new(
            axum::http::StatusCode::BAD_GATEWAY,
            format!("mcp: {other}"),
        ),
    }
}

/// `GET /api/mcp/servers` → `{servers, count}`.
pub async fn list_mcp_servers(State(state): State<AppState>) -> Json<Value> {
    let statuses = state.mcp.statuses().await;
    Json(json!({ "servers": statuses, "count": statuses.len() }))
}

/// Shape the whole MCP config as the ecosystem-standard
/// `{"mcpServers": {…}}` document (the exact dialect the importer
/// reads back, and the shape Claude Desktop / Cursor / VS Code
/// config files use). Env and header VALUES are blanked — key
/// names are preserved so the receiver knows what to fill in, but
/// no secret ever leaves the backend in an export. Boom-specific
/// fields (`disabled`, `disabled_tools`) ride along and are read
/// back by Boom's importer; other clients ignore them. Servers are
/// sorted by name for a stable, diffable document. Split out as a
/// pure function so route tests can drive it without AppState.
fn export_payload(cfg: &McpConfig) -> Value {
    let mut names: Vec<&String> = cfg.mcp_servers.keys().collect();
    names.sort();
    let mut servers = serde_json::Map::new();
    for name in names {
        let srv = &cfg.mcp_servers[name];
        let mut entry = serde_json::Map::new();
        if srv.is_remote() {
            entry.insert(
                "type".to_string(),
                Value::String(if srv.is_sse() { "sse" } else { "http" }.to_string()),
            );
            entry.insert("url".to_string(), Value::String(srv.url.clone()));
            if !srv.headers.is_empty() {
                let mut headers = serde_json::Map::new();
                let mut keys: Vec<&String> = srv.headers.keys().collect();
                keys.sort();
                for k in keys {
                    headers.insert(k.clone(), Value::String(String::new()));
                }
                entry.insert("headers".to_string(), Value::Object(headers));
            }
        } else {
            entry.insert("command".to_string(), Value::String(srv.command.clone()));
            entry.insert(
                "args".to_string(),
                Value::Array(
                    srv.args
                        .iter()
                        .map(|a| Value::String(a.clone()))
                        .collect(),
                ),
            );
            if !srv.env.is_empty() {
                let mut env = serde_json::Map::new();
                let mut keys: Vec<&String> = srv.env.keys().collect();
                keys.sort();
                for k in keys {
                    env.insert(k.clone(), Value::String(String::new()));
                }
                entry.insert("env".to_string(), Value::Object(env));
            }
        }
        if srv.disabled {
            entry.insert("disabled".to_string(), Value::Bool(true));
        }
        if !srv.disabled_tools.is_empty() {
            entry.insert(
                "disabled_tools".to_string(),
                Value::Array(
                    srv.disabled_tools
                        .iter()
                        .map(|t| Value::String(t.clone()))
                        .collect(),
                ),
            );
        }
        servers.insert(name.clone(), Value::Object(entry));
    }
    json!({ "mcpServers": Value::Object(servers) })
}

/// `GET /api/mcp/servers/export` → `{mcpServers: {…}}` with all
/// env/header values blanked (see [`export_payload`]). The
/// counterpart of the import preview: setup backup and migration
/// to other MCP clients.
pub async fn export_mcp_servers(State(state): State<AppState>) -> Json<Value> {
    let cfg = state.mcp.config().await;
    Json(export_payload(&cfg))
}

fn parse_server_config(v: &Value) -> Result<McpServerConfig, ApiError> {
    let obj = v
        .as_object()
        .ok_or_else(|| ApiError::bad_request("server entry must be an object"))?;
    let command = obj
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let args = obj
        .get("args")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let env = obj
        .get("env")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let disabled = obj
        .get("disabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let transport = obj
        .get("transport")
        .and_then(Value::as_str)
        .map(str::to_string);
    let url = obj
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let headers = obj
        .get("headers")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let disabled_tools = obj
        .get("disabled_tools")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    // Vendored binding (created from the catalog only): carried
    // through so a fetch → edit → save round-trip cannot silently
    // unbind a server from its vendored tree under `thirdparty/`.
    let vendored = obj
        .get("vendored")
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(McpServerConfig {
        command,
        args,
        env,
        disabled,
        transport,
        url,
        headers,
        disabled_tools,
        vendored,
    })
}

/// Extract the servers map from a `PUT /api/mcp/servers` body (the
/// request object, already unwrapped from [`super::super::JsonBody`]).
/// Accepts the canonical `mcp_servers` key and the Claude-style
/// `mcpServers` alias (canonical wins when both are present); a body
/// with neither key (or a non-object value) is a 400.
fn mcp_servers_map(
    body: &serde_json::Map<String, Value>,
) -> Result<&serde_json::Map<String, Value>, ApiError> {
    body.get("mcp_servers")
        .or_else(|| body.get("mcpServers"))
        .and_then(Value::as_object)
        .ok_or_else(|| {
            ApiError::bad_request(
                "body must contain {mcp_servers: {...}} (or {mcpServers: {...}})",
            )
        })
}

/// `PUT /api/mcp/servers` — replace the whole MCP config. Every
/// entry runs through the same install hygiene gate as
/// `POST /api/mcp/install` (see [`install_gate`]) BEFORE anything
/// is written: a blocklist hit is a 403 and an `@latest` spec is a
/// 400, and a rejected PUT leaves the stored config untouched.
/// The gate rejects exactly what install rejects and nothing
/// more — unpinned specs and every other legitimate edit keep
/// working, with the PUT's exact-replacement semantics unchanged.
pub async fn put_mcp_servers(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let servers = mcp_servers_map(&body)?;
    let mut cfg = McpConfig::default();
    for (name, v) in servers {
        let srv = parse_server_config(v)?;
        install_gate(name, &srv).await?;
        cfg.mcp_servers.insert(name.clone(), srv);
    }
    state.mcp.save_config(cfg).await.map_err(tool_error)?;
    crate::security::refresh_shield();
    Ok(Json(json!({ "ok": true })))
}

/// `PUT /api/mcp/servers/{name}` — add or update ONE server; the body
/// is a single server config object. Other servers are not stopped
/// or refreshed.
pub async fn put_mcp_server(
    State(state): State<AppState>,
    Path(name): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    if name.trim().is_empty() {
        return Err(ApiError::bad_request("server name is required"));
    }
    let srv = parse_server_config(&Value::Object(body))?;
    // Same hygiene gate as install (see `put_mcp_servers`): a
    // blocked package or `@latest` spec is rejected before the
    // upsert, so a manual config edit cannot smuggle in what
    // install would refuse. Exact-replacement semantics —
    // including shrinking `disabled_tools` — are unchanged.
    install_gate(&name, &srv).await?;
    state.mcp.upsert_server(&name, srv).await.map_err(tool_error)?;
    crate::security::refresh_shield();
    Ok(Json(json!({ "ok": true })))
}

/// `DELETE /api/mcp/servers/{name}`.
pub async fn delete_mcp_server(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if name.trim().is_empty() {
        return Err(ApiError::bad_request("server name is required"));
    }
    let removed = state.mcp.remove_server(&name).await.map_err(tool_error)?;
    if !removed {
        return Err(ApiError::not_found(format!("mcp server not found: '{name}'")));
    }
    crate::security::refresh_shield();
    Ok(Json(json!({ "ok": true })))
}

/// `POST /api/mcp/servers/{name}/refresh` — restart + relist tools.
pub async fn refresh_mcp_server(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if name.trim().is_empty() {
        return Err(ApiError::bad_request("server name is required"));
    }
    // Restart + relist ONLY this server; other servers are untouched.
    let tool_count = match state.mcp.refresh_server(&name).await {
        Ok(count) => count,
        Err(boom_mcp::McpError::NotFound(m)) => return Err(ApiError::not_found(m)),
        Err(e) => {
            return Err(ApiError::new(
                axum::http::StatusCode::BAD_GATEWAY,
                format!("mcp: server '{name}' failed: {e}"),
            ));
        }
    };
    Ok(Json(json!({ "ok": true, "tool_count": tool_count })))
}

/// `POST /api/mcp/servers/{name}/health` — one-shot live health
/// check of an installed server by name, using its stored config.
/// Returns the same validation report shape as `POST /api/mcp/validate`;
/// 404 when no server with that name is installed.
pub async fn health_mcp_server(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if name.trim().is_empty() {
        return Err(ApiError::bad_request("server name is required"));
    }
    let report = state
        .mcp
        .health_check(&name)
        .await
        .ok_or_else(|| ApiError::not_found(format!("mcp server not found: '{name}'")))?;
    Ok(Json(serde_json::to_value(&report).map_err(|e| {
        ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("mcp: failed to serialize health report: {e}"),
        )
    })?))
}

/// `GET /api/mcp/servers/{name}/log` — the server's log lines
/// (oldest first): the streamed `notifications/message` lines for
/// HTTP servers with a live server-initiated stream, or the
/// captured stderr lines for stdio servers; anything else is a 404.
pub async fn get_mcp_server_log(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if name.trim().is_empty() {
        return Err(ApiError::bad_request("server name is required"));
    }
    let log = state
        .mcp
        .server_log(&name)
        .await
        .ok_or_else(|| ApiError::not_found(format!("mcp server log not available: '{name}'")))?;
    Ok(Json(json!({ "name": name, "log": log })))
}


/* ---------------- MCP Phase 1: catalog / import / install ------- */

/// `GET /api/mcp/catalog` → the EFFECTIVE catalog snapshot
/// (`{version, entries, catalog_source}` — embedded at boot,
/// replaced by a validated last-good cache and then by the
/// first-party remote catalog when a refresh lands; the
/// Official MCP Registry is never queried), served through
/// `served_catalog` so Community entries with a valid install
/// hint get their derived template filled in. The desktop parser
/// reads `version`/`entries` by name and ignores extra keys, so
/// `catalog_source` is additive.
pub async fn get_mcp_catalog() -> Json<Value> {
    let effective = boom_mcp::catalog::effective_catalog();
    let served = boom_mcp::catalog::served_catalog(&effective);
    let mut value = serde_json::to_value(&served)
        .unwrap_or_else(|_| json!({ "version": 0, "entries": [] }));
    if let Some(obj) = value.as_object_mut() {
        obj.insert(
            "catalog_source".to_string(),
            Value::String(boom_mcp::catalog::catalog_source().to_string()),
        );
    }
    Json(value)
}

/// `POST /api/mcp/catalog/refresh` → run a remote catalog
/// refresh now and report the outcome
/// (`{ok, source, entries, marketplace_ok, blocklist_ok,
/// dropped, errors}`). A failed refresh never breaks the
/// marketplace: the previous effective catalog keeps serving.
pub async fn refresh_mcp_catalog() -> Json<Value> {
    let home = super::super::state::boom_home_dir();
    let report = boom_mcp::catalog_remote::refresh(&home).await;
    Json(json!({
        "ok": report.ok,
        "source": report.source,
        "entries": report.entries,
        "marketplace_ok": report.marketplace_ok,
        "blocklist_ok": report.blocklist_ok,
        "dropped": report.dropped,
        "errors": report.errors,
    }))
}

/// `POST /api/mcp/import/preview` — body `{text}` → the importer's
/// preview. Malformed input is a 400 via the importer's
/// `InvalidArgs`, NEVER a 200 with an empty server list.
pub async fn preview_mcp_import(
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let text = body
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_request("body must contain {text: string}"))?;
    let preview = boom_mcp::import::import_config(text).map_err(tool_error)?;
    Ok(Json(
        serde_json::to_value(preview).map_err(|e| {
            ApiError::new(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                format!("mcp: failed to serialize import preview: {e}"),
            )
        })?,
    ))
}

/// `POST /api/mcp/validate` — body `{name, config}` → a live
/// validation report `{ok, transport, tools, tool_count, warnings,
/// error?}`. Runs the SAME install gate as install FIRST: a blocked
/// or `@latest` config is reported `ok:false` and NO connection is
/// attempted. Otherwise performs a real connect + initialize +
/// tools/list + schema sanity via
/// [`boom_mcp::validate_config`], which touches no manager state —
/// no config write, no approval baseline, no tool cache. The install
/// review calls this so a dead server is caught BEFORE install, and
/// it stays re-runnable later against any config.
pub async fn validate_mcp_server(JsonBody(body): JsonBody) -> Result<Json<Value>, ApiError> {
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("validate")
        .to_string();
    let cfg_value = body
        .get("config")
        .ok_or_else(|| ApiError::bad_request("body must contain {name, config}"))?;
    let cfg = parse_server_config(cfg_value)?;
    if let Err(e) = install_gate(&name, &cfg).await {
        return Ok(Json(json!({
            "ok": false,
            "transport": if cfg.is_sse() { "sse" } else if cfg.is_http() { "http" } else { "stdio" },
            "tools": [],
            "tool_count": 0,
            "warnings": [],
            "error": e.message(),
        })));
    }
    let report = boom_mcp::validate_config(&cfg).await;
    Ok(Json(serde_json::to_value(&report).map_err(|e| {
        ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("mcp: failed to serialize validation report: {e}"),
        )
    })?))
}

/// The install hygiene gate, split out so route tests can drive
/// it without AppState machinery: re-runs the importer's
/// blocklist/pin evaluation server-side (the preview is never
/// trusted). Blocked → 403, an `@latest` pin → 400, otherwise
/// the warning message strings to return with the install.
/// Shared by `POST /api/mcp/install` and BOTH PUT routes
/// (`put_mcp_servers`, `put_mcp_server`), which call it before any
/// write so the gate cannot be bypassed by editing config through
/// PUT instead of installing.
///
/// Hygiene runs FIRST; the OSV CVE check runs after it, in
/// "normal" mode: a Blocked verdict is a hard 403 on every path
/// through this gate, Warnings are summarised into the returned
/// warnings, and Unchecked adds an explicit "chưa kiểm được CVE"
/// warning but still passes (the manual path is the owner's own
/// risk; the strict 1-click path blocks Unchecked — see
/// [`install_mcp_oneclick`]). An Unchecked caused only by an
/// unpinned spec adds no second warning: hygiene already warned
/// about the missing pin.
async fn install_gate(
    name: &str,
    cfg: &McpServerConfig,
) -> Result<Vec<String>, ApiError> {
    let mut warnings = install_gate_hygiene(name, cfg)?;
    match boom_mcp::osv::check_config_cve(cfg).await {
        boom_mcp::osv::CveCheck::Blocked { findings } => {
            let first = findings
                .iter()
                .find(|f| matches!(f.band, boom_mcp::osv::CveBand::Critical | boom_mcp::osv::CveBand::High))
                .or_else(|| findings.first());
            let id = first.map(|f| f.id.as_str()).unwrap_or("CVE");
            let fixed = first.and_then(|f| f.fixed_version.as_deref());
            return Err(ApiError::new(
                axum::http::StatusCode::FORBIDDEN,
                match fixed {
                    Some(v) => format!(
                        "CVE check blocked this install: {id} affects the pinned version (fixed in {v})"
                    ),
                    None => format!(
                        "CVE check blocked this install: {id} affects the pinned version"
                    ),
                },
            ));
        }
        boom_mcp::osv::CveCheck::Warnings { findings } => {
            warnings.push(cve_warnings_summary(&findings));
        }
        boom_mcp::osv::CveCheck::Unchecked { reason } => {
            if !reason.starts_with("spec chưa ghim") {
                warnings.push(format!("chưa kiểm được CVE: {reason}"));
            }
        }
        _ => {}
    }
    Ok(warnings)
}

/// The synchronous hygiene half of [`install_gate`] (blocklist →
/// 403, `@latest` → 400, unpinned → warning), split out so the
/// plugin-package gate can reuse it in pure tests without any
/// network call.
pub(crate) fn install_gate_hygiene(
    name: &str,
    cfg: &McpServerConfig,
) -> Result<Vec<String>, ApiError> {
    let (warnings, blocked) = boom_mcp::import::evaluate_hygiene(name, cfg);
    if let Some(hit) = blocked.into_iter().next() {
        return Err(tool_error(boom_mcp::McpError::Blocked(format!(
            "package '{}' is blocked: {}",
            hit.package, hit.reason
        ))));
    }
    for spec in boom_mcp::import::package_specs(cfg) {
        let (_, version) = boom_mcp::import::parse_package_spec(&spec);
        if version.as_deref() == Some("latest") {
            return Err(tool_error(boom_mcp::McpError::InvalidArgs(format!(
                "pin an exact version for package '{spec}' — '@latest' installs are not allowed"
            ))));
        }
    }
    Ok(warnings.into_iter().map(|w| w.message).collect())
}

/// One-line summary of CVE findings for the warnings channel:
/// each finding's id + band, e.g. "CVE check: 2 known
/// vulnerabilities (CVE-…: high, …) — install allowed, review
/// before use".
pub(crate) fn cve_warnings_summary(findings: &[boom_mcp::osv::CveFinding]) -> String {
    let parts: Vec<String> = findings
        .iter()
        .map(|f| {
            format!(
                "{}: {}",
                f.id,
                format!("{:?}", f.band).to_lowercase()
            )
        })
        .collect();
    format!(
        "CVE check: {} known vulnerabilities ({}) — install allowed, review before use",
        findings.len(),
        parts.join(", ")
    )
}

/// Map a strict CVE verdict to the 1-click gate error: Blocked →
/// 403, Unchecked → 409, each carrying the serialized `cve` so the
/// review card can render the verdict. Clean / Warnings /
/// NotApplicable pass.
pub(crate) fn strict_cve_error(cve: &boom_mcp::osv::CveCheck) -> Option<ApiError> {
    use boom_mcp::osv::CveCheck as C;
    let (status, msg) = match cve {
        C::Blocked { .. } => (
            axum::http::StatusCode::FORBIDDEN,
            "CVE check blocked this install".to_string(),
        ),
        C::Unchecked { .. } => (
            axum::http::StatusCode::CONFLICT,
            "chưa kiểm được CVE".to_string(),
        ),
        _ => return None,
    };
    Some(
        ApiError::new(status, msg)
            .with_extra(json!({ "cve": serde_json::to_value(cve).unwrap_or(Value::Null) })),
    )
}

/// Enable an installed server for one bot: the server config is
/// forced enabled (`disabled = false` is the caller's job before
/// upsert) and every denied tool belonging to this server (Boom
/// names `mcp_<server>_<tool>`) is removed from the bot's
/// `denied_tools`. Returns the bot id when the bot exists.
pub(crate) fn enable_server_for_bot(
    state: &AppState,
    server_name: &str,
    bot_id: &str,
) -> Result<(), ApiError> {
    let bot = state
        .storage
        .get_bot(bot_id)
        .ok_or_else(|| ApiError::not_found(format!("unknown bot: {bot_id}")))?;
    let prefix = format!(
        "mcp_{}_",
        server_name
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect::<String>()
    );
    let kept: Vec<String> = bot
        .denied_tools
        .iter()
        .filter(|t| !t.starts_with(&prefix))
        .cloned()
        .collect();
    if kept != bot.denied_tools {
        let mut patch = serde_json::Map::new();
        patch.insert(
            "denied_tools".to_string(),
            Value::Array(kept.into_iter().map(Value::String).collect()),
        );
        state
            .storage
            .update_bot(bot_id, &patch)
            .map_err(storage_api_error)?;
    }
    Ok(())
}

/// Shared body parsing for the install-family routes.
fn parse_install_body(body: &serde_json::Map<String, Value>) -> Result<(String, McpServerConfig), ApiError> {
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("server name is required"));
    }
    let config_value = body
        .get("config")
        .ok_or_else(|| ApiError::bad_request("body must contain {config: {...}}"))?;
    Ok((name, parse_server_config(config_value)?))
}

/// `POST /api/mcp/install/preflight` — body `{name, config}` →
/// `{ok, blocked, block_reason?, warnings, cve}`. Data for the
/// install review card: hygiene + CVE verdict, installing
/// nothing. Always 200 when the body parses — `blocked: true`
/// (hygiene block, `@latest`, or a Blocked CVE verdict) is data,
/// not an HTTP error; the hard stop lives in install.
pub async fn preflight_mcp_install(
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let (name, cfg) = parse_install_body(&body)?;
    let cve = boom_mcp::osv::check_config_cve(&cfg).await;
    let (mut warnings, blocked, block_reason) = match install_gate_hygiene(&name, &cfg) {
        Ok(w) => (w, false, None),
        Err(e) => (Vec::new(), true, Some(e.message().to_string())),
    };
    let mut blocked = blocked;
    let mut block_reason = block_reason;
    match &cve {
        boom_mcp::osv::CveCheck::Blocked { findings } => {
            if !blocked {
                blocked = true;
                let id = findings
                    .iter()
                    .find(|f| matches!(f.band, boom_mcp::osv::CveBand::Critical | boom_mcp::osv::CveBand::High))
                    .or_else(|| findings.first())
                    .map(|f| f.id.clone())
                    .unwrap_or_else(|| "CVE".to_string());
                block_reason = Some(format!(
                    "CVE check blocked this install: {id} affects the pinned version"
                ));
            }
        }
        boom_mcp::osv::CveCheck::Warnings { findings } => {
            warnings.push(cve_warnings_summary(findings));
        }
        boom_mcp::osv::CveCheck::Unchecked { reason } => {
            warnings.push(format!("chưa kiểm được CVE: {reason}"));
        }
        _ => {}
    }
    Ok(Json(json!({
        "ok": !blocked,
        "blocked": blocked,
        "block_reason": block_reason,
        "warnings": warnings,
        "cve": serde_json::to_value(&cve).unwrap_or(Value::Null),
    })))
}

/// `POST /api/mcp/install/oneclick` — body `{name, config,
/// bot_id?}` → install through the strict gate: hygiene (via
/// [`install_gate`], which already hard-blocks a Blocked CVE
/// verdict) plus the strict CVE policy — Blocked → 403 and
/// Unchecked → 409, both carrying the serialized `cve`. On
/// success the server is upserted like the classic install; with
/// `bot_id` the server is also enabled for that bot
/// ([`enable_server_for_bot`]) and the config is forced
/// `disabled = false`. Response mirrors install plus
/// `enabled_for_bot`.
pub async fn install_mcp_oneclick(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let (name, mut cfg) = parse_install_body(&body)?;
    let bot_id = body
        .get("bot_id")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(bot_id) = &bot_id {
        if state.storage.get_bot(bot_id).is_none() {
            return Err(ApiError::not_found(format!("unknown bot: {bot_id}")));
        }
    }
    // Hygiene first (blocked/@latest never reach OSV), then the
    // strict CVE verdict.
    install_gate_hygiene(&name, &cfg)?;
    let cve = boom_mcp::osv::check_config_cve(&cfg).await;
    if let Some(err) = strict_cve_error(&cve) {
        return Err(err);
    }
    let mut warnings = match &cve {
        boom_mcp::osv::CveCheck::Warnings { findings } => {
            vec![cve_warnings_summary(findings)]
        }
        _ => Vec::new(),
    };
    if bot_id.is_some() {
        cfg.disabled = false;
    }
    let existing = state
        .mcp
        .config()
        .await
        .mcp_servers
        .get(&name)
        .cloned();
    let replaced = prepare_reinstall(&name, existing.as_ref(), &mut cfg, &mut warnings);
    state.mcp.upsert_server(&name, cfg).await.map_err(tool_error)?;
    if let Some(bot_id) = &bot_id {
        enable_server_for_bot(&state, &name, bot_id)?;
    }
    crate::security::refresh_shield();
    Ok(Json(json!({
        "ok": true,
        "warnings": warnings,
        "replaced": replaced,
        "enabled_for_bot": bot_id,
    })))
}

/// `GET /api/mcp/registry/search?q=&limit=` → `{results}` from
/// the official MCP registry (live proxy; a network failure is a
/// 502, never an empty list pretending to be a result).
pub async fn search_mcp_registry(
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let q = params.get("q").cloned().unwrap_or_default();
    let limit: u32 = params
        .get("limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(20)
        .clamp(1, 100);
    let results = boom_mcp::official_registry::search_official_registry(&q, limit)
        .await
        .map_err(|e| ApiError::new(axum::http::StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(json!({ "results": serde_json::to_value(&results).unwrap_or(Value::Null) })))
}

/// Prepare an install that lands on an EXISTING server of the
/// same name (split out as a pure function so route tests can
/// drive it without AppState machinery). A reinstall replaces the
/// executable config wholesale — env included; that replacement
/// is the point of reinstalling — but two things must not happen
/// silently:
///
/// 1. The replacement is SURFACED: a warning naming the server is
///    appended to `warnings` (the handler also reports
///    `replaced: true`), so the caller can tell the user an
///    existing server was overwritten.
/// 2. The existing server's `disabled_tools` — the user's own
///    per-tool preferences — are preserved across the overwrite
///    (union with the incoming list), so an update never silently
///    re-enables tools the user had turned off.
///
/// Returns `true` when an existing server was replaced. This is
/// install-route policy ONLY: the per-server PUT keeps its exact
/// replace semantics (a toggle must be able to shrink
/// `disabled_tools` again).
fn prepare_reinstall(
    name: &str,
    existing: Option<&McpServerConfig>,
    cfg: &mut McpServerConfig,
    warnings: &mut Vec<String>,
) -> bool {
    let Some(prev) = existing else {
        return false;
    };
    for tool in &prev.disabled_tools {
        if !cfg.disabled_tools.contains(tool) {
            cfg.disabled_tools.push(tool.clone());
        }
    }
    warnings.push(format!(
        "replaced existing server '{name}': its previous configuration was overwritten \
         (settings and env now come from the new config); its disabled_tools were preserved"
    ));
    true
}

/// `POST /api/mcp/install` — body `{name, config}` → `{ok: true,
/// warnings: [...], replaced: bool}` (`replaced` is additive:
/// `true` when an existing server of that name was overwritten —
/// see [`prepare_reinstall`]). Installs ONE reviewed server:
/// hygiene is re-checked here, then the config is upserted.
/// First-connect approval baselining is the manager's designed
/// semantics — this route does NOT approve anything beyond it.
pub async fn install_mcp_server(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("server name is required"));
    }
    let config_value = body
        .get("config")
        .ok_or_else(|| ApiError::bad_request("body must contain {config: {...}}"))?;
    let mut cfg = parse_server_config(config_value)?;
    let mut warnings = install_gate(&name, &cfg).await?;
    let existing = state
        .mcp
        .config()
        .await
        .mcp_servers
        .get(&name)
        .cloned();
    let replaced = prepare_reinstall(&name, existing.as_ref(), &mut cfg, &mut warnings);
    state.mcp.upsert_server(&name, cfg).await.map_err(tool_error)?;
    crate::security::refresh_shield();
    Ok(Json(json!({ "ok": true, "warnings": warnings, "replaced": replaced })))
}

/// Shape one server's tool list for `GET …/tools`, split out for
/// tests: raw tool name, Boom name, description, and whether the
/// raw name is in the server's `disabled_tools`.
fn tools_payload(
    defs: &[boom_mcp::McpToolDef],
    disabled_tools: &[String],
) -> Value {
    let tools: Vec<Value> = defs
        .iter()
        .map(|d| {
            json!({
                "name": d.tool,
                "boom_name": d.boom_name,
                "description": d.description,
                "disabled": disabled_tools.iter().any(|t| t == &d.tool),
            })
        })
        .collect();
    json!({ "tools": tools })
}

/// `GET /api/mcp/servers/{name}/tools` → `{tools: [...]}` — the
/// full offered set (served + disabled + approval-paused), shaped
/// from [`boom_mcp::McpManager::server_tool_defs`]: per-tool
/// disabled tools appear with `disabled: true` so the toggle list
/// can re-enable them, and a paused server still lists the tools
/// under review. 404 when the server is not in the config.
///
/// Retry kick: when an enabled server has NO defs at all (it has
/// never connected this session — e.g. its install-time background
/// refresh timed out), this read makes ONE synchronous connect
/// attempt instead of serving the sticky empty result forever.
/// The attempt's error is swallowed on purpose: the response stays
/// a 200 tool list (possibly still empty), with the failure
/// recorded on the server's status — the pre-existing contract.
pub async fn get_mcp_server_tools(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if name.trim().is_empty() {
        return Err(ApiError::bad_request("server name is required"));
    }
    let cfg = state.mcp.config().await;
    let srv = cfg.mcp_servers.get(&name).ok_or_else(|| {
        ApiError::not_found(format!("mcp server not found: '{name}'"))
    })?;
    let mut defs: Vec<boom_mcp::McpToolDef> = state.mcp.server_tool_defs(&name).await;
    if defs.is_empty() && !srv.disabled {
        let _ = state.mcp.refresh_server(&name).await;
        defs = state.mcp.server_tool_defs(&name).await;
    }
    Ok(Json(tools_payload(&defs, &srv.disabled_tools)))
}

/// `GET /api/mcp/servers/{name}/approval` → `{state, diff?}` (the
/// diff is omitted unless the state is `pending_changes`). 404 for
/// an unknown server.
pub async fn get_mcp_server_approval(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if name.trim().is_empty() {
        return Err(ApiError::bad_request("server name is required"));
    }
    let info = state.mcp.approval(&name).await.ok_or_else(|| {
        ApiError::not_found(format!("mcp server not found: '{name}'"))
    })?;
    let mut out = json!({ "state": info.state });
    if let Some(diff) = &info.diff {
        out["diff"] = serde_json::to_value(diff).unwrap_or(Value::Null);
    }
    Ok(Json(out))
}

/// `POST /api/mcp/servers/{name}/approve` → `{ok: true}`:
/// re-baselines the server from its last-seen config + tools.
/// A server that has never connected this session is connected
/// synchronously first (connect-for-approval in the manager), so
/// the deterministic install → approve flow cannot deadlock on a
/// background refresh that has not finished or has failed.
pub async fn approve_mcp_server(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if name.trim().is_empty() {
        return Err(ApiError::bad_request("server name is required"));
    }
    state.mcp.approve_server(&name).await.map_err(tool_error)?;
    Ok(Json(json!({ "ok": true })))
}

/// `GET /api/mcp/boom-server` — where the bundled `boom-mcp` sidecar
/// lives. The desktop installer places `boom-mcp(.exe)` next to the
/// app executable (Tauri externalBin); the MCP UI uses this path to
/// register Boom's own connector server with one click. `available`
/// is false in dev builds where the sidecar was never bundled —
/// reported honestly instead of writing a config that cannot spawn.
pub async fn boom_server() -> Json<Value> {
    let exe_name = if cfg!(windows) { "boom-mcp.exe" } else { "boom-mcp" };
    let path = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(exe_name)));
    let available = path.as_ref().map(|p| p.exists()).unwrap_or(false);
    Json(json!({
        "available": available,
        "command": path.map(|p| p.to_string_lossy().to_string()),
    }))
}

/// Path of a bundled sidecar binary sitting next to the current
/// executable (Tauri externalBin layout), or `None` when the current
/// exe path cannot be determined.
fn sidecar_sibling(exe_name: &str) -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(exe_name)))
}

/// JSON payload for `GET /api/mcp/facebook-personal-server`, split out
/// from the handler so tests can drive it with fixture paths.
/// `session_present` reflects a saved bridge session at
/// `$BOOM_HOME/facebook_personal/appstate.json` — the file the
/// facebook-personal bridge writes after a successful browser login.
fn facebook_personal_payload(path: Option<&FsPath>, home: &FsPath) -> Value {
    json!({
        "path": path.map(|p| p.to_string_lossy().to_string()),
        "available": path.map(|p| p.exists()).unwrap_or(false),
        "session_present": home
            .join("facebook_personal")
            .join("appstate.json")
            .is_file(),
    })
}

/// `GET /api/mcp/facebook-personal-server` — where the bundled
/// `facebook-personal-bridge` sidecar lives (same externalBin layout
/// as `boom-mcp`). The desktop panel uses this to register the bridge
/// as an MCP server and to show whether a login session already
/// exists. `available` is false in dev builds where the sidecar was
/// never bundled — reported honestly, like [`boom_server`].
pub async fn facebook_personal_server() -> Json<Value> {
    let exe_name = if cfg!(windows) {
        "facebook-personal-bridge.exe"
    } else {
        "facebook-personal-bridge"
    };
    let path = sidecar_sibling(exe_name);
    Json(facebook_personal_payload(
        path.as_deref(),
        &super::super::state::boom_home_dir(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_server_config_defaults() {
        let cfg = parse_server_config(&json!({"command": "npx"})).unwrap();
        assert_eq!(cfg.command, "npx");
        assert!(cfg.args.is_empty());
        assert!(!cfg.disabled);
    }

    #[test]
    fn parse_server_config_rejects_non_object() {
        assert!(parse_server_config(&json!("nope")).is_err());
    }

    #[test]
    fn mcp_servers_map_accepts_alias_and_canonical() {
        let canonical = json!({"mcp_servers": {"a": {"command": "npx"}}});
        let map = mcp_servers_map(canonical.as_object().unwrap()).unwrap();
        assert!(map.contains_key("a"));

        let aliased = json!({"mcpServers": {"b": {"command": "uvx"}}});
        let map = mcp_servers_map(aliased.as_object().unwrap()).unwrap();
        assert!(map.contains_key("b"));
    }

    #[test]
    fn mcp_servers_map_rejects_neither_key() {
        let empty = json!({});
        assert!(mcp_servers_map(empty.as_object().unwrap()).is_err());
        let wrong_key = json!({"servers": {}});
        assert!(mcp_servers_map(wrong_key.as_object().unwrap()).is_err());
        let non_object = json!({"mcpServers": "nope"});
        assert!(mcp_servers_map(non_object.as_object().unwrap()).is_err());
    }

    #[test]
    fn parse_server_config_vendored() {
        let cfg = parse_server_config(
            &json!({"command": "node", "args": ["dist/index.js"], "vendored": "infisical"}),
        )
        .unwrap();
        assert_eq!(cfg.vendored.as_deref(), Some("infisical"));
        let cfg = parse_server_config(&json!({"command": "npx"})).unwrap();
        assert_eq!(cfg.vendored, None);
    }

    #[test]
    fn parse_server_config_disabled_tools() {
        let cfg = parse_server_config(
            &json!({"command": "npx", "disabled_tools": ["a", "b"]}),
        )
        .unwrap();
        assert_eq!(cfg.disabled_tools, vec!["a".to_string(), "b".to_string()]);
        let cfg = parse_server_config(&json!({"command": "npx"})).unwrap();
        assert!(cfg.disabled_tools.is_empty());
    }

    #[test]
    fn export_payload_redacts_secret_values_and_keeps_keys() {
        let cfg: McpConfig = serde_json::from_value(json!({
            "mcp_servers": {
                "zeta": {
                    "command": "npx",
                    "args": ["-y", "some-pkg@1.0.0"],
                    "env": {"API_KEY": "sk-live-secret", "PLAIN": "visible"},
                    "disabled_tools": ["danger_tool"]
                },
                "alpha": {
                    "transport": "http",
                    "url": "https://example.com/mcp",
                    "headers": {"Authorization": "Bearer abc123"},
                    "disabled": true
                }
            }
        }))
        .unwrap();
        let out = export_payload(&cfg);
        let servers = out["mcpServers"].as_object().unwrap();
        // Sorted by name, ecosystem shape.
        let names: Vec<&String> = servers.keys().collect();
        assert_eq!(names, vec!["alpha", "zeta"]);
        // Remote entry: type + url, header value blanked, key kept.
        let alpha = &servers["alpha"];
        assert_eq!(alpha["type"], "http");
        assert_eq!(alpha["url"], "https://example.com/mcp");
        assert_eq!(alpha["headers"]["Authorization"], "");
        assert_eq!(alpha["disabled"], true);
        // Stdio entry: command/args verbatim, env values blanked.
        let zeta = &servers["zeta"];
        assert_eq!(zeta["command"], "npx");
        assert_eq!(zeta["args"][1], "some-pkg@1.0.0");
        assert_eq!(zeta["env"]["API_KEY"], "");
        assert_eq!(zeta["env"]["PLAIN"], "");
        assert_eq!(zeta["disabled_tools"][0], "danger_tool");
        assert!(zeta.get("disabled").is_none());
        // The secret values appear NOWHERE in the document.
        let text = out.to_string();
        assert!(!text.contains("sk-live-secret"));
        assert!(!text.contains("abc123"));
        assert!(!text.contains("visible"));
    }

    #[test]
    fn export_payload_round_trips_through_the_importer() {
        // An export must be re-importable by Boom's own importer
        // (the backup/restore path), with servers intact.
        let cfg: McpConfig = serde_json::from_value(json!({
            "mcp_servers": {
                "fs": {"command": "npx", "args": ["-y", "pkg@1.0.0"], "env": {"K": "v"}},
                "gh": {"transport": "http", "url": "https://api.githubcopilot.com/mcp/", "headers": {"Authorization": "Bearer x"}}
            }
        }))
        .unwrap();
        let text = export_payload(&cfg).to_string();
        let preview = boom_mcp::import::import_config(&text).unwrap();
        assert_eq!(preview.servers.len(), 2);
        let fs = preview
            .servers
            .iter()
            .find(|s| s.name == "fs")
            .expect("fs survives the round trip");
        assert_eq!(fs.config.command, "npx");
        assert!(fs.config.env.contains_key("K"));
        let gh = preview
            .servers
            .iter()
            .find(|s| s.name == "gh")
            .expect("gh survives the round trip");
        assert_eq!(gh.config.url, "https://api.githubcopilot.com/mcp/");
    }

    #[tokio::test]
    async fn install_gate_blocks_archived_package_before_upsert() {
        let cfg = parse_server_config(
            &json!({"command": "npx", "args": ["-y", "@modelcontextprotocol/server-postgres@2025.3.28"]}),
        )
        .unwrap();
        let err = install_gate("pg", &cfg).await.unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::FORBIDDEN);
        assert!(err.message().contains("blocked"));
    }

    #[tokio::test]
    async fn install_gate_rejects_latest_pin() {
        let cfg = parse_server_config(
            &json!({"command": "npx", "args": ["-y", "some-pkg@latest"]}),
        )
        .unwrap();
        let err = install_gate("u", &cfg).await.unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::BAD_REQUEST);
        assert!(err.message().contains("pin an exact version"));
    }

    #[tokio::test]
    async fn install_gate_unpinned_proceeds_with_warning() {
        let cfg = parse_server_config(
            &json!({"command": "npx", "args": ["-y", "some-pkg"]}),
        )
        .unwrap();
        let warnings = install_gate("u", &cfg).await.unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("unpinned package 'some-pkg'"));
        // A pinned, clean config passes with no CVE warning when
        // OSV answers (offline it would carry the explicit
        // "chưa kiểm được CVE" warning instead — still a pass).
        let cfg = parse_server_config(
            &json!({"command": "npx", "args": ["-y", "some-pkg@1.2.3"]}),
        )
        .unwrap();
        let warnings = install_gate("u", &cfg).await.unwrap();
        assert!(
            warnings.iter().all(|w| w.contains("chưa kiểm được CVE")),
            "only an offline-CVE warning is acceptable here: {warnings:?}"
        );
    }

    // --- PUT routes run the install gate (regression) -----------
    //
    // Before the fix, both PUT routes wrote config without
    // `install_gate`, so a manual edit could smuggle in a blocked
    // package or an `@latest` spec that install would refuse.
    // These tests drive the real handlers against an MCP manager
    // pointed at a temp `mcp.json`.

    /// AppState whose MCP manager points at `dir/mcp.json`, so PUT
    /// handler tests write to a temp file, never the real config.
    fn put_test_state(dir: &FsPath) -> AppState {
        use crate::server::channels::adapter::AdapterRegistry;
        use crate::server::channels::FileChannelRegistry;
        use crate::server::defaults::{
            EmptyToolRegistry, GithubUpdater, MemoryStorage, NoHarness, StaticProviderRegistry,
        };
        use std::collections::VecDeque;
        use std::sync::{Arc, Mutex};
        use std::time::Instant;

        AppState {
            harness: Arc::new(NoHarness),
            tools: Arc::new(EmptyToolRegistry),
            providers: Arc::new(StaticProviderRegistry::default()),
            storage: Arc::new(MemoryStorage::new()),
            updater: Arc::new(GithubUpdater::new("test")),
            channels: Arc::new(FileChannelRegistry::new()),
            channel_adapters: Arc::new(AdapterRegistry::default()),
            version: "test".to_string(),
            start: Instant::now(),
            skills_dir: None,
            log: Arc::new(Mutex::new(VecDeque::new())),
            turn: Arc::new(crate::server::state::TurnLocks::new()),
            pool: Arc::new(crate::server::state::TurnPool::new()),
            daemon_wired: false,
            api_port: 18080,
            instance_id: "test-instance-id".to_string(),
            mcp: boom_mcp::McpManager::with_config_path(dir.join("mcp.json")),
            tickets: Arc::new(crate::server::tickets::TicketStore::in_memory()),
        }
    }

    /// Seed `dir/mcp.json` with one disabled, pinned server and
    /// return the state plus the exact seeded file text.
    fn seeded_put_state(dir: &FsPath) -> (AppState, String) {
        let seed = r#"{"mcp_servers":{"keep":{"command":"npx","args":["-y","keep-pkg@1.0.0"],"disabled":true}}}"#;
        std::fs::write(dir.join("mcp.json"), seed).unwrap();
        (put_test_state(dir), seed.to_string())
    }

    fn json_body(v: Value) -> JsonBody {
        JsonBody(v.as_object().unwrap().clone())
    }

    #[tokio::test]
    async fn put_single_blocked_package_403_and_config_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let (state, seed) = seeded_put_state(dir.path());
        let err = put_mcp_server(
            State(state.clone()),
            Path("pg".to_string()),
            json_body(json!({"command": "npx", "args": ["-y", "@modelcontextprotocol/server-postgres@2025.3.28"]})),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::FORBIDDEN);
        // Nothing was written: file and in-memory config are the seed.
        assert_eq!(
            std::fs::read_to_string(dir.path().join("mcp.json")).unwrap(),
            seed
        );
        let cfg = state.mcp.config().await;
        assert_eq!(cfg.mcp_servers.len(), 1);
        assert!(cfg.mcp_servers.contains_key("keep"));
    }

    #[tokio::test]
    async fn put_single_latest_spec_400_and_config_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let (state, seed) = seeded_put_state(dir.path());
        let err = put_mcp_server(
            State(state.clone()),
            Path("u".to_string()),
            json_body(json!({"command": "npx", "args": ["-y", "some-pkg@latest"]})),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("mcp.json")).unwrap(),
            seed
        );
        assert!(!state.mcp.config().await.mcp_servers.contains_key("u"));
    }

    #[tokio::test]
    async fn put_whole_blocked_or_latest_rejected_and_config_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let (state, seed) = seeded_put_state(dir.path());
        // Whole-config PUT carrying one blocked entry among valid ones.
        let err = put_mcp_servers(
            State(state.clone()),
            json_body(json!({"mcp_servers": {
                "keep": {"command": "npx", "args": ["-y", "keep-pkg@1.0.0"], "disabled": true},
                "pg": {"command": "npx", "args": ["-y", "@modelcontextprotocol/server-postgres@2025.3.28"]}
            }})),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::FORBIDDEN);
        // Whole-config PUT carrying an `@latest` entry.
        let err = put_mcp_servers(
            State(state.clone()),
            json_body(json!({"mcp_servers": {
                "u": {"command": "npx", "args": ["-y", "some-pkg@latest"]}
            }})),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("mcp.json")).unwrap(),
            seed
        );
        let cfg = state.mcp.config().await;
        assert_eq!(cfg.mcp_servers.len(), 1);
        assert!(cfg.mcp_servers.contains_key("keep"));
    }

    #[tokio::test]
    async fn put_pinned_config_succeeds_with_exact_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _seed) = seeded_put_state(dir.path());
        // Single PUT: a normal pinned config succeeds, other
        // servers are untouched.
        let _ = put_mcp_server(
            State(state.clone()),
            Path("new".to_string()),
            json_body(json!({"command": "npx", "args": ["-y", "some-pkg@1.2.3"], "disabled": true, "disabled_tools": ["alpha", "beta"]})),
        )
        .await
        .unwrap();
        let cfg = state.mcp.config().await;
        assert!(cfg.mcp_servers.contains_key("keep"));
        assert_eq!(
            cfg.mcp_servers["new"].disabled_tools,
            vec!["alpha".to_string(), "beta".to_string()]
        );
        // PUT keeps exact-replacement semantics: a follow-up PUT can
        // SHRINK disabled_tools (the per-tool toggle path).
        let _ = put_mcp_server(
            State(state.clone()),
            Path("new".to_string()),
            json_body(json!({"command": "npx", "args": ["-y", "some-pkg@1.2.3"], "disabled": true, "disabled_tools": ["alpha"]})),
        )
        .await
        .unwrap();
        assert_eq!(
            state.mcp.config().await.mcp_servers["new"].disabled_tools,
            vec!["alpha".to_string()]
        );
        // Whole-config PUT: exact replacement of the entire config.
        let _ = put_mcp_servers(
            State(state.clone()),
            json_body(json!({"mcp_servers": {
                "only": {"command": "npx", "args": ["-y", "only-pkg@2.0.0"], "disabled": true}
            }})),
        )
        .await
        .unwrap();
        let cfg = state.mcp.config().await;
        assert_eq!(cfg.mcp_servers.len(), 1);
        assert!(cfg.mcp_servers.contains_key("only"));
    }

    #[tokio::test]
    async fn install_gate_blocks_smithery_url() {
        let cfg = parse_server_config(
            &json!({"transport": "http", "url": "https://server.smithery.ai/@x/y/mcp"}),
        )
        .unwrap();
        let err = install_gate("s", &cfg).await.unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::FORBIDDEN);
    }

    #[test]
    fn strict_cve_error_maps_blocked_403_unchecked_409() {
        use boom_mcp::osv::{CveCheck, CveFinding, CveBand};
        let blocked = CveCheck::Blocked {
            findings: vec![CveFinding {
                id: "CVE-2021-23337".to_string(),
                summary: "x".to_string(),
                band: CveBand::High,
                cvss: None,
                fixed_version: Some("4.17.21".to_string()),
            }],
        };
        let err = strict_cve_error(&blocked).unwrap();
        assert_eq!(err.status(), axum::http::StatusCode::FORBIDDEN);
        let unchecked = CveCheck::Unchecked { reason: "offline".to_string() };
        let err = strict_cve_error(&unchecked).unwrap();
        assert_eq!(err.status(), axum::http::StatusCode::CONFLICT);
        assert!(err.message().contains("chưa kiểm được CVE"));
        assert!(strict_cve_error(&CveCheck::Clean).is_none());
        assert!(strict_cve_error(&CveCheck::NotApplicable { reason: "r".into() }).is_none());
    }

    #[tokio::test]
    async fn preflight_latest_pin_is_blocked_data_not_http_error() {
        // `@latest` fails hygiene before any OSV call, so this
        // runs fully offline: preflight answers 200-shaped data
        // with blocked=true instead of an HTTP error.
        let body = json!({"name": "u", "config": {"command": "npx", "args": ["-y", "some-pkg@latest"]}});
        let out = preflight_mcp_install(JsonBody(body.as_object().unwrap().clone()))
            .await
            .unwrap();
        assert_eq!(out["blocked"], json!(true));
        assert_eq!(out["ok"], json!(false));
        assert!(out["block_reason"].as_str().unwrap().contains("pin an exact version"));
        assert!(out.get("cve").is_some());
    }

    #[test]
    fn cve_warnings_summary_names_ids_and_bands() {
        use boom_mcp::osv::{CveBand, CveFinding};
        let findings = vec![CveFinding {
            id: "CVE-2021-23337".to_string(),
            summary: "x".to_string(),
            band: CveBand::High,
            cvss: None,
            fixed_version: None,
        }];
        let s = cve_warnings_summary(&findings);
        assert!(s.contains("CVE-2021-23337"));
        assert!(s.contains("high"));
    }

    #[test]
    fn install_over_existing_preserves_disabled_tools_and_warns() {
        // The collision scenario: 'fake' is installed with
        // beta toggled off, then a reinstall lands on the same name
        // with new args/env and no disabled_tools. Pre-fix this
        // silently wiped the toggle and reported no warning.
        let existing = parse_server_config(
            &json!({"command": "node", "args": ["fake.js"], "env": {"OLD": "1"}, "disabled_tools": ["beta"]}),
        )
        .unwrap();
        let mut cfg = parse_server_config(
            &json!({"command": "node", "args": ["fake.js", "--v2"], "env": {"REPLACED": "1"}}),
        )
        .unwrap();
        let mut warnings: Vec<String> = Vec::new();
        let replaced = prepare_reinstall("fake", Some(&existing), &mut cfg, &mut warnings);
        assert!(replaced, "a reinstall over an existing name is a replacement");
        assert_eq!(
            cfg.disabled_tools,
            vec!["beta".to_string()],
            "the user's per-tool toggle survives the reinstall"
        );
        // Env replacement by the new config is expected (that is
        // the point of reinstalling) — and the warning says so.
        assert!(cfg.env.contains_key("REPLACED"));
        assert!(!cfg.env.contains_key("OLD"));
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains("replaced existing server 'fake'"),
            "the response must say a replacement happened: {}",
            warnings[0]
        );
        assert!(warnings[0].contains("disabled_tools were preserved"));
    }

    #[test]
    fn install_over_existing_unions_disabled_tools() {
        let existing = parse_server_config(
            &json!({"command": "node", "disabled_tools": ["beta"]}),
        )
        .unwrap();
        let mut cfg = parse_server_config(
            &json!({"command": "node", "disabled_tools": ["alpha"]}),
        )
        .unwrap();
        let mut warnings: Vec<String> = Vec::new();
        assert!(prepare_reinstall("fake", Some(&existing), &mut cfg, &mut warnings));
        let mut got = cfg.disabled_tools.clone();
        got.sort();
        assert_eq!(got, vec!["alpha".to_string(), "beta".to_string()]);
    }

    #[test]
    fn install_fresh_server_is_not_a_replacement() {
        let mut cfg = parse_server_config(
            &json!({"command": "node", "disabled_tools": ["alpha"]}),
        )
        .unwrap();
        let mut warnings: Vec<String> = Vec::new();
        let replaced = prepare_reinstall("new", None, &mut cfg, &mut warnings);
        assert!(!replaced);
        assert!(warnings.is_empty(), "no replacement, no warning: {warnings:?}");
        assert_eq!(cfg.disabled_tools, vec!["alpha".to_string()]);
    }

    #[test]
    fn tools_payload_marks_disabled_tools() {
        let defs = vec![
            boom_mcp::McpToolDef {
                boom_name: "mcp_s_alpha".to_string(),
                server: "s".to_string(),
                tool: "alpha".to_string(),
                description: "A".to_string(),
                input_schema: json!({}),
            },
            boom_mcp::McpToolDef {
                boom_name: "mcp_s_beta".to_string(),
                server: "s".to_string(),
                tool: "beta".to_string(),
                description: "B".to_string(),
                input_schema: json!({}),
            },
        ];
        let payload = tools_payload(&defs, &["beta".to_string()]);
        let tools = payload["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0]["name"], json!("alpha"));
        assert_eq!(tools[0]["disabled"], json!(false));
        assert_eq!(tools[1]["disabled"], json!(true));
    }

    #[tokio::test]
    async fn health_unknown_server_is_404() {
        let dir = tempfile::tempdir().unwrap();
        let state = put_test_state(dir.path());
        let err = health_mcp_server(State(state), Path("nope".to_string()))
            .await
            .unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::NOT_FOUND);
    }

    #[test]
    fn facebook_personal_payload_reports_missing_binary() {
        let dir = tempfile::tempdir().unwrap();
        // No binary at the resolved path → available:false, path still
        // reported so the panel can show where it looked.
        let missing = dir.path().join("facebook-personal-bridge");
        let payload = facebook_personal_payload(Some(&missing), dir.path());
        assert_eq!(payload["available"], json!(false));
        assert_eq!(
            payload["path"],
            json!(missing.to_string_lossy().to_string())
        );
        // No exe path at all → path:null, available:false.
        let payload = facebook_personal_payload(None, dir.path());
        assert_eq!(payload["available"], json!(false));
        assert!(payload["path"].is_null());
    }

    #[test]
    fn facebook_personal_payload_detects_binary_and_session() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("facebook-personal-bridge");
        std::fs::write(&bin, b"bin").unwrap();
        let payload = facebook_personal_payload(Some(&bin), dir.path());
        assert_eq!(payload["available"], json!(true));
        // No session file yet.
        assert_eq!(payload["session_present"], json!(false));

        let session_dir = dir.path().join("facebook_personal");
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::write(session_dir.join("appstate.json"), b"[]").unwrap();
        let payload = facebook_personal_payload(Some(&bin), dir.path());
        assert_eq!(payload["session_present"], json!(true));
    }
}
