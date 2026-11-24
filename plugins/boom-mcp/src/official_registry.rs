//! Client for the Official MCP Registry
//! (`registry.modelcontextprotocol.io`): live search over the
//! public server directory, npm license lookup, and a typosquat
//! check against the package names Boom already knows from its
//! embedded catalog.
//!
//! Honesty rules:
//! - The registry does not publish licenses, so `license` is only
//!   ever filled from the npm registry for npm packages; anything
//!   else stays `None` ("unknown"), never guessed.
//! - Parsing is tolerant: unknown fields are ignored and entries
//!   without a name are skipped, so a registry schema addition
//!   never breaks search wholesale.

use std::sync::OnceLock;
use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};

pub const REGISTRY_BASE_URL: &str = "https://registry.modelcontextprotocol.io";
pub const NPM_REGISTRY_BASE_URL: &str = "https://registry.npmjs.org";

const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// Bound on any single HTTP payload read here (registry search
/// results and npm package documents can both be sizeable; this
/// matches the remote-catalog cap).
const MAX_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RegistryPackage {
    /// `"npm"` | `"pypi"` | `"oci"` | other, from the registry's
    /// `registryType`.
    pub ecosystem: String,
    pub identifier: String,
    pub version: String,
    pub transport: String,
    /// Names only — values never leave the registry document.
    pub env_names: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RegistryRemote {
    pub transport: String,
    pub url: String,
    /// Names only.
    pub header_names: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RegistryServer {
    /// The registry's canonical server name (`server.name`).
    pub id: String,
    pub description: String,
    pub repo_url: Option<String>,
    pub version: Option<String>,
    /// Filled only for npm packages via the npm registry; `None`
    /// means "unknown", not "unlicensed".
    pub license: Option<String>,
    pub packages: Vec<RegistryPackage>,
    pub remotes: Vec<RegistryRemote>,
    pub typosquat_warning: Option<String>,
}

// ---------------------------------------------------------------------
// Raw registry wire shape (tolerant: everything optional, unknown
// fields ignored by serde default)
// ---------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct RawRegistryResponse {
    #[serde(default)]
    servers: Vec<RawServerEntry>,
}

#[derive(Debug, Deserialize)]
struct RawServerEntry {
    server: RawServer,
}

#[derive(Debug, Deserialize)]
struct RawServer {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    repository: Option<RawRepository>,
    #[serde(default)]
    packages: Vec<RawPackage>,
    #[serde(default)]
    remotes: Vec<RawRemote>,
}

#[derive(Debug, Deserialize)]
struct RawRepository {
    #[serde(default)]
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawPackage {
    #[serde(default, rename = "registryType")]
    registry_type: String,
    #[serde(default)]
    identifier: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    transport: Option<RawTransport>,
    #[serde(default, rename = "environmentVariables")]
    environment_variables: Vec<RawNamed>,
}

#[derive(Debug, Deserialize)]
struct RawTransport {
    #[serde(default, rename = "type")]
    transport_type: String,
}

#[derive(Debug, Deserialize)]
struct RawRemote {
    #[serde(default, rename = "type")]
    remote_type: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    headers: Vec<RawNamed>,
}

#[derive(Debug, Deserialize)]
struct RawNamed {
    #[serde(default)]
    name: String,
}

/// Transport to assume when a package carries none: local package
/// ecosystems run over stdio; OCI images are not spawned the same
/// way, so they keep their own label.
fn fallback_transport(ecosystem: &str) -> String {
    match ecosystem {
        "oci" => "oci".to_string(),
        _ => "stdio".to_string(),
    }
}

/// Parse one registry search payload into [`RegistryServer`]s.
/// Pure — no network, no enrichment (license / typosquat are
/// layered on by [`search_official_registry`]).
fn parse_registry_payload(raw: &str, limit: u32) -> Result<Vec<RegistryServer>, String> {
    let parsed: RawRegistryResponse =
        serde_json::from_str(raw).map_err(|e| format!("registry payload does not parse: {e}"))?;
    let mut out = Vec::new();
    for entry in parsed.servers {
        let server = entry.server;
        let Some(name) = server.name.filter(|n| !n.trim().is_empty()) else {
            continue; // an entry without a name has no installable identity
        };
        let packages = server
            .packages
            .into_iter()
            .filter(|p| !p.identifier.trim().is_empty())
            .map(|p| {
                let transport = p
                    .transport
                    .map(|t| t.transport_type)
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| fallback_transport(&p.registry_type));
                RegistryPackage {
                    ecosystem: p.registry_type,
                    identifier: p.identifier,
                    version: p.version,
                    transport,
                    env_names: p
                        .environment_variables
                        .into_iter()
                        .map(|v| v.name)
                        .filter(|n| !n.is_empty())
                        .collect(),
                }
            })
            .collect();
        let remotes = server
            .remotes
            .into_iter()
            .filter(|r| !r.url.trim().is_empty())
            .map(|r| RegistryRemote {
                transport: r.remote_type,
                url: r.url,
                header_names: r
                    .headers
                    .into_iter()
                    .map(|h| h.name)
                    .filter(|n| !n.is_empty())
                    .collect(),
            })
            .collect();
        out.push(RegistryServer {
            id: name,
            description: server.description,
            repo_url: server.repository.and_then(|r| r.url).filter(|u| !u.is_empty()),
            version: server.version.filter(|v| !v.is_empty()),
            license: None,
            packages,
            remotes,
            typosquat_warning: None,
        });
        if limit > 0 && out.len() >= limit as usize {
            break;
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------
// Typosquat check (pure)
// ---------------------------------------------------------------------

/// Classic Levenshtein edit distance over chars.
fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur: Vec<usize> = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Warn when `identifier` is a near-miss (edit distance 1–2) of a
/// known package name without being that name — the classic
/// typosquat shape. An exact match against ANY known name is the
/// real package, never a warning.
pub fn typosquat_warning(identifier: &str, known_packages: &[String]) -> Option<String> {
    if identifier.is_empty() || known_packages.is_empty() {
        return None;
    }
    if known_packages.iter().any(|k| k == identifier) {
        return None;
    }
    for known in known_packages {
        let dist = levenshtein(identifier, known);
        if (1..=2).contains(&dist) {
            return Some(format!(
                "package '{identifier}' is very similar to known package '{known}' — possible typosquat; verify the publisher before installing"
            ));
        }
    }
    None
}

/// Package identifiers Boom already knows: every install-hint
/// package and every package spec extractable from the embedded
/// catalog's templates. Loaded once.
fn known_packages() -> &'static [String] {
    static KNOWN: OnceLock<Vec<String>> = OnceLock::new();
    KNOWN.get_or_init(|| {
        let mut out: Vec<String> = Vec::new();
        let mut push = |name: String| {
            if !name.is_empty() && !out.contains(&name) {
                out.push(name);
            }
        };
        for entry in &crate::catalog::catalog().entries {
            if let Some(hint) = &entry.install {
                push(hint.package.clone());
            }
            for spec in crate::import::package_specs(&entry.effective_template()) {
                let (name, _) = crate::import::parse_package_spec(&spec);
                push(name);
            }
        }
        out
    })
}

// ---------------------------------------------------------------------
// HTTP (same discipline as catalog_remote::fetch_text)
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

/// Percent-encode a query value (RFC 3986 unreserved set kept).
fn url_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The npm registry document path for a package: scoped names are
/// fetched as `%40scope%2Fname` per the registry's own convention.
fn npm_document_path(identifier: &str) -> String {
    if identifier.starts_with('@') {
        identifier.replace('@', "%40").replace('/', "%2F")
    } else {
        url_encode(identifier)
    }
}

/// License of an npm package from its registry document:
/// `license` as a plain string, or as the legacy `{type, url}`
/// object. Any failure or absence yields `None` — unknown, never
/// invented.
async fn fetch_npm_license(client: &reqwest::Client, identifier: &str) -> Option<String> {
    let url = format!("{NPM_REGISTRY_BASE_URL}/{}", npm_document_path(identifier));
    let raw = fetch_text(client, &url).await.ok()?;
    let doc: serde_json::Value = serde_json::from_str(&raw).ok()?;
    match doc.get("license")? {
        serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
        serde_json::Value::Object(obj) => obj
            .get("type")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        _ => None,
    }
}

/// Search the Official MCP Registry. Returns the first page of
/// results (at most `limit`), enriched with npm licenses and
/// typosquat warnings against the embedded catalog's packages.
pub async fn search_official_registry(
    query: &str,
    limit: u32,
) -> Result<Vec<RegistryServer>, String> {
    let client = reqwest::Client::builder()
        .timeout(FETCH_TIMEOUT)
        .build()
        .map_err(|e| format!("could not build HTTP client: {e}"))?;
    let url = format!(
        "{REGISTRY_BASE_URL}/v0/servers?search={}&limit={}",
        url_encode(query),
        limit
    );
    let raw = fetch_text(&client, &url).await?;
    let mut servers = parse_registry_payload(&raw, limit)?;
    let known = known_packages();
    for server in &mut servers {
        for package in &server.packages {
            if server.typosquat_warning.is_none() {
                server.typosquat_warning = typosquat_warning(&package.identifier, known);
            }
        }
        // License: only the FIRST npm package is looked up, to
        // bound the number of registry.npmjs.org requests.
        if let Some(npm_pkg) = server
            .packages
            .iter()
            .find(|p| p.ecosystem == "npm")
            .map(|p| p.identifier.clone())
        {
            server.license = fetch_npm_license(&client, &npm_pkg).await;
        }
    }
    Ok(servers)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real payload recorded from the live registry
    /// (`GET /v0/servers?search=memory&limit=5`, 2026-11-24).
    const SAMPLE: &str = include_str!("../tests/fixtures/w2-registry-sample.json");

    #[test]
    fn parses_recorded_registry_sample() {
        let servers = parse_registry_payload(SAMPLE, 50).expect("sample parses");
        assert_eq!(servers.len(), 5, "sample carries 5 servers");
        let first = &servers[0];
        assert_eq!(first.id, "ai.alexein/memory");
        assert_eq!(
            first.description,
            "Persistent personal memory for AI assistants: search what you told it before and save new facts."
        );
        assert_eq!(first.version.as_deref(), Some("1.0.0"));
        // This entry has no `repository` and no `packages` in the
        // recorded payload: both must come out empty/None, and the
        // license stays unknown (no enrichment in the pure parse).
        assert_eq!(first.repo_url, None);
        assert!(first.packages.is_empty());
        assert_eq!(first.license, None);
        assert_eq!(first.typosquat_warning, None);
        assert_eq!(first.remotes.len(), 1);
        assert_eq!(first.remotes[0].transport, "streamable-http");
        assert_eq!(first.remotes[0].url, "https://api.alexein.ai/v1/mcp");
        assert!(first.remotes[0].header_names.is_empty());
        // Second entry carries a repository with a subfolder.
        let second = &servers[1];
        assert_eq!(second.id, "ai.brainmemory/brain");
        assert_eq!(
            second.repo_url.as_deref(),
            Some("https://github.com/omelas-tech/brain")
        );
        assert_eq!(second.version.as_deref(), Some("0.4.0"));
    }

    #[test]
    fn limit_caps_results_and_nameless_entries_are_skipped() {
        let raw = r#"{"servers":[
            {"server":{"description":"no name here"}},
            {"server":{"name":"a/one","description":"one"}},
            {"server":{"name":"a/two","description":"two"}}
        ]}"#;
        let servers = parse_registry_payload(raw, 1).unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].id, "a/one");
    }

    #[test]
    fn parses_packages_and_remote_headers() {
        let raw = r#"{"servers":[{"server":{
            "name":"io.example/demo",
            "description":"demo",
            "version":"2.0.0",
            "repository":{"url":"https://github.com/example/demo","source":"github"},
            "packages":[
                {"registryType":"npm","identifier":"@example/demo-mcp","version":"2.0.0",
                 "transport":{"type":"stdio"},
                 "environmentVariables":[{"name":"DEMO_API_KEY","description":"key"}]},
                {"registryType":"pypi","identifier":"demo-mcp","version":"1.0.0",
                 "environmentVariables":[]},
                {"registryType":"oci","identifier":"ghcr.io/example/demo:1.0.0","version":"1.0.0",
                 "transport":{"type":"stdio"}}
            ],
            "remotes":[
                {"type":"sse","url":"https://example.com/sse",
                 "headers":[{"name":"Authorization"}]}
            ]
        }}]}"#;
        let servers = parse_registry_payload(raw, 10).unwrap();
        let s = &servers[0];
        assert_eq!(s.packages.len(), 3);
        assert_eq!(s.packages[0].ecosystem, "npm");
        assert_eq!(s.packages[0].identifier, "@example/demo-mcp");
        assert_eq!(s.packages[0].version, "2.0.0");
        assert_eq!(s.packages[0].transport, "stdio");
        assert_eq!(s.packages[0].env_names, vec!["DEMO_API_KEY"]);
        // Missing transport falls back by ecosystem.
        assert_eq!(s.packages[1].ecosystem, "pypi");
        assert_eq!(s.packages[1].transport, "stdio");
        assert_eq!(s.packages[2].ecosystem, "oci");
        assert_eq!(s.remotes[0].transport, "sse");
        assert_eq!(s.remotes[0].header_names, vec!["Authorization"]);
    }

    #[test]
    fn oci_package_without_transport_keeps_oci_label() {
        let raw = r#"{"servers":[{"server":{"name":"io.example/oci","description":"d",
            "packages":[{"registryType":"oci","identifier":"ghcr.io/x/y:1","version":"1"}]}}]}"#;
        let servers = parse_registry_payload(raw, 10).unwrap();
        assert_eq!(servers[0].packages[0].transport, "oci");
    }

    #[test]
    fn typosquat_exact_match_is_none() {
        let known = vec!["lodash".to_string()];
        assert_eq!(typosquat_warning("lodash", &known), None);
    }

    #[test]
    fn typosquat_one_and_two_edits_warn() {
        let known = vec!["lodash".to_string()];
        let one = typosquat_warning("lodahs", &known).expect("distance 2 swap warns");
        assert!(one.contains("lodash"), "warning names the known package: {one}");
        let two = typosquat_warning("lodazz", &known).expect("distance 2 warns");
        assert!(two.contains("lodazz") && two.contains("lodash"));
        let one_edit = typosquat_warning("lodas", &known).expect("distance 1 warns");
        assert!(one_edit.contains("lodash"));
    }

    #[test]
    fn typosquat_unrelated_and_empty_known_are_none() {
        let known = vec!["lodash".to_string()];
        assert_eq!(typosquat_warning("express", &known), None);
        assert_eq!(typosquat_warning("lodash", &[]), None);
        assert_eq!(typosquat_warning("", &known), None);
    }

    #[test]
    fn typosquat_exact_match_wins_over_near_neighbour() {
        // "lodash" is itself known AND within distance 2 of
        // "lodash-es": the exact match must win.
        let known = vec!["lodash-es".to_string(), "lodash".to_string()];
        assert_eq!(typosquat_warning("lodash", &known), None);
    }

    #[test]
    fn known_packages_come_from_embedded_catalog() {
        let known = known_packages();
        assert!(
            known.iter().any(|k| k == "@modelcontextprotocol/server-memory"),
            "embedded catalog's memory package must be known: {known:?}"
        );
        // …and the real name itself never warns.
        assert_eq!(
            typosquat_warning("@modelcontextprotocol/server-memory", known),
            None
        );
    }

    #[test]
    fn npm_document_path_encodes_scopes() {
        assert_eq!(npm_document_path("@scope/pkg"), "%40scope%2Fpkg");
        assert_eq!(npm_document_path("lodash"), "lodash");
    }

    #[tokio::test]
    #[ignore = "live network test: hits registry.modelcontextprotocol.io"]
    async fn live_search_memory() {
        let servers = search_official_registry("memory", 5)
            .await
            .expect("live registry search succeeds");
        assert!(!servers.is_empty(), "live search must return results");
        assert!(
            servers
                .iter()
                .any(|s| !s.packages.is_empty() || !s.remotes.is_empty()),
            "at least one live result must carry packages or remotes"
        );
    }
}
