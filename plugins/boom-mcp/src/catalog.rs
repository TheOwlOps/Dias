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
    /// Community entries ship `{}` (metadata only) — a default
    /// config by design, never a runnable template.
    #[serde(default)]
    pub config_template: McpServerConfig,
    #[serde(default)]
    pub required_secrets: Vec<RequiredSecret>,
    #[serde(default)]
    pub risk_notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_count_estimate: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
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
