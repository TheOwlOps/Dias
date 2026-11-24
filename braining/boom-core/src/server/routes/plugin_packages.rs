//! Plugin package routes (`boom.plugin` manifests).
//!
//! A plugin package is a small JSON manifest hosted at a URL:
//!
//! ```json
//! {
//!   "format": "boom.plugin",
//!   "format_version": 1,
//!   "name": "memory-time",
//!   "version": "1.0.0",
//!   "license": "MIT",
//!   "description": "…",
//!   "author": "…",
//!   "mcp_servers": [{ "catalog_id": "memory" } | { "name": "x", "config": {…} }],
//!   "skills": [{ "source": "https://…/SKILL.md" }],
//!   "instructions": "extra system-prompt text for the bot"
//! }
//! ```
//!
//! - `POST /api/plugins/preview` `{url, bot_id}` → fetch +
//!   validate the manifest, then report every component with its
//!   own verdict (hygiene + CVE for MCP components, the staged
//!   skill scan for skills). Installs nothing.
//! - `POST /api/plugins/install` `{url, bot_id}` → re-runs ALL
//!   checks (the preview is never trusted): any MCP component
//!   Blocked → 403 / Unchecked → 409 for the whole package; then
//!   MCP servers are upserted + enabled for the bot, skills are
//!   staged + installed + enabled, `instructions` are appended
//!   to the bot's system prompt inside a marked block (reinstall
//!   replaces the block, never duplicates it), and a record is
//!   appended to `$BOOM_HOME/plugin-installs.json`.
//!
//! Manifest fetch: https only, ≤256 KB, 10 s timeout — with one
//! deliberate exception: loopback hosts (127.0.0.1 / localhost /
//! ::1) may use plain http so a package can be served locally
//! (dev + drill rigs). Unknown fields fail the parse at every
//! level (`deny_unknown_fields`), `license` is mandatory, and
//! `version` must be semver — the same discipline as bot
//! packages (`routes::bot_catalog`).

use axum::{extract::State, Json};
use serde::Deserialize;
use serde_json::{json, Value};

use boom_mcp::McpServerConfig;

use super::super::{state::AppState, ApiError, JsonBody};
use super::mcp::{cve_warnings_summary, install_gate_hygiene, strict_cve_error};
use crate::tools::bot_skills::{
    bundle_from_text, fetch_bundles, install_staged, parse_skill_source,
    set_custom_skill_enabled, source_label, stage_preview,
};

const MAX_MANIFEST_BYTES: usize = 256 * 1024;

// ---------------------------------------------------------------------
// Manifest shape
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginManifest {
    pub format: String,
    pub format_version: u32,
    pub name: String,
    pub version: String,
    pub license: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub mcp_servers: Vec<PluginMcpComponent>,
    #[serde(default)]
    pub skills: Vec<PluginSkillComponent>,
    #[serde(default)]
    pub instructions: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginMcpComponent {
    #[serde(default)]
    pub catalog_id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub config: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginSkillComponent {
    pub source: String,
}

/// Parse + validate a manifest document. Pure (no IO) so route
/// tests can drive it with fixtures.
pub fn parse_manifest(text: &str) -> Result<PluginManifest, String> {
    let manifest: PluginManifest =
        serde_json::from_str(text).map_err(|e| format!("manifest does not parse: {e}"))?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

pub fn validate_manifest(m: &PluginManifest) -> Result<(), String> {
    if m.format != "boom.plugin" {
        return Err(format!(
            "manifest format must be \"boom.plugin\", got \"{}\"",
            m.format
        ));
    }
    if m.format_version != 1 {
        return Err(format!(
            "unsupported format_version {} (this Boom reads 1)",
            m.format_version
        ));
    }
    if m.name.trim().is_empty() {
        return Err("manifest name is required".to_string());
    }
    if super::bot_catalog::parse_semver(&m.version).is_none() {
        return Err(format!(
            "version '{}' is not semver (want e.g. 1.0.0)",
            m.version
        ));
    }
    if m.license.trim().is_empty() {
        return Err("license is required".to_string());
    }
    for c in &m.mcp_servers {
        let has_catalog = c.catalog_id.as_deref().map(|s| !s.trim().is_empty()) == Some(true);
        let has_inline = c.name.is_some() && c.config.is_some();
        if has_catalog == has_inline {
            return Err(
                "each mcp_servers entry needs exactly one of {catalog_id} or {name, config}"
                    .to_string(),
            );
        }
    }
    for s in &m.skills {
        if s.source.trim().is_empty() {
            return Err("each skills entry needs a non-empty source".to_string());
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------
// Manifest fetch
// ---------------------------------------------------------------------

/// Loopback hosts may serve a manifest over plain http (local
/// dev / drill rigs); everything else must be https.
fn manifest_url_allowed(url: &str) -> bool {
    if url.starts_with("https://") {
        return true;
    }
    if let Some(rest) = url.strip_prefix("http://") {
        let host = rest
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("")
            .rsplit('@')
            .next()
            .unwrap_or("");
        let host = if let Some(bracketed) = host.strip_prefix('[') {
            bracketed.split(']').next().unwrap_or("")
        } else {
            host.split(':').next().unwrap_or("")
        };
        return matches!(host, "127.0.0.1" | "localhost" | "::1");
    }
    false
}

async fn fetch_manifest(url: &str) -> Result<PluginManifest, ApiError> {
    if !manifest_url_allowed(url) {
        return Err(ApiError::bad_request(
            "plugin manifest URL must be https (http is allowed only for loopback hosts)",
        ));
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| ApiError::bad_request(format!("manifest fetch client: {e}")))?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| ApiError::bad_request(format!("manifest fetch failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(ApiError::bad_request(format!(
            "manifest fetch failed: HTTP {}",
            resp.status()
        )));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| ApiError::bad_request(format!("manifest fetch failed: {e}")))?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(ApiError::bad_request(format!(
            "manifest too large: {} bytes (cap {MAX_MANIFEST_BYTES})",
            bytes.len()
        )));
    }
    let text = String::from_utf8(bytes.to_vec())
        .map_err(|_| ApiError::bad_request("manifest is not UTF-8"))?;
    parse_manifest(&text).map_err(ApiError::bad_request)
}

// ---------------------------------------------------------------------
// Component resolution + checks
// ---------------------------------------------------------------------

/// One resolved MCP component: the server name + runnable config.
struct ResolvedMcp {
    name: String,
    config: McpServerConfig,
}

fn resolve_mcp_component(c: &PluginMcpComponent) -> Result<ResolvedMcp, String> {
    if let Some(id) = &c.catalog_id {
        let effective = boom_mcp::catalog::effective_catalog();
        let served = boom_mcp::catalog::served_catalog(&effective);
        let entry = served
            .entries
            .iter()
            .find(|e| &e.id == id)
            .ok_or_else(|| format!("catalog entry not found: '{id}'"))?;
        let cfg = if !entry.config_template.command.is_empty()
            || !entry.config_template.url.is_empty()
        {
            entry.config_template.clone()
        } else {
            entry
                .derived_config()
                .ok_or_else(|| format!("catalog entry '{id}' has no runnable config"))?
        };
        return Ok(ResolvedMcp {
            name: entry.name.clone(),
            config: cfg,
        });
    }
    let name = c.name.clone().unwrap_or_default();
    let cfg_value = c.config.clone().unwrap_or(Value::Null);
    let cfg: McpServerConfig = serde_json::from_value(cfg_value)
        .map_err(|e| format!("mcp component '{name}': config does not parse: {e}"))?;
    Ok(ResolvedMcp { name, config: cfg })
}

/// The pure gate over resolved MCP components: hygiene for all,
/// then the caller-supplied CVE verdicts. Blocked (hygiene or
/// CVE) / Unchecked (CVE) stop the whole package — split out so
/// tests can pin the policy with fixture verdicts, no network.
fn gate_components(
    resolved: &[ResolvedMcp],
    cves: &[boom_mcp::osv::CveCheck],
) -> Result<Vec<String>, ApiError> {
    let mut warnings = Vec::new();
    for r in resolved {
        warnings.extend(install_gate_hygiene(&r.name, &r.config)?);
    }
    for cve in cves {
        if let Some(err) = strict_cve_error(cve) {
            return Err(err);
        }
        if let boom_mcp::osv::CveCheck::Warnings { findings } = cve {
            warnings.push(cve_warnings_summary(findings));
        }
    }
    Ok(warnings)
}

async fn check_components(
    manifest: &PluginManifest,
) -> Result<(Vec<ResolvedMcp>, Vec<boom_mcp::osv::CveCheck>), ApiError> {
    let mut resolved = Vec::new();
    for c in &manifest.mcp_servers {
        resolved.push(resolve_mcp_component(c).map_err(ApiError::bad_request)?);
    }
    let mut cves = Vec::new();
    for r in &resolved {
        cves.push(boom_mcp::osv::check_config_cve(&r.config).await);
    }
    Ok((resolved, cves))
}

// ---------------------------------------------------------------------
// Instructions block
// ---------------------------------------------------------------------

/// Append `instructions` to a bot system prompt inside the
/// package's marked block. Reinstalling the same package
/// REPLACES its block (matched by the exact marker line), so the
/// prompt never accumulates duplicates. Pure — unit-tested.
pub fn apply_instructions(prompt: &str, name: &str, version: &str, instructions: &str) -> String {
    let marker = format!("<!-- boom-plugin:{name}@");
    let block = format!(
        "<!-- boom-plugin:{name}@{version} -->\n{}",
        instructions.trim()
    );
    if let Some(start) = prompt.find(&marker) {
        // The block runs to the next plugin block or end of prompt.
        let rest = &prompt[start..];
        let end = rest[marker.len()..]
            .find("<!-- boom-plugin:")
            .map(|i| start + marker.len() + i)
            .unwrap_or(prompt.len());
        let mut out = String::with_capacity(prompt.len() + block.len());
        out.push_str(prompt[..start].trim_end());
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&block);
        let tail = prompt[end..].trim_start_matches(['\n', '\r']);
        if !tail.is_empty() {
            out.push_str("\n\n");
            out.push_str(tail);
        }
        out
    } else if prompt.trim().is_empty() {
        block
    } else {
        format!("{}\n\n{block}", prompt.trim_end())
    }
}

// ---------------------------------------------------------------------
// Install record
// ---------------------------------------------------------------------

fn append_install_record(
    home: &std::path::Path,
    record: Value,
) -> Result<(), ApiError> {
    let path = home.join("plugin-installs.json");
    let mut records: Vec<Value> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    records.push(record);
    let text = serde_json::to_string_pretty(&records).unwrap_or_default();
    std::fs::write(&path, text).map_err(|e| {
        ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to write plugin-installs.json: {e}"),
        )
    })?;
    Ok(())
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------

fn require_bot(state: &AppState, id: &str) -> Result<(), ApiError> {
    if state.storage.get_bot(id).is_none() {
        return Err(ApiError::not_found(format!("unknown bot: {id}")));
    }
    Ok(())
}

fn body_url_bot(body: &serde_json::Map<String, Value>) -> Result<(String, String), ApiError> {
    let url = body
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if url.is_empty() {
        return Err(ApiError::bad_request("url is required"));
    }
    let bot_id = body
        .get("bot_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if bot_id.is_empty() {
        return Err(ApiError::bad_request("bot_id is required"));
    }
    Ok((url, bot_id))
}

/// Stage one skill source for preview purposes; returns the
/// staged candidate names + rejected descriptions. Staging is
/// the same directory the install path consumes, so preview →
/// install reuses it (install re-stages anyway; see handler).
async fn stage_skill(
    bot_id: &str,
    source_url: &str,
) -> Result<crate::tools::bot_skills::PreviewOutcome, ApiError> {
    // Loopback exception, mirroring the manifest fetch rule: the
    // shared skill parser refuses plain http for remote hosts (the
    // fetch would go in the clear), but a loopback URL never
    // leaves this machine, so a locally served SKILL.md is
    // fetched directly and staged through the exact same
    // validate + shield pipeline (`bundle_from_text` is the
    // pasted-text path of the staged flow).
    if source_url.starts_with("http://")
        && manifest_url_allowed(source_url)
        && source_url.ends_with("/SKILL.md")
    {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .map_err(|e| ApiError::bad_request(format!("skill fetch client: {e}")))?;
        let text = client
            .get(source_url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| ApiError::bad_request(format!("skill fetch failed: {e}")))?
            .text()
            .await
            .map_err(|e| ApiError::bad_request(format!("skill fetch failed: {e}")))?;
        let shield = crate::security::secret_shield::shield();
        return Ok(stage_preview(
            bot_id,
            vec![bundle_from_text(&text)],
            source_url,
            &shield,
        ));
    }
    let source = parse_skill_source(source_url).map_err(ApiError::bad_request)?;
    let label = source_label(&source);
    let bundles = fetch_bundles(&source)
        .await
        .map_err(ApiError::bad_request)?;
    if bundles.is_empty() {
        return Err(ApiError::bad_request(format!(
            "skill source '{source_url}' holds no SKILL.md"
        )));
    }
    let shield = crate::security::secret_shield::shield();
    Ok(stage_preview(bot_id, bundles, &label, &shield))
}

fn manifest_header(manifest: &PluginManifest) -> Value {
    json!({
        "name": manifest.name,
        "version": manifest.version,
        "license": manifest.license,
        "description": manifest.description,
        "author": manifest.author,
        "instructions": manifest.instructions,
    })
}

/// `POST /api/plugins/preview` — see module docs.
pub async fn preview_plugin_package(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let (url, bot_id) = body_url_bot(&body)?;
    require_bot(&state, &bot_id)?;
    let manifest = fetch_manifest(&url).await?;
    let (resolved, cves) = check_components(&manifest).await?;
    let mut components: Vec<Value> = Vec::new();
    for (r, cve) in resolved.iter().zip(cves.iter()) {
        let hygiene = install_gate_hygiene(&r.name, &r.config);
        components.push(json!({
            "name": r.name,
            "kind": "mcp",
            "verdict": if hygiene.is_err() || cve.is_blocked() { "blocked" } else { "ok" },
            "detail": hygiene.err().map(|e| e.message().to_string()),
            "cve": serde_json::to_value(cve).unwrap_or(Value::Null),
        }));
    }
    for s in &manifest.skills {
        match stage_skill(&bot_id, &s.source).await {
            Ok(outcome) => {
                for cand in &outcome.candidates {
                    components.push(json!({
                        "name": cand.name,
                        "kind": "skill",
                        "verdict": "ok",
                        "detail": cand.description,
                    }));
                }
                for rej in &outcome.rejected {
                    components.push(json!({
                        "name": rej.name.clone().unwrap_or_else(|| s.source.clone()),
                        "kind": "skill",
                        "verdict": "rejected",
                        "detail": rej.errors.join("; "),
                    }));
                }
            }
            Err(e) => components.push(json!({
                "name": s.source,
                "kind": "skill",
                "verdict": "rejected",
                "detail": e.message(),
            })),
        }
    }
    if let Some(instructions) = &manifest.instructions {
        components.push(json!({
            "name": format!("{} instructions", manifest.name),
            "kind": "instructions",
            "verdict": "ok",
            "detail": instructions,
        }));
    }
    let mut out = manifest_header(&manifest);
    out["components"] = Value::Array(components);
    Ok(Json(out))
}

/// `POST /api/plugins/install` — see module docs. Re-checks
/// everything; the preview is never trusted.
pub async fn install_plugin_package(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let (url, bot_id) = body_url_bot(&body)?;
    require_bot(&state, &bot_id)?;
    let manifest = fetch_manifest(&url).await?;
    let (mut resolved, cves) = check_components(&manifest).await?;
    // Whole-package gate BEFORE anything is written.
    let _warnings = gate_components(&resolved, &cves)?;

    let mut components: Vec<Value> = Vec::new();
    let mut component_names: Vec<String> = Vec::new();

    // Stage every skill FIRST: a rejected skill aborts the whole
    // package before any MCP config is written.
    let mut staged_skills = Vec::new();
    for s in &manifest.skills {
        let outcome = stage_skill(&bot_id, &s.source).await?;
        if outcome.candidates.is_empty() {
            let reasons: Vec<String> = outcome
                .rejected
                .iter()
                .map(|r| r.errors.join("; "))
                .collect();
            return Err(ApiError::bad_request(format!(
                "skill source '{}' was rejected: {}",
                s.source,
                reasons.join(" | ")
            )));
        }
        staged_skills.push(outcome);
    }

    // MCP components: upsert + enable for the bot (1-click rules).
    for r in resolved.iter_mut() {
        r.config.disabled = false;
        state
            .mcp
            .upsert_server(&r.name, r.config.clone())
            .await
            .map_err(|e| {
                ApiError::new(
                    axum::http::StatusCode::BAD_GATEWAY,
                    format!("mcp: {e}"),
                )
            })?;
        super::mcp::enable_server_for_bot(&state, &r.name, &bot_id)?;
        component_names.push(format!("mcp:{}", r.name));
        components.push(json!({
            "name": r.name,
            "kind": "mcp",
            "verdict": "installed",
        }));
    }

    // Skill components: install + enable what was staged above.
    for (s, outcome) in manifest.skills.iter().zip(staged_skills.iter()) {
        let preview_id = outcome.preview_id.clone().ok_or_else(|| {
            ApiError::bad_request(format!("skill source '{}' staged nothing", s.source))
        })?;
        for cand in &outcome.candidates {
            install_staged(&bot_id, &preview_id, &cand.name).map_err(|e| {
                ApiError::bad_request(e.to_string())
            })?;
            set_custom_skill_enabled(&bot_id, &cand.name, true).map_err(|e| {
                ApiError::bad_request(e.to_string())
            })?;
            component_names.push(format!("skill:{}", cand.name));
            components.push(json!({
                "name": cand.name,
                "kind": "skill",
                "verdict": "installed",
            }));
        }
    }

    // Instructions: marked block in the bot's system prompt.
    if let Some(instructions) = &manifest.instructions {
        let bot = state
            .storage
            .get_bot(&bot_id)
            .ok_or_else(|| ApiError::not_found(format!("unknown bot: {bot_id}")))?;
        let new_prompt = apply_instructions(
            &bot.system_prompt,
            &manifest.name,
            &manifest.version,
            instructions,
        );
        let mut patch = serde_json::Map::new();
        patch.insert("system_prompt".to_string(), Value::String(new_prompt));
        state
            .storage
            .update_bot(&bot_id, &patch)
            .map_err(super::mcp::storage_api_error)?;
        component_names.push("instructions".to_string());
        components.push(json!({
            "name": format!("{} instructions", manifest.name),
            "kind": "instructions",
            "verdict": "installed",
        }));
    }

    append_install_record(
        &super::super::state::boom_home_dir(),
        json!({
            "name": manifest.name,
            "version": manifest.version,
            "source_url": url,
            "bot_id": bot_id,
            "components": component_names,
            "installed_at": now_secs(),
        }),
    )?;
    crate::security::refresh_shield();

    let mut out = manifest_header(&manifest);
    out["ok"] = json!(true);
    out["components"] = Value::Array(components);
    Ok(Json(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"{
        "format": "boom.plugin",
        "format_version": 1,
        "name": "demo",
        "version": "1.0.0",
        "license": "MIT",
        "mcp_servers": [{ "catalog_id": "memory" }],
        "skills": [{ "source": "https://example.com/SKILL.md" }],
        "instructions": "Be helpful."
    }"#;

    #[test]
    fn manifest_parses_and_validates() {
        let m = parse_manifest(GOOD).unwrap();
        assert_eq!(m.name, "demo");
        assert_eq!(m.mcp_servers.len(), 1);
        assert_eq!(m.skills.len(), 1);
    }

    #[test]
    fn manifest_unknown_field_fails() {
        let bad = GOOD.replace(
            "\"license\": \"MIT\"",
            "\"license\": \"MIT\", \"surprise\": 1",
        );
        assert!(parse_manifest(&bad).is_err());
        // Unknown field in a nested component also fails.
        let bad = GOOD.replace(
            "{ \"catalog_id\": \"memory\" }",
            "{ \"catalog_id\": \"memory\", \"x\": 1 }",
        );
        assert!(parse_manifest(&bad).is_err());
    }

    #[test]
    fn manifest_missing_license_fails() {
        let bad = GOOD.replace("\"license\": \"MIT\",\n        ", "");
        assert!(parse_manifest(&bad).is_err());
        let empty = GOOD.replace("\"MIT\"", "\"\"");
        assert!(parse_manifest(&empty).is_err());
    }

    #[test]
    fn manifest_bad_semver_fails() {
        let bad = GOOD.replace("\"1.0.0\"", "\"latest\"");
        assert!(parse_manifest(&bad).is_err());
        let bad = GOOD.replace("\"1.0.0\"", "\"1.0\"");
        assert!(parse_manifest(&bad).is_err());
    }

    #[test]
    fn manifest_mcp_component_needs_exactly_one_form() {
        let both = GOOD.replace(
            "{ \"catalog_id\": \"memory\" }",
            "{ \"catalog_id\": \"memory\", \"name\": \"x\", \"config\": {} }",
        );
        assert!(parse_manifest(&both).is_err());
        let neither = GOOD.replace("{ \"catalog_id\": \"memory\" }", "{}");
        assert!(parse_manifest(&neither).is_err());
    }

    #[test]
    fn gate_blocks_package_with_cve_blocked_component() {
        // Fixture verdicts only — no OSV call in unit tests.
        use boom_mcp::osv::{CveBand, CveCheck, CveFinding};
        let resolved = vec![ResolvedMcp {
            name: "lodash".to_string(),
            config: serde_json::from_value(json!({
                "command": "npx", "args": ["-y", "lodash@4.17.20"]
            }))
            .unwrap(),
        }];
        let cves = vec![CveCheck::Blocked {
            findings: vec![CveFinding {
                id: "CVE-2021-23337".to_string(),
                summary: "command injection".to_string(),
                band: CveBand::High,
                cvss: None,
                fixed_version: Some("4.17.21".to_string()),
            }],
        }];
        let err = gate_components(&resolved, &cves).unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::FORBIDDEN);
        // Unchecked also stops the package (409).
        let cves = vec![CveCheck::Unchecked {
            reason: "offline".to_string(),
        }];
        let err = gate_components(&resolved, &cves).unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::CONFLICT);
        // Clean passes.
        let cves = vec![CveCheck::Clean];
        assert!(gate_components(&resolved, &cves).is_ok());
    }

    #[test]
    fn gate_blocks_hygiene_blocked_component() {
        let resolved = vec![ResolvedMcp {
            name: "pg".to_string(),
            config: serde_json::from_value(json!({
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-postgres@2025.3.28"]
            }))
            .unwrap(),
        }];
        let err = gate_components(&resolved, &[boom_mcp::osv::CveCheck::Clean]).unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::FORBIDDEN);
    }

    #[test]
    fn instructions_append_then_replace_without_duplication() {
        let p = apply_instructions("Base prompt.", "demo", "1.0.0", "Do X.");
        assert!(p.starts_with("Base prompt."));
        assert!(p.contains("<!-- boom-plugin:demo@1.0.0 -->"));
        assert!(p.contains("Do X."));
        // Reinstall with a new version + text replaces the block.
        let p2 = apply_instructions(&p, "demo", "1.1.0", "Do Y.");
        assert_eq!(p2.matches("boom-plugin:demo@").count(), 1);
        assert!(p2.contains("<!-- boom-plugin:demo@1.1.0 -->"));
        assert!(p2.contains("Do Y."));
        assert!(!p2.contains("Do X."));
        // A second, different package appends alongside.
        let p3 = apply_instructions(&p2, "other", "2.0.0", "Other text.");
        assert_eq!(p3.matches("<!-- boom-plugin:").count(), 2);
        assert!(p3.contains("Do Y."));
        assert!(p3.contains("Other text."));
        // Empty prompt gets just the block.
        let p4 = apply_instructions("", "demo", "1.0.0", "Do X.");
        assert!(p4.starts_with("<!-- boom-plugin:demo@1.0.0 -->"));
    }

    #[test]
    fn manifest_url_policy_https_or_loopback_only() {
        assert!(manifest_url_allowed("https://example.com/p.json"));
        assert!(manifest_url_allowed("http://127.0.0.1:8901/p.json"));
        assert!(manifest_url_allowed("http://localhost:8901/p.json"));
        assert!(manifest_url_allowed("http://[::1]:8901/p.json"));
        assert!(!manifest_url_allowed("http://example.com/p.json"));
        assert!(!manifest_url_allowed("http://127.0.0.1.evil.com/p.json"));
        assert!(!manifest_url_allowed("ftp://127.0.0.1/p.json"));
    }
}
