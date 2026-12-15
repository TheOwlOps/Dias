//! MCP catalog-as-data: the curated Featured shelf, a Community
//! snapshot, and the install blocklist, all shipped as
//! `catalog.json` next to this crate and parsed ONCE at first use.
//!
//! The embedded snapshot is the offline fallback and the safety
//! floor. At runtime the *effective* catalog (see
//! [`effective_catalog`]) starts as the embedded snapshot, may be
//! replaced by a validated last-good cache, and may then be
//! refreshed from the first-party `DiasMarketplace` repo (see
//! [`crate::catalog_remote`]). Dias still NEVER queries the
//! Official MCP Registry (or any other directory) at runtime.
//! Maintainers refresh the embedded snapshot with
//! `scripts/sync_catalog.py` (see `CATALOG.md`); featured entries
//! and their version pins are hand-vetted and are never overwritten
//! by that script.

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

use serde::{Deserialize, Serialize};

use crate::client::McpServerConfig;

/// One secret a catalog entry needs the user to provide at install.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RequiredSecret {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// `"env"` or `"header"` — where the value lands in the
    /// installed [`McpServerConfig`].
    #[serde(rename = "in")]
    pub location: String,
}

/// Install hint for a Community entry whose file `config_template`
/// stays empty. The runnable config is DERIVED at serve time by
/// [`CatalogEntry::derived_config`] — never stored as a template in
/// the file — so a hint can only ever produce the single canonical
/// shape for its kind, with an exact pin or an https URL.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct InstallHint {
    /// `"npm"` | `"pypi"` | `"remote"` | `"vendored"`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub package: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
}

fn is_exact_version(v: &str) -> bool {
    !v.is_empty()
        && v != "latest"
        && !v.contains(|c: char| "^~><*| ".contains(c) || c.is_whitespace())
}

/// One catalog entry — exactly the `GET /api/mcp/catalog` contract
/// shape the desktop parses.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub publisher: String,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub featured: bool,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub license: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license_note: Option<String>,
    /// `"keyless"` | `"free_key"` | `"freemium"` | `"paid"`.
    pub key_badge: String,
    /// `"stdio"` or `"http"`.
    pub transport: String,
    /// Pinned upstream version the template installs (empty for
    /// hosted remote entries, which have nothing to pin).
    #[serde(default)]
    pub version: String,
    /// Install template: an [`McpServerConfig`]-shaped object.
    /// Community entries ship `{}` in the FILE (metadata only);
    /// installability for Community comes from `install` below,
    /// whose derived config is filled in by [`served_catalog`]
    /// at serve time.
    #[serde(default)]
    pub config_template: McpServerConfig,
    /// Optional install hint (Community entries). Absent = not
    /// installable from the catalog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<InstallHint>,
    #[serde(default)]
    pub required_secrets: Vec<RequiredSecret>,
    #[serde(default)]
    pub risk_notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_count_estimate: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    /// Hosts that suggest this entry when a link is pasted into
    /// catalog search. May be declared in the catalog file; when
    /// empty, [`served_catalog`] derives it from the entry's own
    /// remote endpoint (see [`CatalogEntry::derived_domains`]) —
    /// the file itself stays free of derivable data.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub domains: Vec<String>,
}

impl CatalogEntry {
    /// Derive the runnable config from this entry's install hint.
    /// Returns `None` when there is no hint, or the hint is invalid:
    /// npm/pypi hints need a package and an EXACT version (rejecting
    /// `latest`, empty, and any range operators / spaces); remote
    /// hints need an https URL; vendored hints need a package that
    /// names a server Dias actually vendors (see
    /// [`crate::vendored`]) and an exact version.
    pub fn derived_config(&self) -> Option<McpServerConfig> {
        let hint = self.install.as_ref()?;
        match hint.kind.as_str() {
            "npm" => {
                if hint.package.is_empty() || !is_exact_version(&hint.version) {
                    return None;
                }
                Some(McpServerConfig {
                    command: "npx".to_string(),
                    args: vec!["-y".to_string(), format!("{}@{}", hint.package, hint.version)],
                    ..Default::default()
                })
            }
            "pypi" => {
                if hint.package.is_empty() || !is_exact_version(&hint.version) {
                    return None;
                }
                Some(McpServerConfig {
                    command: "uvx".to_string(),
                    args: vec![format!("{}@{}", hint.package, hint.version)],
                    ..Default::default()
                })
            }
            "remote" => {
                if !hint.url.starts_with("https://") || hint.url.len() <= "https://".len() {
                    return None;
                }
                Some(McpServerConfig {
                    transport: Some("http".to_string()),
                    url: hint.url.clone(),
                    ..Default::default()
                })
            }
            "vendored" => {
                if hint.package.is_empty()
                    || !is_exact_version(&hint.version)
                    || !crate::vendored::is_vendored(&hint.package)
                {
                    return None;
                }
                let entry = crate::vendored::entry_rel(&hint.package)?;
                Some(McpServerConfig {
                    command: "node".to_string(),
                    args: vec![entry.to_string()],
                    vendored: Some(hint.package.clone()),
                    ..Default::default()
                })
            }
            _ => None,
        }
    }

    /// Effective template: file template if non-empty, else derived.
    pub fn effective_template(&self) -> McpServerConfig {
        if !self.config_template.command.is_empty() || !self.config_template.url.is_empty() {
            return self.config_template.clone();
        }
        self.derived_config().unwrap_or_default()
    }

    /// Domains derived from this entry's own remote endpoint: the
    /// registrable domain followed by the full host, so an endpoint
    /// at `https://mcp.sentry.dev/mcp` yields `["sentry.dev",
    /// "mcp.sentry.dev"]`. Empty for stdio entries and for
    /// endpoints whose host has no registrable domain (IP
    /// literals, `localhost`).
    pub fn derived_domains(&self) -> Vec<String> {
        let url = self.effective_template().url;
        let Some(host) = url_host(&url) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if let Some(reg) = registrable_domain(&host) {
            if reg != host {
                out.push(reg);
            }
        }
        out.push(host);
        out
    }
}

/// Host of an absolute URL, lowercased, without userinfo or port.
/// `None` for relative strings, empty hosts, IP literals, and
/// single-label hosts (`localhost`) — none of those name a site a
/// pasted link would suggest a catalog entry for.
fn url_host(url: &str) -> Option<String> {
    let rest = url.split("://").nth(1)?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    let host = host_port.split(':').next()?.trim().to_lowercase();
    if host.is_empty()
        || !host.contains('.')
        || host.split('.').any(|label| label.is_empty())
        || host.split('.').all(|label| label.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    Some(host)
}

/// The registrable domain of a host: its last two labels, or the
/// last three when the last two form a second-level suffix
/// (`co.uk`, `com.au`, …) under which registrations sit one level
/// deeper. `None` when the host has fewer than two labels.
fn registrable_domain(host: &str) -> Option<String> {
    const SECOND_LEVEL: &[&str] = &[
        "co.uk", "org.uk", "com.au", "net.au", "co.jp", "com.br", "co.kr", "com.cn", "co.in",
        "com.tw", "co.nz", "com.sg", "com.hk", "co.za", "com.mx", "com.ar",
    ];
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return None;
    }
    let last_two = labels[labels.len() - 2..].join(".");
    if labels.len() >= 3 && SECOND_LEVEL.contains(&last_two.as_str()) {
        return Some(labels[labels.len() - 3..].join("."));
    }
    Some(last_two)
}

/// Clone of `cat` where every entry's `config_template` is replaced
/// by its effective template (file template if non-empty, else the
/// config derived from its install hint, else empty), and every
/// entry without declared `domains` gets them derived from its
/// remote endpoint. This is what `GET /api/mcp/catalog` should
/// serve so Community entries with a valid hint become installable
/// through the existing single install path, while hint-less
/// entries stay metadata-only.
pub fn served_catalog(cat: &Catalog) -> Catalog {
    let mut out = cat.clone();
    for e in &mut out.entries {
        e.config_template = e.effective_template();
        if e.domains.is_empty() {
            e.domains = e.derived_domains();
        }
    }
    out
}

/// One blocklist package rule. `versions: None` blocks every
/// version; `Some([...])` blocks only the listed exact versions.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BlockedPackage {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub versions: Option<Vec<String>>,
    pub reason: String,
}

/// One blocklist URL rule: any MCP endpoint URL containing
/// `pattern` is refused.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BlockedUrlPattern {
    pub pattern: String,
    pub reason: String,
}

/// The blocklist section of `catalog.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Blocklist {
    #[serde(default)]
    pub packages: Vec<BlockedPackage>,
    #[serde(default)]
    pub url_patterns: Vec<BlockedUrlPattern>,
}

/// The shipped `catalog.json` document.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Catalog {
    pub version: u32,
    /// Date the Community snapshot was last synced from the
    /// Official MCP Registry (maintainer metadata — not part of
    /// the route contract, never serialized to the desktop).
    #[serde(default, skip_serializing)]
    pub registry_synced_at: String,
    pub entries: Vec<CatalogEntry>,
    #[serde(default, skip_serializing)]
    pub blocklist: Blocklist,
}

static CATALOG: OnceLock<Catalog> = OnceLock::new();

/// The shipped catalog, parsed once from the embedded
/// `catalog.json`.
pub fn catalog() -> &'static Catalog {
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("../catalog.json"))
            .expect("dias-mcp: embedded catalog.json must parse")
    })
}

// ---------------------------------------------------------------------
// Effective catalog (embedded → cache → remote)
// ---------------------------------------------------------------------

/// Where the currently-effective catalog data came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogSource {
    Embedded,
    Cache,
    Remote,
}

impl CatalogSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            CatalogSource::Embedded => "embedded",
            CatalogSource::Cache => "cache",
            CatalogSource::Remote => "remote",
        }
    }
}

#[derive(Clone, Debug)]
struct EffectiveState {
    version: u32,
    registry_synced_at: String,
    entries: Vec<CatalogEntry>,
    blocklist: Blocklist,
    source: CatalogSource,
}

impl EffectiveState {
    fn from_embedded() -> Self {
        let cat = catalog();
        Self {
            version: cat.version,
            registry_synced_at: cat.registry_synced_at.clone(),
            entries: cat.entries.clone(),
            blocklist: cat.blocklist.clone(),
            source: CatalogSource::Embedded,
        }
    }

    fn to_catalog(&self) -> Catalog {
        Catalog {
            version: self.version,
            registry_synced_at: self.registry_synced_at.clone(),
            entries: self.entries.clone(),
            blocklist: self.blocklist.clone(),
        }
    }
}

static EFFECTIVE: OnceLock<RwLock<EffectiveState>> = OnceLock::new();

fn effective_state() -> &'static RwLock<EffectiveState> {
    EFFECTIVE.get_or_init(|| RwLock::new(EffectiveState::from_embedded()))
}

/// The catalog to serve and enforce right now: the embedded
/// snapshot until a validated cache or remote payload replaces it.
pub fn effective_catalog() -> Catalog {
    effective_state()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .to_catalog()
}

/// Provenance of the effective catalog: `"embedded"`, `"cache"`
/// or `"remote"`.
pub fn catalog_source() -> &'static str {
    effective_state()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .source
        .as_str()
}

/// Install-blocked package rules from the EFFECTIVE blocklist
/// (embedded ∪ any validated remote blocklist — remote data can
/// only add rules, never remove an embedded one).
pub fn effective_blocked_packages() -> Vec<BlockedPackage> {
    effective_state()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .blocklist
        .packages
        .clone()
}

/// Install-blocked URL patterns from the EFFECTIVE blocklist.
pub fn effective_blocked_url_patterns() -> Vec<BlockedUrlPattern> {
    effective_state()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .blocklist
        .url_patterns
        .clone()
}

/// The embedded blocklist, cloned (the safety floor every
/// effective blocklist is a union over).
pub fn embedded_blocklist() -> Blocklist {
    catalog().blocklist.clone()
}

/// Replace the effective catalog wholesale. Callers
/// ([`crate::catalog_remote`]) must have validated `entries`
/// and built `blocklist` as a union over the embedded blocklist
/// before calling this.
pub fn install_effective_catalog(
    version: u32,
    registry_synced_at: String,
    entries: Vec<CatalogEntry>,
    blocklist: Blocklist,
    source: CatalogSource,
) {
    let mut state = effective_state()
        .write()
        .unwrap_or_else(|p| p.into_inner());
    state.version = version;
    state.registry_synced_at = registry_synced_at;
    state.entries = entries;
    state.blocklist = blocklist;
    state.source = source;
}

/// Restore the effective catalog to the embedded snapshot
/// (used by tests and as a safe reset).
pub fn reset_effective_to_embedded() {
    let fresh = EffectiveState::from_embedded();
    let mut state = effective_state()
        .write()
        .unwrap_or_else(|p| p.into_inner());
    *state = fresh;
}

/// Union two blocklists: `extra` can only ADD rules to `base`,
/// never remove or weaken one.
///
/// Packages are keyed by name: if either side blocks all versions
/// (`versions: None`) the merged rule blocks all versions;
/// otherwise the merged rule blocks the union of the listed
/// versions. URL patterns are unioned by pattern string. Rule
/// order is stable: base rules first (in base order), then
/// extra-only rules (in extra order).
pub fn union_blocklist(base: &Blocklist, extra: &Blocklist) -> Blocklist {
    let mut packages: Vec<BlockedPackage> = Vec::new();
    let mut pkg_index: HashMap<String, usize> = HashMap::new();
    for rule in base.packages.iter().chain(extra.packages.iter()) {
        match pkg_index.get(&rule.name) {
            Some(&i) => {
                let merged = &mut packages[i];
                merged.versions = match (merged.versions.take(), &rule.versions) {
                    (None, _) | (_, None) => None,
                    (Some(mut a), Some(b)) => {
                        for v in b {
                            if !a.contains(v) {
                                a.push(v.clone());
                            }
                        }
                        Some(a)
                    }
                };
            }
            None => {
                pkg_index.insert(rule.name.clone(), packages.len());
                packages.push(rule.clone());
            }
        }
    }
    let mut url_patterns: Vec<BlockedUrlPattern> = Vec::new();
    for pat in base.url_patterns.iter().chain(extra.url_patterns.iter()) {
        if !url_patterns.iter().any(|p| p.pattern == pat.pattern) {
            url_patterns.push(pat.clone());
        }
    }
    Blocklist {
        packages,
        url_patterns,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_parses_and_featured_shelf_is_complete() {
        let cat = catalog();
        assert_eq!(cat.version, 1);
        assert_eq!(cat.registry_synced_at, "2026-11-10");
        let featured: Vec<&CatalogEntry> =
            cat.entries.iter().filter(|e| e.featured).collect();
        // 12 by design; +2 in the 2026-11-15 more-tools tranche
        // (azure, motherduck — hand-vetted by live spawn).
        assert_eq!(featured.len(), 14, "featured shelf must hold 14 entries");
        for e in &featured {
            assert!(e.verified, "featured entry {} must be verified", e.id);
            assert!(!e.name.is_empty() && !e.description.is_empty());
        }
        let community: Vec<&CatalogEntry> =
            cat.entries.iter().filter(|e| !e.featured).collect();
        // The second tranche (2026-11-10, MCP POWER wave 2) doubled
        // the snapshot: 12 official remotes + 9 local servers, every
        // one rig-verified (tools/list or the endpoint's 401 auth
        // shape). The range moves with deliberate tranches only.
        // The 2026-11-15 more-tools tranche added 21 hand-vetted
        // community entries (15 stdio hints + 6 hosted remotes, every
        // one spawn- or probe-verified; a 16th stdio candidate, mysql,
        // was dropped after failing Dias's own validate route): 63 total.
        // The 2026-11-17 security-vetted tranche added 13 more (8 stdio
        // hints spawn-verified by tools/list, 4 hosted remotes probed,
        // 1 metadata-only built-in): 76 total.
        assert!(
            (70..=85).contains(&community.len()),
            "community snapshot should hold ~70-85 entries after the 2026-11-17 tranche, got {}",
            community.len()
        );
        for e in &community {
            assert!(!e.verified && !e.featured);
            // Metadata only: no command, no URL — nothing runnable.
            assert!(e.config_template.command.is_empty());
            assert!(e.config_template.url.is_empty());
        }
    }

    #[test]
    fn featured_stdio_templates_are_pinned() {
        for e in catalog().entries.iter().filter(|e| e.featured) {
            if e.transport == "stdio" && e.id != "mcp-toolbox" {
                assert!(
                    !e.version.is_empty(),
                    "featured stdio entry {} must pin a version",
                    e.id
                );
                let joined = e.config_template.args.join(" ");
                assert!(
                    joined.contains(&format!("@{}", e.version)),
                    "entry {} template args must carry the pin @{}: {joined}",
                    e.id,
                    e.version
                );
            }
        }
    }

    #[test]
    fn blocklist_seed_is_present() {
        let packages = effective_blocked_packages();
        let names: Vec<&str> =
            packages.iter().map(|p| p.name.as_str()).collect();
        for want in [
            "@modelcontextprotocol/server-postgres",
            "@modelcontextprotocol/server-sqlite",
            "@modelcontextprotocol/server-puppeteer",
            "@modelcontextprotocol/server-github",
            "@modelcontextprotocol/server-brave-search",
            "@modelcontextprotocol/server-slack",
            "@modelcontextprotocol/server-gitlab",
            "@modelcontextprotocol/server-google-maps",
        ] {
            assert!(names.contains(&want), "blocklist missing {want}");
        }
        // server-everything is a CURRENT reference server: not blocked.
        assert!(!names.contains(&"@modelcontextprotocol/server-everything"));
        let postmark = packages
            .iter()
            .find(|p| p.name == "postmark-mcp")
            .expect("postmark-mcp rule");
        assert_eq!(
            postmark.versions.as_deref(),
            Some(&["1.0.16".to_string()][..])
        );
        let patterns = effective_blocked_url_patterns();
        assert_eq!(patterns.len(), 1);
        assert_eq!(patterns[0].pattern, "server.smithery.ai");
    }

    #[test]
    fn effective_defaults_to_embedded() {
        // Pre-fetch invariant: the effective catalog IS the
        // embedded snapshot (entries + source).
        let eff = effective_catalog();
        let emb = catalog();
        assert_eq!(eff.version, emb.version);
        assert_eq!(eff.entries.len(), emb.entries.len());
        assert_eq!(catalog_source(), "embedded");
    }

    #[test]
    fn community_installable_iff_valid_hint() {
        // New invariant: Community FILE templates stay empty (asserted
        // in catalog_parses_and_featured_shelf_is_complete), and a
        // Community entry is installable iff it carries a valid hint.
        for e in catalog().entries.iter().filter(|e| !e.featured) {
            let derived = e.derived_config();
            match &e.install {
                Some(h) => {
                    assert!(derived.is_some(), "entry {} has hint {h:?} but derives None", e.id);
                    let cfg = derived.unwrap();
                    match h.kind.as_str() {
                        "npm" | "pypi" => {
                            assert!(is_exact_version(&h.version), "entry {} hint version not exact", e.id);
                            assert_eq!(e.version, h.version, "entry {} version must equal hint version", e.id);
                        }
                        "remote" => {
                            assert!(h.url.starts_with("https://"), "entry {} remote hint must be https", e.id);
                            assert!(e.version.is_empty(), "remote entry {} must leave version empty", e.id);
                            assert_eq!(cfg.url, h.url);
                            assert_eq!(cfg.transport.as_deref(), Some("http"));
                        }
                        "vendored" => {
                            assert_eq!(cfg.vendored.as_deref(), Some(h.package.as_str()), "entry {} vendored config must name its package", e.id);
                            assert_eq!(cfg.command, "node", "entry {} vendored config must run via node", e.id);
                        }
                        other => panic!("entry {} unknown hint kind {other}", e.id),
                    }
                    // Every derived config must pass hygiene cleanly.
                    let (warnings, blocked) = crate::import::evaluate_hygiene(&e.id, &cfg);
                    assert!(blocked.is_empty(), "entry {} derived config blocked: {blocked:?}", e.id);
                    assert!(warnings.is_empty(), "entry {} derived config warnings (incl unpinned): {warnings:?}", e.id);
                }
                None => {
                    assert!(derived.is_none(), "hint-less entry {} must derive None", e.id);
                }
            }
        }
        // Cloudflare publishes several distinct MCP servers and has no
        // single canonical endpoint — it is the living proof of a
        // non-installable Community entry.
        let cf = catalog().entries.iter().find(|e| e.id == "cloudflare").expect("cloudflare");
        assert!(cf.install.is_none());
        assert!(cf.derived_config().is_none());
    }

    #[test]
    fn derivation_rejects_unpinned_and_bad_hints() {
        let base = catalog().entries.iter().find(|e| e.id == "memory").expect("memory").clone();
        for bad in ["latest", "", "^1.0.0", "~1.0.0", ">=1.0.0", "1.0.*", "1.0.0 || 2.0.0", "1.0 .0"] {
            let mut e = base.clone();
            e.install = Some(InstallHint { kind: "npm".into(), package: "@modelcontextprotocol/server-memory".into(), version: bad.into(), url: String::new() });
            assert!(e.derived_config().is_none(), "bad version {bad:?} must derive None");
        }
        let mut e = base.clone();
        e.install = Some(InstallHint { kind: "remote".into(), package: String::new(), version: String::new(), url: "http://example.com/mcp".into() });
        assert!(e.derived_config().is_none(), "http (not https) remote must derive None");
        let mut e = base.clone();
        e.install = None;
        assert!(e.derived_config().is_none());
    }

    #[test]
    fn served_catalog_fills_only_hinted_entries() {
        let served = served_catalog(catalog());
        for (orig, s) in catalog().entries.iter().zip(served.entries.iter()) {
            if !orig.config_template.command.is_empty() || !orig.config_template.url.is_empty() {
                // Featured / file-templated entries unchanged.
                assert_eq!(s.config_template.command, orig.config_template.command);
                assert_eq!(s.config_template.url, orig.config_template.url);
                assert_eq!(s.config_template.args, orig.config_template.args);
            } else if let Some(cfg) = orig.derived_config() {
                assert_eq!(s.config_template.command, cfg.command);
                assert_eq!(s.config_template.url, cfg.url);
                assert_eq!(s.config_template.args, cfg.args);
                assert_eq!(s.config_template.transport, cfg.transport);
            } else {
                assert!(s.config_template.command.is_empty() && s.config_template.url.is_empty(), "hint-less {} must stay empty in served catalog", orig.id);
            }
        }
        let mem = served.entries.iter().find(|e| e.id == "memory").expect("memory");
        assert_eq!(mem.config_template.command, "npx");
        assert!(mem.config_template.args.iter().any(|a| a.contains('@') && a.starts_with("@modelcontextprotocol/server-memory@")));
    }

    #[test]
    fn served_catalog_derives_domains_from_remote_endpoints() {
        let served = served_catalog(catalog());
        // Remote-hint entry: domains come from the hint's URL.
        let sentry = served.entries.iter().find(|e| e.id == "sentry").expect("sentry");
        assert_eq!(sentry.domains, vec!["sentry.dev", "mcp.sentry.dev"]);
        // File-templated remote entry: domains come from the template URL.
        let ctx = served.entries.iter().find(|e| e.id == "context7").expect("context7");
        assert_eq!(ctx.domains, vec!["context7.com", "mcp.context7.com"]);
        // Stdio entries have no endpoint and derive nothing.
        let mem = served.entries.iter().find(|e| e.id == "memory").expect("memory");
        assert!(mem.domains.is_empty());
    }

    #[test]
    fn derived_domains_edge_cases() {
        let base = catalog().entries.iter().find(|e| e.id == "memory").expect("memory").clone();
        let remote = |url: &str| {
            let mut e = base.clone();
            e.config_template = McpServerConfig {
                transport: Some("http".into()),
                url: url.into(),
                ..Default::default()
            };
            e.install = None;
            e.derived_domains()
        };
        // Bare host: registrable domain == host, so it appears once.
        assert_eq!(remote("https://example.com/mcp"), vec!["example.com"]);
        // Second-level suffix: the registrable domain is three labels.
        assert_eq!(
            remote("https://api.example.co.uk/mcp"),
            vec!["example.co.uk", "api.example.co.uk"]
        );
        // Userinfo + port are stripped.
        assert_eq!(
            remote("https://user:secret@mcp.example.com:8443/mcp"),
            vec!["example.com", "mcp.example.com"]
        );
        // IPs and localhost derive nothing.
        assert!(remote("https://127.0.0.1:9000/mcp").is_empty());
        assert!(remote("http://localhost:9000/mcp").is_empty());
        // Declared domains win: served_catalog never overwrites them.
        let mut declared = base.clone();
        declared.domains = vec!["declared.example".to_string()];
        declared.config_template = McpServerConfig {
            transport: Some("http".into()),
            url: "https://mcp.sentry.dev/mcp".into(),
            ..Default::default()
        };
        let mut cat = catalog().clone();
        cat.entries = vec![declared];
        let served = served_catalog(&cat);
        assert_eq!(served.entries[0].domains, vec!["declared.example"]);
    }

    #[test]
    fn github_entry_uses_all_toolsets_with_deck_rationale() {
        // Wave 3 (2026-11-10): the pre-ToolDeck narrowing to the
        // default toolset (~46 tools) existed to protect the prompt
        // budget when every tool was presented with a full schema
        // (46 ≈ 13.0k tokens vs 91 ≈ 27.4k, measured on the real
        // github-mcp-server v2.1.0 binary). ToolDeck presents
        // non-core tools as one-line index entries, so the measured
        // marginal cost of the full set is ~1.2k tokens per turn
        // (1,403 → 2,626 index tokens) — the unlock is worth it.
        // The entry must keep carrying those numbers so a future
        // editor sees the rationale, not just the decision.
        let gh = catalog()
            .entries
            .iter()
            .find(|e| e.id == "github")
            .expect("github entry");
        assert_eq!(gh.tool_count_estimate, Some(91));
        assert_eq!(
            gh.config_template.url, "https://api.githubcopilot.com/mcp/x/all",
            "github entry must point at the all-toolsets endpoint"
        );
        assert!(
            gh.risk_notes.iter().any(|n| n.contains("46 tools")
                && n.contains("91 tools")
                && n.contains("ToolDeck")),
            "github entry must carry the unlock rationale note"
        );
    }
}
