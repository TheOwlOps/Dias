//! Live (network) verification of the verified keyless REMOTE set in
//! the real DiasMarketplace catalog. Ignored by default — CI must not
//! depend on third-party uptime. Run explicitly:
//!
//! ```sh
//! cargo test -p dias-mcp --test live_remote -- --ignored --test-threads=1
//! ```
//!
//! For each verified entry it: parses the REAL repo catalog, derives
//! the installable config from the entry exactly as the Marketplace
//! UI does, live-validates it (connect + initialize + tools/list),
//! installs it into a throwaway manager, and makes one real
//! tools/call.

use dias_mcp::client::{McpManager, McpServerConfig};
use dias_mcp::{validate_config, Catalog, CatalogEntry};

const CATALOG_URL: &str =
    "https://raw.githubusercontent.com/TheOwlOps/DiasMarketplace/main/marketplace.json";

async fn real_catalog() -> Catalog {
    let text = reqwest::Client::new()
        .get(CATALOG_URL)
        .send()
        .await
        .expect("fetch catalog")
        .text()
        .await
        .expect("read catalog");
    serde_json::from_str(&text).expect("catalog parses as dias_mcp::Catalog")
}

fn entry<'a>(catalog: &'a Catalog, id: &str) -> &'a CatalogEntry {
    catalog
        .entries
        .iter()
        .find(|e| e.id == id)
        .unwrap_or_else(|| panic!("entry '{id}' missing from the real catalog"))
}

fn installable_config(e: &CatalogEntry) -> McpServerConfig {
    // Exactly what GET /api/mcp/catalog serves: the config_template,
    // or the config derived from the install hint when it is empty.
    let t = &e.config_template;
    if !t.command.is_empty() || !t.url.is_empty() {
        return t.clone();
    }
    e.derived_config()
        .unwrap_or_else(|| panic!("entry '{}' has no installable config", e.id))
}

#[tokio::test]
#[ignore = "live network test"]
async fn context7_keyless_validate_and_call() {
    let catalog = real_catalog().await;
    let e = entry(&catalog, "context7");
    assert_eq!(e.key_badge, "keyless", "context7 must be labelled keyless");
    let cfg = installable_config(e);
    let report = validate_config(&cfg).await;
    assert!(report.ok, "context7 validate failed: {:?}", report.error);
    assert!(report.tools.iter().any(|t| t == "resolve-library-id"));

    let dir = tempfile::tempdir().unwrap();
    let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
    mgr.upsert_server("Context7", cfg).await.unwrap();
    assert!(mgr.refresh().await.unwrap() >= 2);
    let v = mgr
        .call_tool(
            "Context7",
            "resolve-library-id",
            serde_json::json!({"libraryName": "react", "query": "react hooks"}),
        )
        .await
        .expect("real context7 tool call");
    assert!(v.to_string().contains("/react"), "unexpected result: {v}");
}

#[tokio::test]
#[ignore = "live network test"]
async fn deepwiki_keyless_validate_and_call() {
    let catalog = real_catalog().await;
    let e = entry(&catalog, "deepwiki");
    assert_eq!(e.key_badge, "keyless");
    let cfg = installable_config(e);
    let report = validate_config(&cfg).await;
    assert!(report.ok, "deepwiki validate failed: {:?}", report.error);
    assert!(report.tools.iter().any(|t| t == "read_wiki_structure"));

    let dir = tempfile::tempdir().unwrap();
    let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
    mgr.upsert_server("DeepWiki MCP", cfg).await.unwrap();
    assert!(mgr.refresh().await.unwrap() >= 3);
    let v = mgr
        .call_tool(
            "DeepWiki MCP",
            "read_wiki_structure",
            serde_json::json!({"repoName": "facebook/react"}),
        )
        .await
        .expect("real deepwiki tool call");
    assert!(v.to_string().contains("React"), "unexpected result: {v}");
}

/// MCP-to-API import, end to end: a real hosted OpenAPI spec
/// (Swagger Petstore) goes through the importer, which generates the
/// pinned bridge config; the generated server validates live and
/// serves the spec's tools to the manager (see the in-test note on
/// why the upstream call itself is not asserted from this VM).
#[tokio::test]
#[ignore = "live network test"]
async fn openapi_import_petstore_validates_and_calls() {
    let spec_url = "https://petstore3.swagger.io/api/v3/openapi.json";
    let spec_text = reqwest::Client::new()
        .get(spec_url)
        .send()
        .await
        .expect("fetch petstore spec")
        .text()
        .await
        .expect("spec text");
    let mut spec: serde_json::Value = serde_json::from_str(&spec_text).expect("spec json");
    spec["x-dias-spec-url"] = serde_json::json!(spec_url);
    let preview = dias_mcp::import::import_config(&spec.to_string()).expect("openapi import");
    assert_eq!(preview.dialect, "openapi");
    assert_eq!(preview.servers.len(), 1);
    let cfg = preview.servers[0].config.clone();
    assert!(cfg
        .args
        .iter()
        .any(|a| a.contains("@ivotoby/openapi-mcp-server@")));

    let report = validate_config(&cfg).await;
    assert!(report.ok, "bridge validate failed: {:?}", report.error);
    assert!(!report.tools.is_empty(), "bridge must serve tools");

    let dir = tempfile::tempdir().unwrap();
    let mgr = McpManager::with_config_path(dir.path().join("mcp.json"));
    mgr.upsert_server("petstore", cfg).await.unwrap();
    let served = mgr.refresh().await.unwrap();
    assert!(
        served > 0,
        "the installed bridge must serve tools to the manager"
    );
    // NOTE: a full upstream tools/call is not asserted here — from
    // this VM the bridge's own Node-fetch upstream call is broken by
    // the egress proxy (undici sets a Host header the proxy rejects:
    // "The property 'Host in options.headers' must match the request
    // authority"), and direct egress is blocked. That is a property
    // of this sandbox + the bridge's HTTP client, not of Dias's
    // import/validate path: initialize + tools/list above ran the
    // real spec through the real bridge over Dias's stdio client.
    // On an ordinary user machine (no such proxy) the same generated
    // config is a plain stdio server whose calls go straight to the
    // API. Tracked as an environment limitation in the package report.
}

#[tokio::test]
#[ignore = "live network test"]
async fn linear_entry_present_and_installable_in_real_catalog() {
    let catalog = real_catalog().await;
    let e = entry(&catalog, "linear");
    let cfg = installable_config(e);
    assert_eq!(cfg.url, "https://mcp.linear.app/mcp");
    assert!(cfg.is_http());
}
