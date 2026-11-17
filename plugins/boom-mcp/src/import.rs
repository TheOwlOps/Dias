//! Paste-anything MCP config importer.
//!
//! Accepts every config dialect a user is likely to paste — Claude /
//! Cursor `mcpServers`, Boom `mcp_servers`, VS Code `servers`, Zed
//! `context_servers`, bare maps and single servers, `claude mcp add`
//! command lines, and `boom://` / Cursor deeplinks — and normalizes
//! them into [`McpServerConfig`]s with warnings and blocklist hits
//! the review screen can show BEFORE anything is installed.
//!
//! Hard rule (the Phase-0 silent-empty bug class): input that
//! yields zero servers is an `Err`, never a successful preview with
//! an empty list — unless every parsed server was blocked, in which
//! case the preview succeeds so the UI can show WHY.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::Value;

use crate::catalog::{
    effective_blocked_packages, effective_blocked_url_patterns, BlockedPackage,
    BlockedUrlPattern,
};
use crate::client::McpServerConfig;
use crate::McpError;

/// One server parsed out of a pasted config.
#[derive(Clone, Debug, Serialize)]
pub struct ImportedServer {
    pub name: String,
    pub config: McpServerConfig,
}

/// A non-fatal problem found while importing (per server when
/// `server` is set).
#[derive(Clone, Debug, Serialize)]
pub struct ImportWarning {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    pub message: String,
}

/// A server the importer refused outright (blocklist hit). Blocked
/// servers never appear in [`ImportPreview::servers`].
#[derive(Clone, Debug, Serialize)]
pub struct BlockedHit {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// The offending package spec or URL.
    pub package: String,
    pub reason: String,
}

/// The normalized result of [`import_config`].
#[derive(Clone, Debug, Serialize)]
pub struct ImportPreview {
    /// Which dialect was detected: `"deeplink"`,
    /// `"claude-command"`, `"claude-json"`, `"boom-json"`,
    /// `"vscode-json"`, `"zed-json"` or `"bare-json"`.
    pub dialect: String,
    pub servers: Vec<ImportedServer>,
    pub warnings: Vec<ImportWarning>,
    pub blocked: Vec<BlockedHit>,
}

fn warn(server: Option<&str>, message: impl Into<String>) -> ImportWarning {
    ImportWarning {
        server: server.map(str::to_string),
        message: message.into(),
    }
}

fn invalid(message: impl Into<String>) -> McpError {
    McpError::InvalidArgs(message.into())
}

// ---------------------------------------------------------------------
// Package hygiene (shared by the preview and the install gate)
// ---------------------------------------------------------------------

/// Split a package spec (`name@ver`, `@scope/name@ver`, `name@latest`,
/// bare `name`) into (name, version).
pub fn parse_package_spec(spec: &str) -> (String, Option<String>) {
    let spec = spec.trim();
    if let Some(rest) = spec.strip_prefix('@') {
        // Scoped: @scope/name[@ver]
        match rest.rfind('@') {
            Some(i) if rest[..i].contains('/') => {
                (format!("@{}", &rest[..i]), Some(rest[i + 1..].to_string()))
            }
            _ => (spec.to_string(), None),
        }
    } else {
        match spec.find('@') {
            Some(i) => (spec[..i].to_string(), Some(spec[i + 1..].to_string())),
            None => (spec.to_string(), None),
        }
    }
}

fn command_basename(command: &str) -> String {
    let c = command.trim();
    let base = c.rsplit(['/', '\\']).next().unwrap_or(c);
    base.strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".cmd"))
        .unwrap_or(base)
        .to_lowercase()
}

/// Commands that are runtimes / launchers themselves, never a
/// package spec.
const KNOWN_RUNTIMES: &[&str] = &[
    "node", "nodejs", "python", "python3", "uv", "uvx", "npx", "npm", "bun", "deno", "docker",
    "toolbox",
];

/// Extract the candidate package specs a config would install/run:
/// the first non-flag token after `npx` / `uvx`, or a bare command
/// that itself names a (blocklisted or versioned) package. Plain
/// binary / runtime commands yield nothing.
pub fn package_specs(config: &McpServerConfig) -> Vec<String> {
    package_specs_with_blocklist(config, &effective_blocked_packages())
}

/// [`package_specs`] against an explicit package blocklist —
/// used by remote-catalog validation, which must judge entries
/// against a candidate (union) blocklist before it is installed
/// as the effective one.
pub fn package_specs_with_blocklist(
    config: &McpServerConfig,
    packages: &[BlockedPackage],
) -> Vec<String> {
    let base = command_basename(&config.command);
    if base == "npx" || base == "uvx" {
        for tok in &config.args {
            if tok.starts_with('-') {
                continue;
            }
            if tok == "mcp-remote" || tok.starts_with("mcp-remote@") {
                return Vec::new(); // shim, rewritten before install
            }
            return vec![tok.clone()];
        }
        return Vec::new();
    }
    // Bare command: only a spec when it carries a version pin or
    // exactly names a blocklisted package.
    let cmd = config.command.trim();
    if !cmd.is_empty()
        && !KNOWN_RUNTIMES.contains(&base.as_str())
        && !cmd.contains(['/', '\\'])
        && (cmd.contains('@') || packages.iter().any(|p| p.name == cmd))
    {
        return vec![cmd.to_string()];
    }
    Vec::new()
}

/// Run the blocklist + pin evaluation for ONE server config.
/// Returns (warnings, blocked). Used by the import preview AND
/// re-run server-side by the install route — the preview is never
/// trusted.
pub fn evaluate_hygiene(
    server_name: &str,
    config: &McpServerConfig,
) -> (Vec<ImportWarning>, Vec<BlockedHit>) {
    evaluate_hygiene_with_blocklist(
        server_name,
        config,
        &effective_blocked_packages(),
        &effective_blocked_url_patterns(),
    )
}

/// [`evaluate_hygiene`] against an explicit blocklist — used by
/// remote-catalog validation (see
/// [`package_specs_with_blocklist`]).
pub fn evaluate_hygiene_with_blocklist(
    server_name: &str,
    config: &McpServerConfig,
    packages: &[BlockedPackage],
    url_patterns: &[BlockedUrlPattern],
) -> (Vec<ImportWarning>, Vec<BlockedHit>) {
    let mut warnings = Vec::new();
    let mut blocked = Vec::new();

    // URL patterns (hosted endpoints that are going away).
    if !config.url.is_empty() {
        for pat in url_patterns {
            if config.url.contains(&pat.pattern) {
                blocked.push(BlockedHit {
                    server: Some(server_name.to_string()),
                    package: config.url.clone(),
                    reason: pat.reason.clone(),
                });
            }
        }
    }

    for spec in package_specs_with_blocklist(config, packages) {
        let (name, version) = parse_package_spec(&spec);
        let mut is_blocked = false;
        for rule in packages {
            if rule.name != name {
                continue;
            }
            match &rule.versions {
                // Version-scoped rule: only the listed versions are
                // blocked; an unpinned spec cannot be proven to be
                // the bad version, so it is not blocked here.
                Some(versions) => {
                    if version.as_deref().is_some_and(|v| versions.iter().any(|x| x == v)) {
                        blocked.push(BlockedHit {
                            server: Some(server_name.to_string()),
                            package: spec.clone(),
                            reason: rule.reason.clone(),
                        });
                        is_blocked = true;
                    }
                }
                None => {
                    blocked.push(BlockedHit {
                        server: Some(server_name.to_string()),
                        package: spec.clone(),
                        reason: rule.reason.clone(),
                    });
                    is_blocked = true;
                }
            }
        }
        if !is_blocked
            && (version.is_none()
                || version.as_deref() == Some("latest")
                || version.as_deref() == Some(""))
        {
            warnings.push(warn(
                Some(server_name),
                format!(
                    "unpinned package '{spec}' — pin an exact version before installing"
                ),
            ));
        }
    }
    (warnings, blocked)
}

// ---------------------------------------------------------------------
// Entry normalization
// ---------------------------------------------------------------------

const KNOWN_FIELDS: &[&str] = &[
    "command",
    "args",
    "env",
    "disabled",
    "transport",
    "url",
    "serverUrl",
    "headers",
    "disabled_tools",
    "type",
    "source",
];

fn string_map(v: Option<&Value>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if let Some(Value::Object(m)) = v {
        for (k, val) in m {
            match val {
                Value::String(s) => {
                    out.insert(k.clone(), s.clone());
                }
                other => {
                    out.insert(k.clone(), other.to_string());
                }
            }
        }
    }
    out
}

fn string_args(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| match x {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Normalize one raw entry object into an [`McpServerConfig`],
/// applying the dialect rewrites (serverUrl→url, sse preserved,
/// mcp-remote shim→native remote, Zed `source` nesting) and
/// collecting warnings. An entry with neither a command nor a URL
/// is a hard error naming the entry — never a silent drop.
fn normalize_entry(
    name: &str,
    entry: &Value,
    warnings: &mut Vec<ImportWarning>,
) -> Result<McpServerConfig, McpError> {
    let obj = entry.as_object().ok_or_else(|| {
        invalid(format!(
            "no MCP servers found: entry '{name}' is not an object"
        ))
    })?;

    // Zed newer format: the real fields nest under "source".
    let mut effective: &serde_json::Map<String, Value> = obj;
    let mut source_obj: Option<&serde_json::Map<String, Value>> = None;
    if let Some(src) = obj.get("source").and_then(Value::as_object) {
        source_obj = Some(src);
        effective = src;
    }

    for key in obj.keys() {
        if !KNOWN_FIELDS.contains(&key.as_str()) {
            warnings.push(warn(
                Some(name),
                format!("unknown field '{key}' on server '{name}' dropped"),
            ));
        }
    }
    if let Some(src) = source_obj {
        for key in src.keys() {
            if !KNOWN_FIELDS.contains(&key.as_str()) {
                warnings.push(warn(
                    Some(name),
                    format!("unknown field '{key}' on server '{name}' dropped"),
                ));
            }
        }
    }

    let mut command = effective
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut args = string_args(effective.get("args"));
    let env = string_map(effective.get("env").or_else(|| obj.get("env")));
    let headers = string_map(effective.get("headers").or_else(|| obj.get("headers")));
    let disabled = effective
        .get("disabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let disabled_tools = string_args(
        effective
            .get("disabled_tools")
            .or_else(|| obj.get("disabled_tools")),
    );

    let mut url = effective
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut transport: Option<String> = effective
        .get("transport")
        .and_then(Value::as_str)
        .map(str::to_string);
    // VS Code / Zed carry the transport in "type".
    if transport.is_none() {
        if let Some(t) = effective.get("type").and_then(Value::as_str) {
            transport = Some(t.to_string());
        }
    }
    // serverUrl is the remote spelling.
    if let Some(su) = effective.get("serverUrl").and_then(Value::as_str) {
        if url.is_empty() {
            url = su.to_string();
        }
        if transport.is_none() {
            transport = Some("http".to_string());
        }
    }
    if let Some(t) = &transport {
        if t.eq_ignore_ascii_case("sse") {
            warnings.push(warn(
                Some(name),
                "legacy SSE transport preserved — Boom speaks the 2024-11-05 HTTP+SSE wire protocol for this server",
            ));
            transport = Some("sse".to_string());
        } else if t.eq_ignore_ascii_case("stdio") {
            transport = None;
        } else if t.eq_ignore_ascii_case("http") {
            transport = Some("http".to_string());
        }
    }
    if !url.is_empty() && transport.is_none() && command.is_empty() {
        transport = Some("http".to_string());
    }

    // mcp-remote shim → native remote.
    let base = command_basename(&command);
    if base == "npx" || base == "uvx" {
        if let Some(idx) = args.iter().position(|a| {
            a == "mcp-remote" || a.starts_with("mcp-remote@")
        }) {
            let shim_url = args[idx + 1..]
                .iter()
                .find(|a| !a.starts_with('-'))
                .cloned();
            if let Some(u) = shim_url {
                warnings.push(warn(
                    Some(name),
                    "mcp-remote shim rewritten to native remote",
                ));
                command = String::new();
                args = Vec::new();
                url = u;
                transport = Some("http".to_string());
            }
        }
    }

    // ${...} placeholders are preserved verbatim; Boom does not
    // expand them in env/header values.
    let has_placeholder = env.values().chain(headers.values()).any(|v| v.contains("${"));
    if has_placeholder {
        warnings.push(warn(
            Some(name),
            "contains ${...} placeholders — Boom does not expand these in env values; replace with real values",
        ));
    }

    if command.trim().is_empty() && url.trim().is_empty() {
        return Err(invalid(format!(
            "no MCP servers found: entry '{name}' has neither a command nor a url"
        )));
    }

    Ok(McpServerConfig {
        command,
        args,
        env,
        disabled,
        transport,
        url,
        headers,
        disabled_tools,
        vendored: None,
    })
}

/// Apply hygiene to normalized servers, splitting blocked ones out.
fn finish_preview(
    dialect: &str,
    raw: Vec<(String, McpServerConfig)>,
    mut warnings: Vec<ImportWarning>,
) -> Result<ImportPreview, McpError> {
    // Name validation happens HERE, at preview time — every
    // dialect funnels through this function. An empty or
    // whitespace-only name can never be installed (the install
    // route rejects it), so it must never produce a successful
    // preview either; the error identifies the entry by position
    // and by its command/url, since the name itself is blank.
    for (i, (name, config)) in raw.iter().enumerate() {
        if name.trim().is_empty() {
            let hint = if !config.command.is_empty() {
                format!(" (command '{}')", config.command)
            } else if !config.url.is_empty() {
                format!(" (url '{}')", config.url)
            } else {
                String::new()
            };
            return Err(invalid(format!(
                "server name is empty or whitespace-only in {dialect} input at entry #{}{hint} — every server needs a non-empty name before it can be installed",
                i + 1
            )));
        }
    }
    let mut servers = Vec::new();
    let mut blocked = Vec::new();
    for (name, config) in raw {
        let (w, b) = evaluate_hygiene(&name, &config);
        warnings.extend(w);
        if b.is_empty() {
            servers.push(ImportedServer { name, config });
        } else {
            blocked.extend(b);
        }
    }
    if servers.is_empty() && blocked.is_empty() {
        return Err(invalid(format!(
            "no MCP servers found in {dialect} input"
        )));
    }
    Ok(ImportPreview {
        dialect: dialect.to_string(),
        servers,
        warnings,
        blocked,
    })
}

// ---------------------------------------------------------------------
// JSON dialects
// ---------------------------------------------------------------------

fn parse_map_dialect(
    map: &serde_json::Map<String, Value>,
    dialect: &str,
) -> Result<ImportPreview, McpError> {
    if map.is_empty() {
        return Err(invalid(format!(
            "no MCP servers found in {dialect} input: the server map is empty"
        )));
    }
    let mut warnings = Vec::new();
    let mut raw = Vec::new();
    for (name, entry) in map {
        raw.push((name.clone(), normalize_entry(name, entry, &mut warnings)?));
    }
    finish_preview(dialect, raw, warnings)
}

/// A JSON tree shape that PRESERVES object entries as an ordered
/// pair list — including duplicate keys, which `serde_json::Value`
/// silently collapses (last one wins). Only the structure is kept;
/// scalar leaves carry nothing. Used solely to detect duplicated
/// server names in a pasted config BEFORE the `Value` parse can
/// drop one of the user's servers without a trace.
enum DupValue {
    Object(Vec<(String, DupValue)>),
    Leaf,
}

impl<'de> serde::Deserialize<'de> for DupValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct DupVisitor;
        impl<'de> serde::de::Visitor<'de> for DupVisitor {
            type Value = DupValue;

            fn expecting(
                &self,
                f: &mut std::fmt::Formatter,
            ) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_bool<E>(self, _v: bool) -> Result<DupValue, E>
            where
                E: serde::de::Error,
            {
                Ok(DupValue::Leaf)
            }
            fn visit_i64<E>(self, _v: i64) -> Result<DupValue, E>
            where
                E: serde::de::Error,
            {
                Ok(DupValue::Leaf)
            }
            fn visit_u64<E>(self, _v: u64) -> Result<DupValue, E>
            where
                E: serde::de::Error,
            {
                Ok(DupValue::Leaf)
            }
            fn visit_f64<E>(self, _v: f64) -> Result<DupValue, E>
            where
                E: serde::de::Error,
            {
                Ok(DupValue::Leaf)
            }
            fn visit_str<E>(self, _v: &str) -> Result<DupValue, E>
            where
                E: serde::de::Error,
            {
                Ok(DupValue::Leaf)
            }
            fn visit_string<E>(self, _v: String) -> Result<DupValue, E>
            where
                E: serde::de::Error,
            {
                Ok(DupValue::Leaf)
            }
            fn visit_none<E>(self) -> Result<DupValue, E>
            where
                E: serde::de::Error,
            {
                Ok(DupValue::Leaf)
            }
            fn visit_unit<E>(self) -> Result<DupValue, E>
            where
                E: serde::de::Error,
            {
                Ok(DupValue::Leaf)
            }
            fn visit_seq<A>(self, mut seq: A) -> Result<DupValue, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                while seq.next_element::<DupValue>()?.is_some() {}
                Ok(DupValue::Leaf)
            }
            fn visit_map<A>(self, mut map: A) -> Result<DupValue, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut out = Vec::new();
                while let Some((k, v)) = map.next_entry::<String, DupValue>()? {
                    out.push((k, v));
                }
                Ok(DupValue::Object(out))
            }
        }
        deserializer.deserialize_any(DupVisitor)
    }
}

/// The first key that appears twice in `pairs`, if any.
fn first_duplicate_key(pairs: &[(String, DupValue)]) -> Option<String> {
    let mut seen = std::collections::HashSet::new();
    for (k, _) in pairs {
        if !seen.insert(k.clone()) {
            return Some(k.clone());
        }
    }
    None
}

/// Detect a duplicated server name in the name map the JSON
/// dialect selection (see [`parse_json_dialects`]) would read:
/// the first present dialect map (`mcpServers` / `mcp_servers` /
/// `servers` / `context_servers`), or the top level itself for a
/// bare server map. Returns `(map description, duplicated name)`.
/// A single-server object carries no name map and yields `None`.
fn duplicate_server_name(
    text: &str,
    obj: &serde_json::Map<String, Value>,
) -> Option<(String, String)> {
    let root = match serde_json::from_str::<DupValue>(text) {
        Ok(DupValue::Object(pairs)) => pairs,
        _ => return None,
    };
    for (key, dialect) in [
        ("mcpServers", "claude-json"),
        ("mcp_servers", "boom-json"),
        ("servers", "vscode-json"),
        ("context_servers", "zed-json"),
    ] {
        if obj.contains_key(key) {
            return match root.iter().find(|(k, _)| k == key) {
                Some((_, DupValue::Object(pairs))) => first_duplicate_key(pairs)
                    .map(|d| (format!("'{key}' ({dialect})"), d)),
                _ => None,
            };
        }
    }
    if obj.contains_key("command")
        || obj.contains_key("url")
        || obj.contains_key("serverUrl")
    {
        return None; // single server object: no name map
    }
    if !obj.is_empty() && obj.values().all(Value::is_object) {
        return first_duplicate_key(&root)
            .map(|d| ("top-level (bare-json)".to_string(), d));
    }
    None
}

fn parse_json_dialects(text: &str) -> Result<ImportPreview, McpError> {
    let value: Value = serde_json::from_str(text).map_err(|e| {
        invalid(format!(
            "no MCP servers found: input is not a deeplink, not a 'claude mcp add' command, and not valid JSON ({e})"
        ))
    })?;
    let obj = value.as_object().ok_or_else(|| {
        invalid("no MCP servers found in JSON input: top level is not an object")
    })?;

    // Duplicate server names within one pasted config: the Value
    // parse above already collapsed them (last wins), so detect
    // them on the duplicate-preserving parse and fail loudly —
    // one of the two entries must never silently vanish.
    if let Some((map_desc, dup)) = duplicate_server_name(text, obj) {
        return Err(invalid(format!(
            "duplicate server name '{dup}' in {map_desc} map: two entries share the name and one would silently replace the other — rename one of them"
        )));
    }

    // OpenAPI / Swagger documents: an API description, not an MCP
    // config. Converted (see parse_openapi) into ONE installable
    // server running a pinned generic OpenAPI→MCP bridge — checked
    // BEFORE the `servers` dialect key, which an OpenAPI 3 document
    // also carries (as its API base list, not an MCP server map).
    if (obj.contains_key("openapi") || obj.contains_key("swagger"))
        && obj.get("paths").map(Value::is_object).unwrap_or(false)
    {
        return parse_openapi(obj);
    }

    for (key, dialect) in [
        ("mcpServers", "claude-json"),
        ("mcp_servers", "boom-json"),
        ("servers", "vscode-json"),
        ("context_servers", "zed-json"),
    ] {
        if let Some(sub) = obj.get(key) {
            let map = sub.as_object().ok_or_else(|| {
                invalid(format!(
                    "no MCP servers found in {dialect} input: '{key}' is not an object"
                ))
            })?;
            return parse_map_dialect(map, dialect);
        }
    }

    // A single server object: {command...} / {url...} / {serverUrl...}.
    if obj.contains_key("command")
        || obj.contains_key("url")
        || obj.contains_key("serverUrl")
    {
        let name = "imported";
        let mut warnings = vec![warn(
            Some(name),
            "no server name in source — named 'imported', rename before installing a second one",
        )];
        let config = normalize_entry(name, &value, &mut warnings)?;
        return finish_preview("bare-json", vec![(name.to_string(), config)], warnings);
    }

    // A bare {name: {command...}} map.
    if !obj.is_empty() && obj.values().all(Value::is_object) {
        return parse_map_dialect(obj, "bare-json");
    }

    Err(invalid(
        "no MCP servers found in JSON input: no mcpServers / mcp_servers / servers / context_servers key, no single server object, and no bare server map",
    ))
}

// ---------------------------------------------------------------------
// OpenAPI / Swagger documents → a pinned OpenAPI→MCP bridge server
// ---------------------------------------------------------------------

/// The generic OpenAPI→MCP runtime the `openapi` dialect generates,
/// pinned EXACTLY (the install gate rejects `@latest` and the
/// blocklist still applies — this is an ordinary stdio entry by the
/// time it reaches `finish_preview`).
pub const OPENAPI_BRIDGE_SPEC: &str = "@ivotoby/openapi-mcp-server@1.16.1";

/// Convert an OpenAPI 3.x / Swagger 2.0 JSON document into one
/// installable MCP server.
///
/// The bridge process must be able to READ the spec at run time, so
/// the document itself has to live at a URL: the spec carries it in
/// the Boom extension field `x-boom-spec-url` (set by whoever pastes
/// a spec they host, or by a future fetch-a-spec-URL flow). A pasted
/// document without that field is a loud error, never a half-entry —
/// Boom does not write the pasted document to disk behind the review
/// modal's back.
fn parse_openapi(obj: &serde_json::Map<String, Value>) -> Result<ImportPreview, McpError> {
    let spec_url = obj
        .get("x-boom-spec-url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if !(spec_url.starts_with("https://") || spec_url.starts_with("http://")) {
        return Err(invalid(
            "OpenAPI document has no reachable spec URL: add \"x-boom-spec-url\": \"https://…/openapi.json\" pointing at where this spec is hosted, so the bridge server can read it at run time",
        ));
    }
    // API base: OpenAPI 3 `servers[0].url`, else Swagger 2 host.
    let mut base = obj
        .get("servers")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|s| s.get("url"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if base.is_empty() {
        if let Some(host) = obj.get("host").and_then(Value::as_str) {
            let scheme = obj
                .get("schemes")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .unwrap_or("https");
            let bp = obj.get("basePath").and_then(Value::as_str).unwrap_or("");
            base = format!("{scheme}://{host}{bp}");
        }
    }
    // Server name from info.title, reduced to a safe config key.
    let title = obj
        .get("info")
        .and_then(|i| i.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("openapi-api");
    let mut name: String = title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while name.contains("--") {
        name = name.replace("--", "-");
    }
    let name = name.trim_matches('-').to_string();
    let name = if name.is_empty() {
        "openapi-api".to_string()
    } else {
        name
    };
    // Operation count, for an honest review-time warning.
    let ops = obj
        .get("paths")
        .and_then(Value::as_object)
        .map(|paths| {
            paths
                .values()
                .filter_map(Value::as_object)
                .map(|item| {
                    item.keys()
                        .filter(|m| {
                            matches!(
                                m.as_str(),
                                "get" | "put" | "post" | "delete" | "patch" | "head" | "options"
                            )
                        })
                        .count()
                })
                .sum::<usize>()
        })
        .unwrap_or(0);
    let mut args = vec![
        "-y".to_string(),
        OPENAPI_BRIDGE_SPEC.to_string(),
        "--openapi-spec".to_string(),
        spec_url,
    ];
    if !base.is_empty() {
        args.push("--api-base-url".to_string());
        args.push(base);
    }
    let config = McpServerConfig {
        command: "npx".to_string(),
        args,
        ..Default::default()
    };
    let warnings = vec![warn(
        Some(&name),
        format!(
            "generated from an OpenAPI document ({ops} operations) via the pinned bridge {OPENAPI_BRIDGE_SPEC}; the API's own auth still applies — add keys as env/headers in the review step if the API needs them"
        ),
    )];
    finish_preview("openapi", vec![(name, config)], warnings)
}

// ---------------------------------------------------------------------
// `claude mcp add` command lines
// ---------------------------------------------------------------------

/// Minimal shell tokenizer: whitespace splits, single/double quotes
/// group, backslash escapes the next character outside single quotes.
fn shell_tokenize(text: &str) -> Result<Vec<String>, McpError> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match quote {
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    cur.push(c);
                }
            }
            Some('"') => {
                if c == '"' {
                    quote = None;
                } else if c == '\\' {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                    }
                } else {
                    cur.push(c);
                }
            }
            _ => {
                if c == '\'' || c == '"' {
                    quote = Some(c);
                    in_token = true;
                } else if c == '\\' {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                    }
                    in_token = true;
                } else if c.is_whitespace() {
                    if in_token {
                        out.push(std::mem::take(&mut cur));
                        in_token = false;
                    }
                } else {
                    cur.push(c);
                    in_token = true;
                }
            }
        }
    }
    if quote.is_some() {
        return Err(invalid(
            "no MCP servers found in claude-command input: unterminated quote",
        ));
    }
    if in_token {
        out.push(cur);
    }
    Ok(out)
}

fn parse_claude_command(text: &str) -> Result<ImportPreview, McpError> {
    let tokens = shell_tokenize(text)?;
    // tokens[0..3] == claude mcp add (checked by the caller).
    let rest = &tokens[3..];
    let mut warnings: Vec<ImportWarning> = Vec::new();
    let mut env: HashMap<String, String> = HashMap::new();
    let mut headers: HashMap<String, String> = HashMap::new();
    let mut transport_flag: Option<String> = None;
    let mut name: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut seen_dashes = false;

    let mut i = 0;
    while i < rest.len() {
        let tok = &rest[i];
        if !seen_dashes && name.is_some() && tok == "--" {
            seen_dashes = true;
            i += 1;
            continue;
        }
        if !seen_dashes && positionals.is_empty() && tok.starts_with('-') && tok != "-" {
            let (flag, inline_val) = match tok.split_once('=') {
                Some((f, v)) => (f.to_string(), Some(v.to_string())),
                None => (tok.clone(), None),
            };
            let mut take_value = |i: &mut usize| -> Result<String, McpError> {
                if let Some(v) = &inline_val {
                    return Ok(v.clone());
                }
                *i += 1;
                rest.get(*i).cloned().ok_or_else(|| {
                    invalid(format!(
                        "no MCP servers found in claude-command input: flag '{flag}' needs a value"
                    ))
                })
            };
            match flag.as_str() {
                "--transport" | "-t" => transport_flag = Some(take_value(&mut i)?),
                "--env" | "-e" => {
                    let kv = take_value(&mut i)?;
                    if let Some((k, v)) = kv.split_once('=') {
                        env.insert(k.to_string(), v.to_string());
                    } else {
                        env.insert(kv, String::new());
                    }
                }
                "--header" | "-H" => {
                    let kv = take_value(&mut i)?;
                    if let Some((k, v)) = kv.split_once('=') {
                        headers.insert(k.to_string(), v.to_string());
                    } else {
                        headers.insert(kv, String::new());
                    }
                }
                "--scope" | "-s" => {
                    let _ = take_value(&mut i)?;
                    warnings.push(warn(
                        None,
                        "--scope ignored: Boom MCP servers are not scoped",
                    ));
                }
                _ => {
                    warnings.push(warn(
                        None,
                        format!("unknown flag '{flag}' in claude-command input ignored"),
                    ));
                }
            }
            i += 1;
            continue;
        }
        if name.is_none() {
            name = Some(tok.clone());
        } else {
            positionals.push(tok.clone());
        }
        i += 1;
    }

    let name = name.ok_or_else(|| {
        invalid("no MCP servers found in claude-command input: missing server name")
    })?;
    if positionals.is_empty() {
        return Err(invalid(format!(
            "no MCP servers found in claude-command input: server '{name}' has neither a command nor a url"
        )));
    }

    let mut config = McpServerConfig {
        env,
        headers,
        ..Default::default()
    };
    let transport_l = transport_flag.as_deref().unwrap_or("").to_lowercase();
    if transport_l == "http" || transport_l == "sse" {
        if transport_l == "sse" {
            warnings.push(warn(
                Some(&name),
                "legacy SSE transport preserved — Boom speaks the 2024-11-05 HTTP+SSE wire protocol for this server",
            ));
            config.transport = Some("sse".to_string());
        } else {
            config.transport = Some("http".to_string());
        }
        config.url = positionals[0].clone();
        if positionals.len() > 1 {
            warnings.push(warn(
                Some(&name),
                "extra arguments after the URL in claude-command input ignored",
            ));
        }
    } else {
        if transport_flag.is_some() && !transport_l.is_empty() && transport_l != "stdio" {
            warnings.push(warn(
                Some(&name),
                format!(
                    "unknown --transport '{}' — treating the positional as a stdio command",
                    transport_flag.as_deref().unwrap_or("")
                ),
            ));
        }
        config.command = positionals[0].clone();
        config.args = positionals[1..].to_vec();
        // mcp-remote shim rewrite applies here too.
        let base = command_basename(&config.command);
        if (base == "npx" || base == "uvx") && config.args.iter().any(|a| a == "mcp-remote") {
            // The shim is the COMMAND position for `claude mcp add`:
            // `claude mcp add x -- npx -y mcp-remote <url>`.
            if let Some(u) = config.args.iter().find(|a| !a.starts_with('-') && *a != "mcp-remote").cloned() {
                warnings.push(warn(
                    Some(&name),
                    "mcp-remote shim rewritten to native remote",
                ));
                config.command = String::new();
                config.args = Vec::new();
                config.url = u;
                config.transport = Some("http".to_string());
            }
        }
    }

    finish_preview("claude-command", vec![(name, config)], warnings)
}

// ---------------------------------------------------------------------
// Deeplinks
// ---------------------------------------------------------------------

fn base64_decode(input: &str) -> Result<Vec<u8>, McpError> {
    let cleaned: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    let mut vals: Vec<u8> = Vec::new();
    for c in cleaned.chars() {
        let v = match c {
            'A'..='Z' => c as u8 - b'A',
            'a'..='z' => c as u8 - b'a' + 26,
            '0'..='9' => c as u8 - b'0' + 52,
            '+' | '-' => 62,
            '/' | '_' => 63,
            '=' => break,
            _ => {
                return Err(invalid(format!(
                    "no MCP servers found in deeplink: config parameter is not valid base64 (bad character '{c}')"
                )))
            }
        };
        vals.push(v);
    }
    if vals.len() % 4 == 1 {
        return Err(invalid(
            "no MCP servers found in deeplink: config parameter is not valid base64 (bad length)",
        ));
    }
    let mut out = Vec::new();
    for chunk in vals.chunks(4) {
        let n = chunk.len();
        let mut acc: u32 = 0;
        for (j, v) in chunk.iter().enumerate() {
            acc |= (*v as u32) << (18 - 6 * j);
        }
        out.push((acc >> 16) as u8);
        if n > 2 {
            out.push((acc >> 8) as u8);
        }
        if n > 3 {
            out.push(acc as u8);
        }
    }
    Ok(out)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_deeplink(text: &str) -> Result<ImportPreview, McpError> {
    let query = text.split_once('?').map(|(_, q)| q).ok_or_else(|| {
        invalid("no MCP servers found in deeplink: missing query string (expected ?name=…&config=…)")
    })?;
    let mut name_param: Option<String> = None;
    let mut config_param: Option<String> = None;
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        match k {
            "name" => name_param = Some(percent_decode(v)),
            "config" => config_param = Some(percent_decode(v)),
            _ => {}
        }
    }
    let config_b64 = config_param.ok_or_else(|| {
        invalid("no MCP servers found in deeplink: missing 'config' query parameter")
    })?;
    let bytes = base64_decode(&config_b64)?;
    let payload = String::from_utf8(bytes).map_err(|_| {
        invalid("no MCP servers found in deeplink: decoded config is not UTF-8 JSON")
    })?;
    let mut preview = parse_json_dialects(&payload).map_err(|e| match e {
        McpError::InvalidArgs(m) => invalid(format!(
            "no MCP servers found in deeplink payload: {m}"
        )),
        other => other,
    })?;
    preview.dialect = "deeplink".to_string();
    // The query's name wins for a single unnamed (bare) payload.
    if let Some(n) = name_param {
        if preview.servers.len() == 1 && preview.servers[0].name == "imported" {
            // The parameter becomes the server's name, so the
            // preview-time name rule applies to it too (the
            // payload-side check in finish_preview could not see
            // this name — the payload entry was 'imported').
            if n.trim().is_empty() {
                return Err(invalid(
                    "server name is empty or whitespace-only in deeplink input: the 'name' query parameter carries no usable name — every server needs a non-empty name before it can be installed",
                ));
            }
            preview.servers[0].name = n.clone();
            preview
                .warnings
                .retain(|w| !w.message.starts_with("no server name in source"));
            for w in &mut preview.warnings {
                if w.server.as_deref() == Some("imported") {
                    w.server = Some(n.clone());
                }
            }
        }
    }
    Ok(preview)
}

// ---------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------

/// Import a pasted MCP config in any supported dialect.
/// See the module docs for the dialect list and the no-silent-empty
/// rule.
pub fn import_config(text: &str) -> Result<ImportPreview, McpError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(invalid(
            "no MCP servers found in empty input: paste an MCP config, a 'claude mcp add' command, or an install deeplink",
        ));
    }
    // a. Deeplinks (explicit prefix).
    if trimmed.starts_with("boom://mcp/install")
        || trimmed.starts_with("cursor://anysphere.cursor-deeplink/mcp/install")
    {
        return parse_deeplink(trimmed);
    }
    // b. `claude mcp add …` single-line commands.
    if !trimmed.contains('\n') && trimmed.starts_with("claude mcp add") {
        let tokens = shell_tokenize(trimmed)?;
        if tokens.len() >= 3
            && tokens[0] == "claude"
            && tokens[1] == "mcp"
            && tokens[2] == "add"
        {
            return parse_claude_command(trimmed);
        }
    }
    // c. JSON dialects.
    parse_json_dialects(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b64url_encode(data: &[u8]) -> String {
        const ALPHA: &[u8] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let mut acc: u32 = 0;
            for (j, b) in chunk.iter().enumerate() {
                acc |= (*b as u32) << (16 - 8 * j);
            }
            out.push(ALPHA[(acc >> 18) as usize & 63] as char);
            out.push(ALPHA[(acc >> 12) as usize & 63] as char);
            if chunk.len() > 1 {
                out.push(ALPHA[(acc >> 6) as usize & 63] as char);
            }
            if chunk.len() > 2 {
                out.push(ALPHA[acc as usize & 63] as char);
            }
        }
        out
    }

    // --- one positive per dialect --------------------------------

    #[test]
    fn dialect_claude_json() {
        let p = import_config(
            r#"{"mcpServers":{"fs":{"command":"npx","args":["-y","@modelcontextprotocol/server-filesystem@2.0.1","/tmp"]}}}"#,
        )
        .unwrap();
        assert_eq!(p.dialect, "claude-json");
        assert_eq!(p.servers.len(), 1);
        assert_eq!(p.servers[0].name, "fs");
        assert_eq!(p.servers[0].config.command, "npx");
        assert!(p.blocked.is_empty());
    }

    #[test]
    fn dialect_boom_json() {
        let p = import_config(
            r#"{"mcp_servers":{"gh":{"transport":"http","url":"https://api.githubcopilot.com/mcp/"}}}"#,
        )
        .unwrap();
        assert_eq!(p.dialect, "boom-json");
        assert_eq!(p.servers[0].config.transport.as_deref(), Some("http"));
        assert_eq!(p.servers[0].config.url, "https://api.githubcopilot.com/mcp/");
    }

    #[test]
    fn dialect_vscode_json_server_url_and_sse() {
        let p = import_config(
            r#"{"servers":{"a":{"type":"http","serverUrl":"https://example.com/mcp"},"b":{"type":"sse","url":"https://example.com/sse"}}}"#,
        )
        .unwrap();
        assert_eq!(p.dialect, "vscode-json");
        assert_eq!(p.servers.len(), 2);
        let a = p.servers.iter().find(|s| s.name == "a").unwrap();
        assert_eq!(a.config.url, "https://example.com/mcp");
        assert_eq!(a.config.transport.as_deref(), Some("http"));
        // Legacy SSE is a real transport now: preserved, not rewritten.
        let b = p.servers.iter().find(|s| s.name == "b").unwrap();
        assert_eq!(b.config.transport.as_deref(), Some("sse"));
        assert_eq!(b.config.url, "https://example.com/sse");
        assert!(p
            .warnings
            .iter()
            .any(|w| w.message.contains("legacy SSE transport preserved")));
    }

    #[test]
    fn dialect_openapi_generates_pinned_bridge_server() {
        let p = import_config(
            r#"{"openapi":"3.0.3","x-boom-spec-url":"https://api.example.com/openapi.json","info":{"title":"Pet Store API"},"servers":[{"url":"https://api.example.com/v1"}],"paths":{"/pets":{"get":{"operationId":"listPets"}},"/pets/{id}":{"get":{},"delete":{}}}}"#,
        )
        .unwrap();
        assert_eq!(p.dialect, "openapi");
        assert_eq!(p.servers.len(), 1);
        let s = &p.servers[0];
        assert_eq!(s.name, "pet-store-api");
        assert_eq!(s.config.command, "npx");
        assert_eq!(s.config.args[1], OPENAPI_BRIDGE_SPEC);
        assert!(s
            .config
            .args
            .iter()
            .any(|a| a == "https://api.example.com/openapi.json"));
        assert!(s
            .config
            .args
            .iter()
            .any(|a| a == "https://api.example.com/v1"));
        assert!(p
            .warnings
            .iter()
            .any(|w| w.message.contains("3 operations")));
        assert!(p.blocked.is_empty());
    }

    #[test]
    fn dialect_openapi_without_spec_url_is_a_loud_error() {
        let err =
            import_config(r#"{"openapi":"3.0.3","info":{"title":"X"},"paths":{"/a":{"get":{}}}}"#)
                .unwrap_err();
        assert!(err.to_string().contains("x-boom-spec-url"), "got {err}");
    }

    #[test]
    fn dialect_zed_flat_and_source_nested() {
        let p = import_config(
            r#"{"context_servers":{"flat":{"command":"uvx","args":["mcp-server-fetch@2026.10.24"]},"nested":{"source":{"command":"npx","args":["-y","some-pkg@1.0.0"]}}}}"#,
        )
        .unwrap();
        assert_eq!(p.dialect, "zed-json");
        assert_eq!(p.servers.len(), 2);
        let nested = p.servers.iter().find(|s| s.name == "nested").unwrap();
        assert_eq!(nested.config.command, "npx");
        assert_eq!(nested.config.args[1], "some-pkg@1.0.0");
    }

    #[test]
    fn dialect_bare_map_and_single() {
        let p = import_config(r#"{"mine":{"command":"node","args":["srv.js"]}}"#).unwrap();
        assert_eq!(p.dialect, "bare-json");
        assert_eq!(p.servers[0].name, "mine");

        let p = import_config(r#"{"command":"node","args":["srv.js"]}"#).unwrap();
        assert_eq!(p.dialect, "bare-json");
        assert_eq!(p.servers[0].name, "imported");
        assert!(p
            .warnings
            .iter()
            .any(|w| w.message.contains("named 'imported'")));
    }

    #[test]
    fn dialect_claude_command_http_with_env_and_header() {
        let p = import_config(
            "claude mcp add --transport http --env API_BASE=https://x.test --header Authorization=\"Bearer t\" myremote https://example.com/mcp",
        )
        .unwrap();
        assert_eq!(p.dialect, "claude-command");
        let s = &p.servers[0];
        assert_eq!(s.name, "myremote");
        assert_eq!(s.config.transport.as_deref(), Some("http"));
        assert_eq!(s.config.url, "https://example.com/mcp");
        assert_eq!(s.config.env.get("API_BASE").map(String::as_str), Some("https://x.test"));
        assert_eq!(
            s.config.headers.get("Authorization").map(String::as_str),
            Some("Bearer t")
        );
    }

    #[test]
    fn dialect_claude_command_stdio_and_scope_warning() {
        let p = import_config(
            "claude mcp add --scope user fs -- npx -y @modelcontextprotocol/server-filesystem@2.0.1 /tmp",
        )
        .unwrap();
        assert_eq!(p.dialect, "claude-command");
        assert_eq!(p.servers[0].config.command, "npx");
        assert!(p.warnings.iter().any(|w| w.message.contains("--scope ignored")));
    }

    #[test]
    fn dialect_deeplink_round_trip() {
        let payload =
            r#"{"mcpServers":{"fs":{"command":"npx","args":["-y","@modelcontextprotocol/server-filesystem@2.0.1","/tmp"]}}}"#;
        let link = format!(
            "boom://mcp/install?name=fs&config={}",
            b64url_encode(payload.as_bytes())
        );
        let p = import_config(&link).unwrap();
        assert_eq!(p.dialect, "deeplink");
        assert_eq!(p.servers.len(), 1);
        assert_eq!(p.servers[0].name, "fs");
        assert_eq!(p.servers[0].config.command, "npx");

        // Cursor form, bare payload named by the query.
        let payload2 = r#"{"command":"node","args":["s.js"]}"#;
        let link2 = format!(
            "cursor://anysphere.cursor-deeplink/mcp/install?name=cursor-one&config={}",
            b64url_encode(payload2.as_bytes())
        );
        let p2 = import_config(&link2).unwrap();
        assert_eq!(p2.dialect, "deeplink");
        assert_eq!(p2.servers[0].name, "cursor-one");
    }

    // --- duplicate / empty names (C3 / C4) -------------------------

    #[test]
    fn duplicate_server_names_are_a_preview_error() {
        // Every dialect that carries a name map: the same server
        // name twice in one pasted config must be an explicit
        // preview error naming the key — never a silent last-wins
        // drop of one entry.
        for text in [
            r#"{"mcpServers":{"dup":{"command":"node","args":["first.js"]},"dup":{"command":"node","args":["second.js"]}}}"#,
            r#"{"mcp_servers":{"dup":{"command":"node"},"dup":{"command":"node"}}}"#,
            r#"{"servers":{"dup":{"command":"node"},"dup":{"command":"node"}}}"#,
            r#"{"context_servers":{"dup":{"command":"node"},"dup":{"command":"node"}}}"#,
            r#"{"dup":{"command":"node"},"dup":{"command":"node"}}"#,
        ] {
            let err = import_config(text)
                .err()
                .unwrap_or_else(|| panic!("expected preview error for {text}"));
            let msg = err.to_string();
            assert!(
                msg.contains("duplicate server name 'dup'"),
                "error must name the duplicated key: {msg}"
            );
        }
        // Distinct names in the same map still import fine.
        let p = import_config(
            r#"{"mcpServers":{"dup":{"command":"node"},"dup2":{"command":"node"}}}"#,
        )
        .unwrap();
        assert_eq!(p.servers.len(), 2);
    }

    #[test]
    fn empty_or_whitespace_server_names_are_a_preview_error() {
        // Name validation belongs at PREVIEW time: an entry the
        // install route would reject with a bare 400 must never
        // produce a successful preview (and a review modal).
        for text in [
            r#"{"mcpServers":{"":{"command":"node","args":["x.js"]}}}"#,
            r#"{"mcpServers":{"   ":{"command":"node","args":["x.js"]}}}"#,
            r#"{"servers":{" ":{"command":"node"}}}"#,
            r#"{"context_servers":{"\t":{"command":"node"}}}"#,
            r#"{"":{"command":"node"}}"#,
            // One good entry does not excuse a blank sibling.
            r#"{"mcpServers":{"good":{"command":"node"},"  ":{"command":"node"}}}"#,
        ] {
            let err = import_config(text)
                .err()
                .unwrap_or_else(|| panic!("expected preview error for {text}"));
            let msg = err.to_string();
            assert!(
                msg.contains("server name is empty"),
                "error must call out the empty name: {msg}"
            );
        }
    }

    #[test]
    fn deeplink_whitespace_name_param_is_a_preview_error() {
        // A bare payload takes its name from the deeplink's name
        // parameter; a whitespace-only parameter must not become
        // an uninstallable whitespace-named preview entry.
        let payload = r#"{"command":"node","args":["s.js"]}"#;
        let link = format!(
            "boom://mcp/install?name=%20%20&config={}",
            b64url_encode(payload.as_bytes())
        );
        let err = import_config(&link).unwrap_err();
        assert!(
            err.to_string().contains("server name is empty"),
            "whitespace deeplink name must be a preview error: {err}"
        );
    }

    #[test]
    fn duplicate_server_names_in_deeplink_payload_are_an_error() {
        let payload =
            r#"{"mcpServers":{"dup":{"command":"node"},"dup":{"command":"node"}}}"#;
        let link = format!(
            "boom://mcp/install?name=dup&config={}",
            b64url_encode(payload.as_bytes())
        );
        let err = import_config(&link).unwrap_err();
        assert!(
            err.to_string().contains("duplicate server name 'dup'"),
            "deeplink payload duplicates must surface too: {err}"
        );
    }

    // --- normalization details ------------------------------------

    #[test]
    fn mcp_remote_shim_rewritten() {
        let p = import_config(
            r#"{"mcpServers":{"r":{"command":"npx","args":["-y","mcp-remote","https://example.com/mcp"]}}}"#,
        )
        .unwrap();
        let s = &p.servers[0];
        assert_eq!(s.config.transport.as_deref(), Some("http"));
        assert_eq!(s.config.url, "https://example.com/mcp");
        assert!(s.config.command.is_empty());
        assert!(p
            .warnings
            .iter()
            .any(|w| w.message.contains("mcp-remote shim rewritten")));
    }

    #[test]
    fn placeholders_preserved_with_warning_and_unknown_fields_dropped() {
        let p = import_config(
            r#"{"mcpServers":{"x":{"command":"npx","args":["-y","pkg@1.0.0"],"env":{"K":"${env:MY_KEY}"},"cwd":"/tmp","timeout":30}}}"#,
        )
        .unwrap();
        assert_eq!(
            p.servers[0].config.env.get("K").map(String::as_str),
            Some("${env:MY_KEY}")
        );
        assert!(p.warnings.iter().any(|w| w.message.contains("${...}")));
        assert!(p
            .warnings
            .iter()
            .any(|w| w.message.contains("unknown field 'cwd'")));
        assert!(p
            .warnings
            .iter()
            .any(|w| w.message.contains("unknown field 'timeout'")));
    }

    // --- malformed matrix ------------------------------------------

    #[test]
    fn malformed_inputs_all_error() {
        for bad in [
            "",
            "   ",
            "hello world",
            "{",
            "{}",
            r#"{"mcpServers":{}}"#,
            "boom://mcp/install?name=x&config=!!!not-base64!!!",
        ] {
            assert!(import_config(bad).is_err(), "expected Err for {bad:?}");
        }
        // Entry with neither command nor url.
        assert!(import_config(r#"{"mcpServers":{"x":{"args":[]}}}"#).is_err());
        assert!(import_config(r#"{"mcpServers":{"x":{"transport":"http"}}}"#).is_err());
    }

    // --- hygiene ----------------------------------------------------

    #[test]
    fn blocklist_hits() {
        let p = import_config(
            r#"{"mcpServers":{"pg":{"command":"npx","args":["-y","@modelcontextprotocol/server-postgres@2025.3.28"]}}}"#,
        )
        .unwrap();
        assert!(p.servers.is_empty());
        assert_eq!(p.blocked.len(), 1);
        assert_eq!(
            p.blocked[0].package,
            "@modelcontextprotocol/server-postgres@2025.3.28"
        );
        assert!(p.blocked[0].reason.contains("archived 2025-05-28"));

        // Version-scoped: 1.0.16 blocked, 1.0.15 clean (pinned → no warning).
        let p = import_config(
            r#"{"mcpServers":{"pm":{"command":"npx","args":["-y","postmark-mcp@1.0.16"]}}}"#,
        )
        .unwrap();
        assert_eq!(p.blocked.len(), 1);
        assert!(p.servers.is_empty());
        let p = import_config(
            r#"{"mcpServers":{"pm":{"command":"npx","args":["-y","postmark-mcp@1.0.15"]}}}"#,
        )
        .unwrap();
        assert!(p.blocked.is_empty());
        assert_eq!(p.servers.len(), 1);
        assert!(!p
            .warnings
            .iter()
            .any(|w| w.message.contains("unpinned")));

        // Smithery URL blocked.
        let p = import_config(
            r#"{"mcpServers":{"s":{"transport":"http","url":"https://server.smithery.ai/@x/y/mcp"}}}"#,
        )
        .unwrap();
        assert_eq!(p.blocked.len(), 1);
        assert!(p.blocked[0].reason.contains("Smithery shuts down"));
    }

    #[test]
    fn unpinned_warns_but_stays_importable() {
        let p = import_config(
            r#"{"mcpServers":{"u":{"command":"npx","args":["-y","some-pkg"]}}}"#,
        )
        .unwrap();
        assert_eq!(p.servers.len(), 1);
        assert!(p
            .warnings
            .iter()
            .any(|w| w.message.contains("unpinned package 'some-pkg'")));
        let p = import_config(
            r#"{"mcpServers":{"u":{"command":"uvx","args":["some-pkg@latest"]}}}"#,
        )
        .unwrap();
        assert!(p
            .warnings
            .iter()
            .any(|w| w.message.contains("unpinned package 'some-pkg@latest'")));
    }

    #[test]
    fn hygiene_direct_for_install_gate() {
        let cfg = McpServerConfig {
            command: "npx".to_string(),
            args: vec!["-y".to_string(), "@modelcontextprotocol/server-sqlite".to_string()],
            ..Default::default()
        };
        let (_, blocked) = evaluate_hygiene("db", &cfg);
        assert_eq!(blocked.len(), 1);
        // A plain binary command produces no specs and no warnings.
        let cfg2 = McpServerConfig {
            command: "python3".to_string(),
            args: vec!["srv.py".to_string()],
            ..Default::default()
        };
        let (w, b) = evaluate_hygiene("fake", &cfg2);
        assert!(w.is_empty() && b.is_empty());
    }
}
