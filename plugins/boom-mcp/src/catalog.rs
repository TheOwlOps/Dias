//! MCP catalog-as-data: the curated Featured shelf, a Community
//! snapshot, and the install blocklist, all shipped as
//! `catalog.json` next to this crate and parsed ONCE at first use.
//!
//! Boom NEVER queries the Official MCP Registry (or any other
//! directory) at runtime — the shipped snapshot is the whole
//! catalog. Maintainers refresh it with
//! `scripts/sync_catalog.py` (see `CATALOG.md`); featured entries
//! and their version pins are hand-vetted and are never overwritten
//! by that script.

use std::sync::OnceLock;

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
    /// `"npm"` | `"pypi"` | `"remote"`.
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
}

impl CatalogEntry {
    /// Derive the runnable config from this entry's install hint.
    /// Returns `None` when there is no hint, or the hint is invalid:
    /// npm/pypi hints need a package and an EXACT version (rejecting
    /// `latest`, empty, and any range operators / spaces); remote
    /// hints need an https URL.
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
}

/// Clone of `cat` where every entry's `config_template` is replaced
/// by its effective template (file template if non-empty, else the
/// config derived from its install hint, else empty). This is what
/// `GET /api/mcp/catalog` should serve so Community entries with a
/// valid hint become installable through the existing single
/// install path, while hint-less entries stay metadata-only.
pub fn served_catalog(cat: &Catalog) -> Catalog {
    let mut out = cat.clone();
    for e in &mut out.entries {
        e.config_template = e.effective_template();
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
            .expect("boom-mcp: embedded catalog.json must parse")
    })
}

/// Install-blocked package rules (archived reference servers and
/// known supply-chain incidents) from the catalog's blocklist
/// section.
pub fn blocked_packages() -> &'static [BlockedPackage] {
    &catalog().blocklist.packages
}

/// Install-blocked URL patterns (dead hosted endpoints).
pub fn blocked_url_patterns() -> &'static [BlockedUrlPattern] {
    &catalog().blocklist.url_patterns
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_parses_and_featured_shelf_is_complete() {
        let cat = catalog();
        assert_eq!(cat.version, 1);
        assert_eq!(cat.registry_synced_at, "2026-10-27");
        let featured: Vec<&CatalogEntry> =
            cat.entries.iter().filter(|e| e.featured).collect();
        assert_eq!(featured.len(), 12, "featured shelf must hold 12 entries");
        for e in &featured {
            assert!(e.verified, "featured entry {} must be verified", e.id);
            assert!(!e.name.is_empty() && !e.description.is_empty());
        }
        let community: Vec<&CatalogEntry> =
            cat.entries.iter().filter(|e| !e.featured).collect();
        assert!(
            (10..=15).contains(&community.len()),
            "community snapshot should hold ~10-15 entries, got {}",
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
        let names: Vec<&str> =
            blocked_packages().iter().map(|p| p.name.as_str()).collect();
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
        let postmark = blocked_packages()
            .iter()
            .find(|p| p.name == "postmark-mcp")
            .expect("postmark-mcp rule");
        assert_eq!(
            postmark.versions.as_deref(),
            Some(&["1.0.16".to_string()][..])
        );
        assert_eq!(blocked_url_patterns().len(), 1);
        assert_eq!(blocked_url_patterns()[0].pattern, "server.smithery.ai");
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
    fn github_entry_carries_the_narrowing_note() {
        let gh = catalog()
            .entries
            .iter()
            .find(|e| e.id == "github")
            .expect("github entry");
        assert_eq!(gh.tool_count_estimate, Some(46));
        assert!(
            gh.risk_notes.iter().any(|n| n.contains("46 tools")
                && n.contains("91 tools")),
            "github entry must carry the toolset narrowing note"
        );
    }
}
