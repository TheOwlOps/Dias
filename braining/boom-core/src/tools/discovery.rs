//! `search_tools`: keyword discovery over the FULL builtin tool catalog.
//!
//! The ReAct tool selector prunes the schema list per turn (only a
//! prompt-relevant subset reaches the model), so a tool the model needs
//! can be invisible in the current turn. This tool is the escape hatch:
//! it lives in the selector's always-visible core set, searches every
//! builtin by name / toolset / description, and returns the matches
//! with their complete input schemas — the model reads the schema from
//! the result and calls the tool by name in the next step.
//!
//! Catalog access: a snapshot injected at construction. The builtin
//! catalog is fixed the moment [`super::ToolRegistry::with_builtins`]
//! returns (the registry is `Arc`-wrapped and never mutated again;
//! dynamic MCP tools are served separately and are not builtins), so a
//! snapshot taken at the end of `with_builtins` can never go stale.
//! Unlike `spawn_subagent` — which needs live harness pieces and is
//! therefore intercepted by the ReAct loop and refuses direct dispatch —
//! this tool works through every dispatch path: the ReAct executor,
//! `/api/tools/run`, and plain registry dispatch in tests.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};

use super::{opt_u64, req_str, schema_of, Tool, ToolError};

/// Tool name as the model uses it.
pub const TOOL_NAME: &str = "search_tools";
/// Toolset this tool registers under.
pub const TOOLSET: &str = "discovery";

const DEFAULT_LIMIT: u64 = 10;
const MAX_LIMIT: u64 = 25;

/// One builtin-catalog entry: everything `search_tools` matches against
/// and returns. Built once by [`super::ToolRegistry::with_builtins`].
#[derive(Debug, Clone)]
pub struct CatalogTool {
    pub name: String,
    pub toolset: String,
    pub description: String,
    pub input_schema: Value,
}

/// The `search_tools` tool: holds the catalog snapshot taken at
/// registry construction time.
pub struct SearchTools {
    catalog: Arc<Vec<CatalogTool>>,
}

impl SearchTools {
    pub fn new(catalog: Arc<Vec<CatalogTool>>) -> Self {
        Self { catalog }
    }

    /// This tool's own catalog entry, so the snapshot handed to
    /// [`SearchTools::new`] includes the tool itself (it is part of
    /// the catalog it searches — searching "search_tools" finds it).
    pub fn self_info() -> CatalogTool {
        let probe = SearchTools::new(Arc::new(Vec::new()));
        CatalogTool {
            name: probe.name().to_string(),
            toolset: TOOLSET.to_string(),
            description: probe.description().to_string(),
            input_schema: probe.schema(),
        }
    }
}

#[async_trait]
impl Tool for SearchTools {
    fn name(&self) -> &str {
        TOOL_NAME
    }

    fn description(&self) -> &str {
        "Search the FULL builtin tool catalog by keyword and get matching tools back with \
         their complete input schemas. Your per-turn tool list is pruned to a relevant \
         subset, so a tool you need may not be listed — use this to discover it: search \
         with words describing the capability (e.g. 'send email', 'search past \
         conversations', 'knowledge base'), read the returned `input_schema`, then call \
         the tool by name. Matches tool names, toolset names and descriptions."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "query",
                    "string",
                    "Keywords describing the capability you need, e.g. 'send a message to a channel', 'read pdf', 'search past conversations'",
                ),
                (
                    "limit",
                    "integer",
                    "Max tools to return (default 10, max 25)",
                ),
            ],
            &["query"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let query = req_str(&args, "query")?;
        let limit = opt_u64(&args, "limit", DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize;
        let hits = rank_tools(&self.catalog, &query, limit);
        let tools: Vec<Value> = hits
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "toolset": t.toolset,
                    "description": t.description,
                    "input_schema": t.input_schema,
                })
            })
            .collect();
        Ok(json!({"count": tools.len(), "tools": tools}))
    }
}

/// Split text into lowercase word tokens on non-alphanumeric boundaries
/// (so `session_search` yields `session` + `search`).
fn tokens(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Score one catalog entry against the query. Ranking contract:
/// exact name match > name substring > name-token match > toolset
/// match > description token overlap.
fn score(tool: &CatalogTool, query_norm: &str, query_tokens: &[String]) -> u32 {
    let name = tool.name.to_lowercase();
    let mut score: u32 = 0;
    if !query_norm.is_empty() {
        if name == query_norm {
            score += 1000;
        } else if query_norm.len() >= 3 && name.contains(query_norm) {
            score += 500;
        }
    }
    let name_tokens = tokens(&tool.name);
    let desc_tokens: HashSet<String> = tokens(&tool.description).into_iter().collect();
    let toolset = tool.toolset.to_lowercase();
    for token in query_tokens {
        if name_tokens.iter().any(|t| t == token) {
            score += 100;
        } else if token.len() >= 3
            && name_tokens.iter().any(|t| t.starts_with(token.as_str()))
        {
            // Partial-name bonus, prefix only: the way a searcher
            // actually truncates a name ("play" → "playwright",
            // "down" → "download"). A raw substring test also fired
            // on suffix accidents — "load" inside "download"/"upload"
            // handed unrelated tools a flat 60 with zero description
            // signal, swamping the tool those words belong to.
            // Mirrors the deck.rs fix (FIX4, commit 17542fef).
            score += 60;
        }
        if toolset == *token {
            score += 50;
        } else if toolset.contains(token.as_str()) {
            score += 25;
        }
        if desc_tokens.contains(token) {
            score += 10;
        }
    }
    score
}

/// Rank the catalog against `query`, best first (ties broken by name
/// for determinism), truncated to `limit`. An empty query — or one no
/// tool scores against — returns an empty vec.
pub fn rank_tools(catalog: &[CatalogTool], query: &str, limit: usize) -> Vec<CatalogTool> {
    let query_norm = query.trim().to_lowercase();
    if query_norm.is_empty() || limit == 0 {
        return Vec::new();
    }
    // Dedupe query tokens, preserving first-seen order.
    let mut seen = HashSet::new();
    let query_tokens: Vec<String> = tokens(&query_norm)
        .into_iter()
        .filter(|t| seen.insert(t.clone()))
        .collect();
    if query_tokens.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(u32, &CatalogTool)> = catalog
        .iter()
        .map(|t| (score(t, &query_norm, &query_tokens), t))
        .filter(|(s, _)| *s > 0)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, t)| t.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, toolset: &str, description: &str) -> CatalogTool {
        CatalogTool {
            name: name.to_string(),
            toolset: toolset.to_string(),
            description: description.to_string(),
            input_schema: json!({"type": "object", "properties": {}}),
        }
    }

    fn names(hits: &[CatalogTool]) -> Vec<&str> {
        hits.iter().map(|t| t.name.as_str()).collect()
    }

    #[test]
    fn search_tools_exact_name_beats_substring_beats_description() {
        let catalog = vec![
            entry("deep_research", "web", "Investigate a topic thoroughly"),
            entry("research", "web", "Look things up"),
            entry("news_reader", "web", "The research desk reads the news"),
        ];
        let hits = rank_tools(&catalog, "research", 10);
        assert_eq!(names(&hits), vec!["research", "deep_research", "news_reader"]);
    }

    #[test]
    fn search_tools_name_match_beats_description_match() {
        let catalog = vec![
            entry("news_reader", "web", "search the archive, search the wire, search everything"),
            entry("web_search", "web", "Find pages on the public internet"),
        ];
        let hits = rank_tools(&catalog, "search", 10);
        assert_eq!(hits[0].name, "web_search");
    }

    #[test]
    fn search_tools_description_phrase_finds_session_search_shape() {
        // Same shape as the real catalog: a description-worded query
        // must surface the tool whose name shares only one token.
        let catalog = vec![
            entry("web_search", "web", "Search the public web for current information"),
            entry(
                "session_search",
                "memory",
                "Search the text of all past conversation messages from earlier conversations",
            ),
            entry("recall_facts", "memory", "Recall distilled long-term facts about the user"),
        ];
        let hits = rank_tools(&catalog, "search past conversations", 10);
        assert_eq!(hits[0].name, "session_search");
    }

    #[test]
    fn search_tools_nonsense_query_returns_empty() {
        let catalog = vec![
            entry("file_read", "file", "Read a file from disk"),
            entry("web_search", "web", "Search the public web"),
        ];
        assert!(rank_tools(&catalog, "zxqwv ukjplm", 10).is_empty());
        assert!(rank_tools(&catalog, "", 10).is_empty());
        assert!(rank_tools(&catalog, "   ", 10).is_empty());
    }

    #[test]
    fn search_tools_limit_is_respected() {
        let catalog: Vec<CatalogTool> = (0..30)
            .map(|i| entry(&format!("tool_{i:02}"), "data", "A helpful tool for tasks"))
            .collect();
        let hits = rank_tools(&catalog, "tool", 5);
        assert_eq!(hits.len(), 5);
    }

    #[test]
    fn search_tools_toolset_match_ranks() {
        let catalog = vec![
            entry("remember_fact", "memory", "Store a fact"),
            entry("file_read", "file", "Read a file; good memory aid"),
        ];
        // "memory" is remember_fact's toolset: it must outrank a mere
        // description mention.
        let hits = rank_tools(&catalog, "memory", 10);
        assert_eq!(hits[0].name, "remember_fact");
    }

    #[test]
    fn search_tools_suffix_substring_earns_no_name_bonus() {
        // Regression mirror of the deck.rs FIX4 case (17542fef): the
        // query token "load" is a suffix substring of "download"/
        // "upload" but a prefix of NOTHING — it must earn no name
        // bonus, or five unrelated file-transfer tools (flat 60 each,
        // zero description signal) outrank the tool whose own
        // description the query words belong to.
        let catalog = vec![
            entry("browser_upload", "web", "Send a file through the browser"),
            entry("gdrive_download", "drive", "Fetch a file from Drive"),
            entry("gdrive_upload", "drive", "Store a file in Drive"),
            entry("ssh_download", "ssh", "Fetch a file from a remote host"),
            entry("ssh_upload", "ssh", "Send a file to a remote host"),
            entry(
                "ingest_knowledge",
                "knowledge",
                "Ingest contributed files into the knowledge base; contributes csv and notes, load them for later recall",
            ),
        ];
        let hits = rank_tools(&catalog, "contributes csv load", 10);
        assert_eq!(names(&hits), vec!["ingest_knowledge"]);
    }

    #[test]
    fn search_tools_prefix_of_name_token_still_earns_bonus() {
        // The prefix path is deliberate and stays: "down" truncates
        // "download" the way a searcher types it, and must outrank a
        // mere description mention. Tokens under 3 chars earn nothing.
        let catalog = vec![
            entry("ssh_download", "ssh", "Fetch a file from a remote host"),
            entry("notes", "misc", "Things to do and write down later"),
        ];
        let hits = rank_tools(&catalog, "down", 10);
        assert_eq!(hits[0].name, "ssh_download");
        let hits = rank_tools(&catalog, "do", 10);
        assert_eq!(names(&hits), vec!["notes"]);
    }
}
