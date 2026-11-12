//! Remote MCP catalog: fetch the first-party `BoomMarketplace`
//! catalog at runtime, validate it, cache the last-good payloads,
//! and install the result as the effective catalog
//! ([`crate::catalog::effective_catalog`]).
//!
//! Safety invariants:
//! - The embedded catalog is the floor. A failed, malformed,
//!   oversize or wrong-version remote payload NEVER empties or
//!   breaks the marketplace — the current effective catalog stays.
//! - The effective blocklist is `embedded ∪ remote`, computed
//!   structurally ([`crate::catalog::union_blocklist`]): remote
//!   data can add rules but can never remove an embedded one.
//! - Remote entries are served only if they pass per-entry
//!   validation: non-empty id/name, no duplicate id, no blocklist
//!   hit from their (non-empty) install template, and an
//!   exact-pinned package spec — `@latest`, unpinned and range
//!   specs are dropped, not served.
//!
//! Unknown fields in remote payloads are ignored on purpose
//! (serde default): other workstreams may add optional entry
//! fields (e.g. an `install` hint) without breaking this parser.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};

use crate::catalog::{
    effective_catalog, embedded_blocklist, install_effective_catalog, union_blocklist,
    Blocklist, Catalog, CatalogEntry, CatalogSource,
};
use crate::import::{
    evaluate_hygiene_with_blocklist, package_specs_with_blocklist, parse_package_spec,
};

/// Default first-party catalog location (the `BoomMarketplace`
/// repo's `main` branch, raw).
pub const DEFAULT_CATALOG_BASE_URL: &str =
    "https://raw.githubusercontent.com/TheOwlOps/BoomMarketplace/main";

/// Env override for the catalog base URL (tests point this at a
/// local fixture server).
pub const CATALOG_BASE_URL_ENV: &str = "BOOM_CATALOG_BASE_URL";

/// Cache file name under `$BOOM_HOME`.
pub const CACHE_FILE_NAME: &str = "mcp-catalog-cache.json";

const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// Per-file payload cap (marketplace.json and blocklist.json are
/// each bounded independently). Raised 2 MiB → 16 MiB for the
/// grown catalog: the shipped 24-entry marketplace.json is
/// 18,141 bytes (~756 bytes/entry at file level), so ~224 entries
/// project to ≈170 KiB — 16 MiB is ~94× that projection (and
/// still >10× headroom even if entries grow 10× richer), while
/// remaining a hard bound on a hostile or absurd payload.
const MAX_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;

/// Coarse bound on the on-disk cache FILE, which wraps up to two
/// already-capped payloads as JSON strings (escaping inflates
/// them). Checked before the file is read into memory; the exact
/// per-payload cap is re-enforced by the parsers on every load.
const MAX_CACHE_FILE_BYTES: u64 = 3 * MAX_PAYLOAD_BYTES as u64;

/// The catalog base URL in effect: `$BOOM_CATALOG_BASE_URL` when
/// set (and non-empty), else [`DEFAULT_CATALOG_BASE_URL`].
pub fn catalog_base_url() -> String {
    match std::env::var(CATALOG_BASE_URL_ENV) {
        Ok(v) if !v.trim().is_empty() => v.trim().trim_end_matches('/').to_string(),
        _ => DEFAULT_CATALOG_BASE_URL.to_string(),
    }
}

/// Outcome of one [`refresh`] attempt.
#[derive(Clone, Debug, Serialize)]
pub struct RefreshReport {
    /// True when at least one remote payload was validated and
    /// applied.
    pub ok: bool,
    /// Provenance of the effective catalog after the attempt
    /// (`"embedded"` / `"cache"` / `"remote"`).
    pub source: String,
    /// Number of entries in the effective catalog after the attempt.
    pub entries: usize,
    pub marketplace_ok: bool,
    pub blocklist_ok: bool,
    /// Ids (or positions) of remote entries dropped by validation,
    /// with the reason appended.
    pub dropped: Vec<String>,
    pub errors: Vec<String>,
}

/// The on-disk last-good cache: the RAW remote payloads, kept
/// verbatim so a later boot can re-validate and reinstall them
/// without any network.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogCacheFile {
    /// Unix seconds at fetch time (string, for format stability).
    pub fetched_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marketplace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocklist: Option<String>,
}

pub fn cache_path(boom_home: &Path) -> PathBuf {
    boom_home.join(CACHE_FILE_NAME)
}

fn now_unix_string() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

/// Persist last-good raw payloads atomically-ish (write a temp
/// file in the same directory, then rename over the cache).
pub fn save_catalog_cache(
    boom_home: &Path,
    marketplace: Option<&str>,
    blocklist: Option<&str>,
) -> std::io::Result<()> {
    std::fs::create_dir_all(boom_home)?;
    let file = CatalogCacheFile {
        fetched_at: now_unix_string(),
        marketplace: marketplace.map(str::to_string),
        blocklist: blocklist.map(str::to_string),
    };
    let text = serde_json::to_string_pretty(&file)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let tmp = boom_home.join(format!("{CACHE_FILE_NAME}.tmp"));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, cache_path(boom_home))
}

/// Read the cache file, if present and structurally parseable.
/// (Payload validation happens separately, in
/// [`validate_payloads`].)
pub fn read_catalog_cache(boom_home: &Path) -> Option<CatalogCacheFile> {
    // Bound the read itself: an absurd cache file is treated as
    // no cache, never loaded into memory wholesale.
    let meta = std::fs::metadata(cache_path(boom_home)).ok()?;
    if meta.len() > MAX_CACHE_FILE_BYTES {
        eprintln!(
            "[boom-mcp] catalog: ignoring oversize cache file in {} ({} bytes, cap {MAX_CACHE_FILE_BYTES})",
            boom_home.display(),
            meta.len()
        );
        return None;
    }
    let text = std::fs::read_to_string(cache_path(boom_home)).ok()?;
    serde_json::from_str(&text).ok()
}

// ---------------------------------------------------------------------
// Validation (pure — no global state is touched here)
// ---------------------------------------------------------------------

/// Enforce the per-payload size cap. Applied by BOTH parsers so
/// every load path (live fetch — already bounded in `fetch_text` —
/// and the last-good cache load) refuses an oversize payload the
/// same way.
fn check_payload_size(kind: &str, raw: &str) -> Result<(), String> {
    if raw.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "{kind} payload too large: {} bytes (cap {MAX_PAYLOAD_BYTES})",
            raw.len()
        ));
    }
    Ok(())
}

/// Parse a remote `marketplace.json` payload. The whole payload
/// is rejected unless it parses as the catalog document shape
/// and carries `version == 1`.
pub fn parse_marketplace_payload(raw: &str) -> Result<Catalog, String> {
    check_payload_size("marketplace", raw)?;
    let parsed: Catalog = serde_json::from_str(raw)
        .map_err(|e| format!("marketplace payload does not parse: {e}"))?;
    if parsed.version != 1 {
        return Err(format!(
            "marketplace payload version {} is not supported (expected 1)",
            parsed.version
        ));
    }
    Ok(parsed)
}

/// Parse a remote `blocklist.json` payload (`{packages,
/// url_patterns}`; unknown keys such as `version` are ignored).
pub fn parse_blocklist_payload(raw: &str) -> Result<Blocklist, String> {
    check_payload_size("blocklist", raw)?;
    serde_json::from_str(raw)
        .map_err(|e| format!("blocklist payload does not parse: {e}"))
}

/// True when a package spec carries `@latest` or a range-style
/// version (`^ ~ > < * |` or a ` - ` range separator): remote
/// catalog templates must be exact-pinned.
fn spec_is_not_exact_pinned(spec: &str) -> bool {
    if spec.contains("@latest") || spec.contains(" - ") {
        return true;
    }
    let (_, version) = parse_package_spec(spec);
    match version {
        None => true, // unpinned; hygiene also warns, kept for clarity
        Some(v) => {
            v.is_empty()
                || v == "latest"
                || v.chars().any(|c| matches!(c, '^' | '~' | '>' | '<' | '*' | '|'))
                || v.contains(" - ")
        }
    }
}

/// Validate remote entries against a (union) blocklist, dropping
/// poisoned ones. Returns `(kept, dropped)` where each dropped
/// entry is described as `"<id>: <reason>"`.
pub fn validate_remote_entries(
    entries: Vec<CatalogEntry>,
    blocklist: &Blocklist,
) -> (Vec<CatalogEntry>, Vec<String>) {
    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    for entry in entries {
        let label = if entry.id.trim().is_empty() {
            "<no id>".to_string()
        } else {
            entry.id.clone()
        };
        if entry.id.trim().is_empty() || entry.name.trim().is_empty() {
            dropped.push(format!("{label}: empty id or name"));
            continue;
        }
        if !seen_ids.insert(entry.id.clone()) {
            dropped.push(format!("{label}: duplicate id"));
            continue;
        }
        // Judge the template that would actually be SERVED:
        // the file template when non-empty, else the config
        // derived from the entry's install hint (Workstream 2) —
        // a poisoned hint must not slip through by hiding behind
        // an empty file template.
        let template = entry.effective_template();
        let template_nonempty = !template.command.is_empty() || !template.url.is_empty();
        if template_nonempty {
            let (warnings, blocked) = evaluate_hygiene_with_blocklist(
                &entry.name,
                &template,
                &blocklist.packages,
                &blocklist.url_patterns,
            );
            if !blocked.is_empty() {
                dropped.push(format!(
                    "{label}: template hits blocklist ({})",
                    blocked[0].package
                ));
                continue;
            }
            if warnings.iter().any(|w| w.message.contains("unpinned package")) {
                dropped.push(format!("{label}: template is unpinned"));
                continue;
            }
            let specs = package_specs_with_blocklist(&template, &blocklist.packages);
            if let Some(spec) = specs.iter().find(|s| spec_is_not_exact_pinned(s)) {
                dropped.push(format!(
                    "{label}: template spec '{spec}' is not exact-pinned"
                ));
                continue;
            }
        }
        kept.push(entry);
    }
    (kept, dropped)
}

/// A fully validated remote state, ready to install.
#[derive(Clone, Debug)]
pub struct ValidatedRemote {
    /// Validated entries when a marketplace payload was present.
    pub entries: Option<Vec<CatalogEntry>>,
    pub version: Option<u32>,
    pub registry_synced_at: Option<String>,
    /// `embedded ∪ remote` when a blocklist payload was present.
    pub blocklist: Option<Blocklist>,
    pub dropped: Vec<String>,
}

/// Validate a (marketplace, blocklist) payload pair. Either side
/// may be absent. Any present-but-invalid payload fails the whole
/// call — callers that need per-file independence (the live
/// refresh) parse the sides separately instead.
pub fn validate_payloads(
    marketplace_raw: Option<&str>,
    blocklist_raw: Option<&str>,
) -> Result<ValidatedRemote, String> {
    let remote_blocklist = match blocklist_raw {
        Some(raw) => Some(parse_blocklist_payload(raw)?),
        None => None,
    };
    let union = match &remote_blocklist {
        Some(remote) => union_blocklist(&embedded_blocklist(), remote),
        None => embedded_blocklist(),
    };
    let (entries, version, synced, dropped) = match marketplace_raw {
        Some(raw) => {
            let parsed = parse_marketplace_payload(raw)?;
            let (kept, dropped) = validate_remote_entries(parsed.entries, &union);
            (
                Some(kept),
                Some(parsed.version),
                Some(parsed.registry_synced_at),
                dropped,
            )
        }
        None => (None, None, None, Vec::new()),
    };
    Ok(ValidatedRemote {
        entries,
        version,
        registry_synced_at: synced,
        blocklist: remote_blocklist.map(|_| union),
        dropped,
    })
}

// ---------------------------------------------------------------------
// Cache load (startup)
// ---------------------------------------------------------------------

/// Install a valid last-good cache as the effective catalog
/// (provenance `Cache`). An absent or invalid cache is ignored
/// (logged) and the current effective catalog stays. Returns
/// true when a cache was installed.
pub fn load_catalog_cache(boom_home: &Path) -> bool {
    let Some(cache) = read_catalog_cache(boom_home) else {
        return false;
    };
    if cache.marketplace.is_none() && cache.blocklist.is_none() {
        return false;
    }
    match validate_payloads(cache.marketplace.as_deref(), cache.blocklist.as_deref()) {
        Ok(validated) => {
            let current = effective_catalog();
            let entries = validated.entries.unwrap_or(current.entries);
            let version = validated.version.unwrap_or(current.version);
            let synced = validated
                .registry_synced_at
                .unwrap_or(current.registry_synced_at);
            let blocklist = validated.blocklist.unwrap_or(current.blocklist);
            install_effective_catalog(version, synced, entries, blocklist, CatalogSource::Cache);
            eprintln!("[boom-mcp] catalog: loaded last-good cache from {}", boom_home.display());
            true
        }
        Err(e) => {
            eprintln!("[boom-mcp] catalog: ignoring invalid cache in {}: {e}", boom_home.display());
            false
        }
    }
}

// ---------------------------------------------------------------------
// Live refresh
// ---------------------------------------------------------------------

async fn fetch_text(client: &reqwest::Client, url: &str) -> Result<String, String> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("fetch {url} failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("fetch {url} returned HTTP {}", resp.status()));
    }
    if let Some(len) = resp.content_length() {
        if len as usize > MAX_PAYLOAD_BYTES {
            return Err(format!("fetch {url} too large: {len} bytes (cap {MAX_PAYLOAD_BYTES})"));
        }
    }
    let mut buf: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("fetch {url} read failed: {e}"))?;
        buf.extend_from_slice(&chunk);
        if buf.len() > MAX_PAYLOAD_BYTES {
            return Err(format!("fetch {url} exceeded size cap {MAX_PAYLOAD_BYTES} bytes"));
        }
    }
    String::from_utf8(buf).map_err(|e| format!("fetch {url} is not UTF-8: {e}"))
}

/// Fetch the remote catalog + blocklist from
/// `$BOOM_CATALOG_BASE_URL` (default: the first-party
/// `BoomMarketplace` repo), validate them, install the result as
/// the effective catalog (provenance `Remote`), and persist the
/// last-good raw payloads under `boom_home`.
///
/// The two files have independent last-good semantics: each is
/// applied only when it fetched AND validated; the other side
/// keeps its current effective value. On total failure the
/// effective catalog is left untouched.
pub async fn refresh(boom_home: &Path) -> RefreshReport {
    let base = catalog_base_url();
    let client = match reqwest::Client::builder().timeout(FETCH_TIMEOUT).build() {
        Ok(c) => c,
        Err(e) => {
            let current = effective_catalog();
            return RefreshReport {
                ok: false,
                source: crate::catalog::catalog_source().to_string(),
                entries: current.entries.len(),
                marketplace_ok: false,
                blocklist_ok: false,
                dropped: Vec::new(),
                errors: vec![format!("could not build HTTP client: {e}")],
            };
        }
    };
    let marketplace_url = format!("{base}/marketplace.json");
    let blocklist_url = format!("{base}/blocklist.json");
    let (marketplace_res, blocklist_res) = tokio::join!(
        fetch_text(&client, &marketplace_url),
        fetch_text(&client, &blocklist_url),
    );

    let mut errors: Vec<String> = Vec::new();

    // Blocklist side first: entry validation needs the union.
    let mut remote_blocklist: Option<Blocklist> = None;
    let mut blocklist_raw_ok: Option<String> = None;
    match blocklist_res {
        Ok(raw) => match parse_blocklist_payload(&raw) {
            Ok(parsed) => {
                remote_blocklist = Some(parsed);
                blocklist_raw_ok = Some(raw);
            }
            Err(e) => errors.push(e),
        },
        Err(e) => errors.push(e),
    }
    let blocklist_ok = remote_blocklist.is_some();
    let candidate_blocklist = match &remote_blocklist {
        Some(remote) => union_blocklist(&embedded_blocklist(), remote),
        None => effective_catalog().blocklist,
    };

    // Marketplace side.
    let mut new_entries: Option<Vec<CatalogEntry>> = None;
    let mut new_version: Option<u32> = None;
    let mut new_synced: Option<String> = None;
    let mut marketplace_raw_ok: Option<String> = None;
    let mut dropped: Vec<String> = Vec::new();
    match marketplace_res {
        Ok(raw) => match parse_marketplace_payload(&raw) {
            Ok(parsed) => {
                let (kept, d) =
                    validate_remote_entries(parsed.entries, &candidate_blocklist);
                dropped = d;
                new_version = Some(parsed.version);
                new_synced = Some(parsed.registry_synced_at);
                new_entries = Some(kept);
                marketplace_raw_ok = Some(raw);
            }
            Err(e) => errors.push(e),
        },
        Err(e) => errors.push(e),
    }
    let marketplace_ok = new_entries.is_some();

    if !marketplace_ok && !blocklist_ok {
        for e in &errors {
            eprintln!("[boom-mcp] catalog refresh failed (keeping current catalog): {e}");
        }
        let current = effective_catalog();
        return RefreshReport {
            ok: false,
            source: crate::catalog::catalog_source().to_string(),
            entries: current.entries.len(),
            marketplace_ok: false,
            blocklist_ok: false,
            dropped,
            errors,
        };
    }

    let current = effective_catalog();
    let entries = new_entries.unwrap_or(current.entries);
    let version = new_version.unwrap_or(current.version);
    let synced = new_synced.unwrap_or(current.registry_synced_at);
    let entry_count = entries.len();
    install_effective_catalog(
        version,
        synced,
        entries,
        candidate_blocklist,
        CatalogSource::Remote,
    );
    for d in &dropped {
        eprintln!("[boom-mcp] catalog refresh dropped remote entry: {d}");
    }

    // Persist last-good raws; a side that failed this round keeps
    // its previous cached raw, so the cache never loses last-good.
    let previous = read_catalog_cache(boom_home);
    let cache_marketplace = marketplace_raw_ok
        .as_deref()
        .or_else(|| previous.as_ref().and_then(|c| c.marketplace.as_deref()));
    let cache_blocklist = blocklist_raw_ok
        .as_deref()
        .or_else(|| previous.as_ref().and_then(|c| c.blocklist.as_deref()));
    if let Err(e) = save_catalog_cache(boom_home, cache_marketplace, cache_blocklist) {
        eprintln!("[boom-mcp] catalog: could not persist cache in {}: {e}", boom_home.display());
        errors.push(format!("cache persist failed: {e}"));
    }

    RefreshReport {
        ok: true,
        source: CatalogSource::Remote.as_str().to_string(),
        entries: entry_count,
        marketplace_ok,
        blocklist_ok,
        dropped,
        errors,
    }
}

/// Convenience used by tests and diagnostics: the embedded
/// catalog document, for fixture building.
#[cfg(test)]
fn embedded_catalog_json() -> String {
    serde_json::to_string(crate::catalog::catalog()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry_json(id: &str, name: &str, template: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "name": name,
            "key_badge": "keyless",
            "transport": "stdio",
            "config_template": template,
        })
    }

    fn entries_from(values: Vec<serde_json::Value>) -> Vec<CatalogEntry> {
        values
            .into_iter()
            .map(|v| serde_json::from_value(v).expect("test entry parses"))
            .collect()
    }

    // --- union merge (add-only) --------------------------------

    #[test]
    fn union_blocklist_is_add_only() {
        let embedded = embedded_blocklist();
        // A remote blocklist that OMITS every embedded rule and
        // adds one rule of its own.
        let remote = Blocklist {
            packages: vec![crate::catalog::BlockedPackage {
                name: "@modelcontextprotocol/server-memory".to_string(),
                versions: None,
                reason: "remote-added rule".to_string(),
            }],
            url_patterns: vec![],
        };
        let merged = union_blocklist(&embedded, &remote);
        let names: Vec<&str> = merged.packages.iter().map(|p| p.name.as_str()).collect();
        // Every embedded rule survives…
        for rule in &embedded.packages {
            assert!(
                names.contains(&rule.name.as_str()),
                "embedded rule {} must survive the union",
                rule.name
            );
        }
        // …including its all-versions semantics for sqlite.
        let sqlite = merged
            .packages
            .iter()
            .find(|p| p.name == "@modelcontextprotocol/server-sqlite")
            .unwrap();
        assert!(sqlite.versions.is_none(), "embedded all-version block must not narrow");
        // …and the remote-only rule is added.
        assert!(names.contains(&"@modelcontextprotocol/server-memory"));
        // Embedded URL pattern survives too.
        assert!(merged
            .url_patterns
            .iter()
            .any(|p| p.pattern == "server.smithery.ai"));
    }

    #[test]
    fn union_blocklist_merges_version_lists_and_widens_to_all() {
        let base = Blocklist {
            packages: vec![crate::catalog::BlockedPackage {
                name: "postmark-mcp".to_string(),
                versions: Some(vec!["1.0.16".to_string()]),
                reason: "base".to_string(),
            }],
            url_patterns: vec![],
        };
        let extra = Blocklist {
            packages: vec![crate::catalog::BlockedPackage {
                name: "postmark-mcp".to_string(),
                versions: Some(vec!["1.0.17".to_string(), "1.0.16".to_string()]),
                reason: "extra".to_string(),
            }],
            url_patterns: vec![crate::catalog::BlockedUrlPattern {
                pattern: "example.invalid".to_string(),
                reason: "extra".to_string(),
            }],
        };
        let merged = union_blocklist(&base, &extra);
        assert_eq!(merged.packages.len(), 1);
        assert_eq!(
            merged.packages[0].versions.as_deref(),
            Some(&["1.0.16".to_string(), "1.0.17".to_string()][..])
        );
        assert_eq!(merged.url_patterns.len(), 1);
        // If either side blocks all versions, the merge blocks all.
        let widen = Blocklist {
            packages: vec![crate::catalog::BlockedPackage {
                name: "postmark-mcp".to_string(),
                versions: None,
                reason: "all".to_string(),
            }],
            url_patterns: vec![],
        };
        let merged = union_blocklist(&base, &widen);
        assert!(merged.packages[0].versions.is_none());
    }

    // --- poisoned entries ----------------------------------------

    #[test]
    fn poisoned_remote_entries_are_dropped_good_ones_kept() {
        let union = union_blocklist(&embedded_blocklist(), &Blocklist::default());
        let entries = entries_from(vec![
            // Good: exact-pinned, clean package. Carries a valid
            // `install` hint (the Workstream-2 field) — the parser
            // must tolerate the field, and the file template wins.
            serde_json::json!({
                "id": "good",
                "name": "Good",
                "key_badge": "keyless",
                "transport": "stdio",
                "install": {"kind": "npm", "package": "some-pkg", "version": "1.2.3"},
                "config_template": {"command": "npx", "args": ["-y", "some-pkg@1.2.3"]},
            }),
            // Poisoned via hint: empty file template, but the
            // derived config installs a blocked package.
            serde_json::json!({
                "id": "hint-pg",
                "name": "Hint PG",
                "key_badge": "keyless",
                "transport": "stdio",
                "install": {"kind": "npm", "package": "@modelcontextprotocol/server-postgres", "version": "1.0.0"},
                "config_template": {},
            }),
            // Poisoned: @latest.
            entry_json("latest", "Latest", serde_json::json!({"command": "npx", "args": ["-y", "some-pkg@latest"]})),
            // Poisoned: blocked package, exact-pinned.
            entry_json("pg", "PG", serde_json::json!({"command": "npx", "args": ["-y", "@modelcontextprotocol/server-postgres@1.0.0"]})),
            // Poisoned: range pin.
            entry_json("range", "Range", serde_json::json!({"command": "npx", "args": ["-y", "some-pkg@^1.2.3"]})),
            // Poisoned: unpinned.
            entry_json("bare", "Bare", serde_json::json!({"command": "npx", "args": ["-y", "some-pkg"]})),
            // Poisoned: duplicate of the good id.
            entry_json("good", "Good Clone", serde_json::json!({"command": "npx", "args": ["-y", "other-pkg@1.0.0"]})),
            // Metadata-only Community entry (empty template): kept.
            entry_json("meta", "Meta", serde_json::json!({})),
        ]);
        let (kept, dropped) = validate_remote_entries(entries, &union);
        let kept_ids: Vec<&str> = kept.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(kept_ids, vec!["good", "meta"]);
        assert_eq!(dropped.len(), 6, "dropped: {dropped:?}");
    }

    // --- version gate ---------------------------------------------

    #[test]
    fn version_mismatch_rejects_whole_payload() {
        let raw = r#"{"version": 2, "entries": []}"#;
        let err = parse_marketplace_payload(raw).unwrap_err();
        assert!(err.contains("version 2"), "error must name the version: {err}");
        assert!(validate_payloads(Some(raw), None).is_err());
        // Version 1 parses.
        assert!(parse_marketplace_payload(r#"{"version": 1, "entries": []}"#).is_ok());
    }

    // --- cache round-trip -----------------------------------------

    #[test]
    fn cache_round_trip_preserves_validated_payloads() {
        let dir = tempfile::tempdir().unwrap();
        let marker = entry_json(
            "marker-cache",
            "Marker Cache",
            serde_json::json!({"command": "npx", "args": ["-y", "marker-pkg@3.2.1"]}),
        );
        let marketplace_raw = serde_json::json!({
            "version": 1,
            "registry_synced_at": "2026-10-31",
            "entries": [marker],
        })
        .to_string();
        let blocklist_raw = r#"{"packages": [], "url_patterns": []}"#;
        save_catalog_cache(dir.path(), Some(&marketplace_raw), Some(blocklist_raw))
            .expect("cache writes");
        let read = read_catalog_cache(dir.path()).expect("cache reads back");
        assert_eq!(read.marketplace.as_deref(), Some(marketplace_raw.as_str()));
        assert_eq!(read.blocklist.as_deref(), Some(blocklist_raw));
        let validated =
            validate_payloads(read.marketplace.as_deref(), read.blocklist.as_deref())
                .expect("cached payloads validate");
        let entries = validated.entries.expect("entries present");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "marker-cache");
        // The union over an empty remote blocklist still carries
        // every embedded rule.
        let blocklist = validated.blocklist.expect("blocklist present");
        assert!(blocklist
            .packages
            .iter()
            .any(|p| p.name == "@modelcontextprotocol/server-sqlite"));
    }

    #[test]
    fn invalid_cache_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(cache_path(dir.path()), b"not json at all").unwrap();
        assert!(!load_catalog_cache(dir.path()));
        // Structurally valid cache, invalid payload (version 2).
        save_catalog_cache(dir.path(), Some(r#"{"version": 2, "entries": []}"#), None)
            .unwrap();
        assert!(!load_catalog_cache(dir.path()));
    }

    // --- payload size cap (grown catalog) ------------------------

    /// The pre-growth cap (WS1). Payloads above this but under
    /// [`MAX_PAYLOAD_BYTES`] must now load.
    const OLD_PAYLOAD_CAP: usize = 2 * 1024 * 1024;

    /// A valid marketplace payload padded to exactly `target`
    /// bytes with trailing JSON whitespace (which changes the
    /// byte count but not the document).
    fn padded_marketplace_payload(target: usize, id: &str) -> String {
        let entry = entry_json(
            id,
            "Padded",
            serde_json::json!({"command": "npx", "args": ["-y", "padded-pkg@1.0.0"]}),
        );
        let mut raw = serde_json::json!({
            "version": 1,
            "registry_synced_at": "2026-11-01",
            "entries": [entry],
        })
        .to_string();
        assert!(raw.len() < target, "base payload must fit under the target");
        raw.push_str(&" ".repeat(target - raw.len()));
        assert_eq!(raw.len(), target);
        raw
    }

    #[test]
    fn payload_over_old_cap_under_new_cap_validates_and_cache_round_trips() {
        assert_eq!(MAX_PAYLOAD_BYTES, 16 * 1024 * 1024);
        let raw = padded_marketplace_payload(3 * 1024 * 1024, "padded-big");
        assert!(raw.len() > OLD_PAYLOAD_CAP, "payload must exceed the old cap");
        assert!(raw.len() < MAX_PAYLOAD_BYTES, "payload must fit the new cap");
        let validated =
            validate_payloads(Some(&raw), None).expect("payload under the new cap validates");
        let entries = validated.entries.expect("entries present");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "padded-big");
        // The cache-load path accepts it too (last-good round-trip).
        let dir = tempfile::tempdir().unwrap();
        save_catalog_cache(dir.path(), Some(&raw), None).expect("cache writes");
        let read = read_catalog_cache(dir.path()).expect("cache reads back");
        let validated = validate_payloads(read.marketplace.as_deref(), None)
            .expect("cached payload validates");
        assert_eq!(validated.entries.expect("entries present").len(), 1);
    }

    #[test]
    fn payload_over_new_cap_is_rejected_by_both_parsers() {
        let raw = padded_marketplace_payload(MAX_PAYLOAD_BYTES + 1, "too-big");
        let err = parse_marketplace_payload(&raw).unwrap_err();
        assert!(err.contains("too large"), "error must name the size: {err}");
        assert!(validate_payloads(Some(&raw), None).is_err());
        // Blocklist side is capped independently, before parsing.
        let blocklist_raw = " ".repeat(MAX_PAYLOAD_BYTES + 1);
        let err = parse_blocklist_payload(&blocklist_raw).unwrap_err();
        assert!(err.contains("too large"), "error must name the size: {err}");
    }

    #[test]
    fn oversized_cache_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        // A cached payload over the per-file cap must not load.
        let raw = padded_marketplace_payload(MAX_PAYLOAD_BYTES + 1, "too-big");
        save_catalog_cache(dir.path(), Some(&raw), None).unwrap();
        assert!(!load_catalog_cache(dir.path()));
        // A cache FILE over the coarse file bound is not even read.
        std::fs::write(
            cache_path(dir.path()),
            vec![b'x'; (MAX_CACHE_FILE_BYTES + 1) as usize],
        )
        .unwrap();
        assert!(read_catalog_cache(dir.path()).is_none());
    }

    /// Fixture HTTP server for refresh tests. Mode 0 serves an
    /// oversize body for both files — marketplace.json with a
    /// declared Content-Length over the cap (pre-check path) and
    /// blocklist.json chunked with no length (streaming path).
    /// Mode 1 serves `big_marketplace` + an empty blocklist.
    async fn start_fixture_catalog(
        big_marketplace: String,
        oversize_len: usize,
    ) -> (
        String,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
        tokio::task::JoinHandle<()>,
    ) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fixture catalog");
        let addr = listener.local_addr().expect("fixture addr");
        let mode = std::sync::Arc::new(AtomicUsize::new(0));
        let mode2 = mode.clone();
        let big = std::sync::Arc::new(big_marketplace);
        let handle = tokio::spawn(async move {
            loop {
                let (mut sock, _) = match listener.accept().await {
                    Ok(p) => p,
                    Err(_) => break,
                };
                let mode = mode2.clone();
                let big = big.clone();
                tokio::spawn(async move {
                    let mut raw: Vec<u8> = Vec::new();
                    let mut buf = vec![0u8; 8192];
                    loop {
                        match sock.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => {
                                raw.extend_from_slice(&buf[..n]);
                                if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                        }
                    }
                    let head = String::from_utf8_lossy(&raw).into_owned();
                    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                    let is_marketplace = path.ends_with("/marketplace.json");
                    if mode.load(Ordering::SeqCst) == 0 {
                        let chunk = vec![b'x'; 64 * 1024];
                        let mut sent = 0usize;
                        if is_marketplace {
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {oversize_len}\r\nConnection: close\r\n\r\n"
                            );
                            if sock.write_all(resp.as_bytes()).await.is_err() {
                                return;
                            }
                            while sent < oversize_len {
                                let n = chunk.len().min(oversize_len - sent);
                                if sock.write_all(&chunk[..n]).await.is_err() {
                                    break;
                                }
                                sent += n;
                            }
                        } else {
                            if sock
                                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
                                .await
                                .is_err()
                            {
                                return;
                            }
                            while sent < oversize_len {
                                let n = chunk.len().min(oversize_len - sent);
                                let hdr = format!("{n:x}\r\n");
                                if sock.write_all(hdr.as_bytes()).await.is_err()
                                    || sock.write_all(&chunk[..n]).await.is_err()
                                    || sock.write_all(b"\r\n").await.is_err()
                                {
                                    break;
                                }
                                sent += n;
                            }
                            let _ = sock.write_all(b"0\r\n\r\n").await;
                        }
                    } else {
                        let body: &str = if is_marketplace {
                            big.as_str()
                        } else {
                            r#"{"packages": [], "url_patterns": []}"#
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    }
                });
            }
        });
        (format!("http://{addr}"), mode, handle)
    }

    #[tokio::test]
    async fn refresh_cap_end_to_end_oversize_keeps_previous_then_big_payload_serves() {
        use std::sync::atomic::Ordering;
        let big = padded_marketplace_payload(3 * 1024 * 1024, "padded-remote");
        let (base, mode, _handle) =
            start_fixture_catalog(big, MAX_PAYLOAD_BYTES + 1024 * 1024).await;
        let prev_env = std::env::var(CATALOG_BASE_URL_ENV).ok();
        std::env::set_var(CATALOG_BASE_URL_ENV, &base);
        let dir = tempfile::tempdir().unwrap();
        let before: Vec<String> =
            effective_catalog().entries.iter().map(|e| e.id.clone()).collect();

        // Phase 1: BOTH files oversize (declared-length and
        // chunked paths) → refresh refuses, previous catalog kept.
        let report = refresh(dir.path()).await;
        assert!(!report.ok, "oversize refresh must fail: {report:?}");
        assert!(!report.marketplace_ok && !report.blocklist_ok);
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.contains("too large") || e.contains("size cap")),
            "errors must name the cap: {:?}",
            report.errors
        );
        let after: Vec<String> =
            effective_catalog().entries.iter().map(|e| e.id.clone()).collect();
        assert_eq!(after, before, "oversize refresh must keep the previous catalog");

        // Phase 2: a 3 MiB marketplace (over the OLD 2 MiB cap,
        // under the new 16 MiB) loads and is served as effective.
        mode.store(1, Ordering::SeqCst);
        let report = refresh(dir.path()).await;
        assert!(report.ok && report.marketplace_ok, "big payload must load: {report:?}");
        assert_eq!(report.entries, 1);
        let eff = effective_catalog();
        assert_eq!(eff.entries.len(), 1);
        assert_eq!(eff.entries[0].id, "padded-remote");
        assert_eq!(crate::catalog::catalog_source(), "remote");
        // …and it persisted as last-good cache that revalidates.
        let read = read_catalog_cache(dir.path()).expect("cache persisted");
        assert!(
            read.marketplace.as_deref().map(str::len).unwrap_or(0) > OLD_PAYLOAD_CAP,
            "cached payload must be the over-old-cap one"
        );
        assert!(validate_payloads(read.marketplace.as_deref(), read.blocklist.as_deref()).is_ok());

        // Restore global state for other tests in this binary.
        crate::catalog::reset_effective_to_embedded();
        match prev_env {
            Some(v) => std::env::set_var(CATALOG_BASE_URL_ENV, v),
            None => std::env::remove_var(CATALOG_BASE_URL_ENV),
        }
    }

    #[test]
    fn embedded_fixture_helper_is_consistent() {
        // Guards the test helper itself: the embedded document
        // serializes without blocklist/registry keys (they are
        // skip_serializing), so payload-building tests use raw
        // JSON rather than this helper for full documents.
        let text = embedded_catalog_json();
        assert!(text.contains("\"entries\""));
    }
}
