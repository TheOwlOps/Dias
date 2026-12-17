//! ToolDeck — deferred tool presentation for the ReAct loop.
//!
//! The problem (AUDIT.md in the tool-search evidence dir): production
//! turns present the FULL scoped schema list (166 builtin+connector
//! tools, more with MCP) to the model at every step. Anthropic's
//! published tool-search data says definitions in a 58-tool setup run
//! ~55K tokens and selection accuracy degrades past ~30–50 available
//! tools. The keyword `ToolSelector` that used to prune the list is
//! not installed by the wiring layer at all, so nothing prunes today.
//!
//! The deck replaces blind presentation with Anthropic's documented
//! client-side pattern, implemented in Dias's own loop so it works
//! with every provider:
//!
//! - **Core set** — a small, principled always-loaded set (turn
//!   plumbing + the empirically hottest tools), presented with full
//!   schemas from step 1.
//! - **Index** — every remaining tool is listed once in the turn's
//!   system prompt (name + one-line description), so the model knows
//!   what exists without paying schema prices for it.
//! - **`search_tools`** — the meta-tool (intercepted by the loop when
//!   the deck is active) ranks the turn's OWN scoped catalog with a
//!   BM25-style scorer and returns up to [`SEARCH_RESULT_LIMIT`] full
//!   schemas; hits are recorded as *discovered* and their schemas join
//!   the presented set for every later step of the turn.
//!
//! Presentation is NOT reachability: the loop still validates and
//! executes a direct call by name against the full scoped list
//! (`Shared::tool_schemas`), and broker classification runs on the
//! real call exactly as before. The deck only decides what the model
//! is *shown*.
//!
//! Scope: the deck is built from one loop's schema list, so a bot can
//! only search within its own tools, and a subagent child's deck
//! covers only its inherited list. Retention within a turn is the
//! deck's `discovered` set; the wiring layer additionally seeds that
//! set from (and harvests it back to) a bounded per-session store.

use std::collections::{HashMap, HashSet};
use std::sync::RwLock;

use serde_json::{json, Value};

use super::super::types::ToolSchema;

/// Lists with MORE than this many scoped tools switch to deferred
/// presentation. At or below it, the full list is presented exactly
/// as before: the saving would be small and Anthropic's accuracy
/// degradation zone starts past ~30–50 available tools. Observed
/// production shapes: template bots carry 4–13 tools, the owner's
/// live bots 11–17 — all untouched; the bot-less path (166+) and
/// large custom lists are the ones that defer.
pub const DEFERRED_TOOL_THRESHOLD: usize = 40;

/// Max full schemas one `search_tools` call returns (Anthropic's
/// tool search likewise defaults to 5 references per search).
pub const SEARCH_RESULT_LIMIT: usize = 5;

/// Always-loaded plumbing: the tools a turn's machinery depends on,
/// whatever the task wording. Intersected with the bot's scoped list
/// (a bot without a tool simply doesn't get it in core).
const PLUMBING_CORE: &[&str] = &[
    // The discovery meta-tool itself — the escape hatch must be
    // reachable without a search.
    "search_tools",
    // Plan tools: the plan-completion gate assumes the model can
    // always tick/repair its plan.
    "update_plan",
    // Delegation: spawn + the background-job poll tools (a job whose
    // handle the model holds must stay pollable without a search).
    "spawn_subagent",
    "subagent_status",
    "subagent_result",
    "subagent_list",
    "subagent_cancel",
    // Memory basics: the standing per-bot memory loop.
    "remember_fact",
    "recall_facts",
    "session_search",
    "learn_from_conversation",
    // Location pair: turn policy answers location questions from
    // context and names these as the sanctioned re-check path.
    "set_user_location",
    "get_current_location",
    // The only sanctioned clock (SHARED_TURN_POLICY names it).
    "date_now",
    // Bot-to-bot DM: group turns coordinate through it; hiding it
    // behind search would tax every group exchange.
    "dm_bot",
    // Work-contract submission: a contracted recipient turn must
    // always be able to submit — the gate at the end of its turn
    // depends on this call existing.
    "work_submit",
];

/// Always-loaded hot set: Anthropic's guidance is to keep the 3–5
/// most frequently used tools non-deferred; these are Dias's
/// (the same names the legacy selector's POPULAR_TOOLS fallback has
/// always front-loaded, minus the heavyweight `deep_research`, which
/// the search router deliberately gates per turn).
const HOT_CORE: &[&str] = &["file_read", "file_write", "shell_run", "web_search", "web_fetch"];

/// One catalog entry for ranking: the token corpora a query scores
/// against.
struct CatalogEntry {
    name: String,
    /// Name tokens (also folded into `corpus` with extra weight).
    name_tokens: Vec<String>,
    /// Full scoring corpus: name tokens (×3), description tokens and
    /// argument-name/argument-description tokens, in order, with
    /// repetition — term frequency is computed over this vec.
    corpus: Vec<String>,
    corpus_len: usize,
}

/// Deferred-presentation state for one loop (one turn; subagent
/// children build their own over their inherited list).
pub struct ToolDeck {
    /// Scoped tool names in catalog order (mirrors the loop's
    /// `tool_schemas` order; the deck never holds schemas itself —
    /// the loop's list stays the single source of truth).
    order: Vec<String>,
    core: HashSet<String>,
    catalog: Vec<CatalogEntry>,
    /// Inverse document frequency per corpus token.
    idf: HashMap<String, f32>,
    avg_len: f32,
    discovered: RwLock<Vec<usize>>,
    enabled: bool,
}

/// Split text into lowercase word tokens on non-alphanumeric
/// boundaries (`session_search` → `session` + `search`). Same rule
/// as `tools::discovery`'s tokenizer.
fn tokens(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Collect the searchable argument text of a parameters schema:
/// property names plus every `description` string, recursively
/// (nested objects / array items included). Anthropic's tool search
/// likewise searches argument names and descriptions.
fn collect_arg_text(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if key == "description" {
                    if let Some(text) = child.as_str() {
                        out.extend(tokens(text));
                    }
                } else if key == "properties" {
                    if let Some(props) = child.as_object() {
                        for prop_name in props.keys() {
                            out.extend(tokens(prop_name));
                        }
                    }
                }
                collect_arg_text(child, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_arg_text(item, out);
            }
        }
        _ => {}
    }
}

impl ToolDeck {
    /// Build the deck over one loop's scoped schema list.
    pub fn build(schemas: &[ToolSchema]) -> Self {
        let mut order = Vec::with_capacity(schemas.len());
        let mut catalog = Vec::with_capacity(schemas.len());
        let mut df: HashMap<String, usize> = HashMap::new();
        let mut total_len = 0usize;
        for schema in schemas {
            order.push(schema.name.clone());
            let name_tokens = tokens(&schema.name);
            let mut corpus: Vec<String> = Vec::new();
            for _ in 0..3 {
                corpus.extend(name_tokens.iter().cloned());
            }
            corpus.extend(tokens(&schema.description));
            collect_arg_text(&schema.parameters, &mut corpus);
            let unique: HashSet<&String> = corpus.iter().collect();
            for token in unique {
                *df.entry(token.clone()).or_insert(0) += 1;
            }
            total_len += corpus.len();
            catalog.push(CatalogEntry {
                name: schema.name.clone(),
                corpus_len: corpus.len(),
                name_tokens,
                corpus,
            });
        }
        let n = catalog.len().max(1) as f32;
        let idf = df
            .iter()
            .map(|(token, freq)| {
                let f = *freq as f32;
                (token.clone(), (1.0 + (n - f + 0.5) / (f + 0.5)).ln())
            })
            .collect();
        let present: HashSet<&str> = order.iter().map(String::as_str).collect();
        let mut core: HashSet<String> = HashSet::new();
        for name in PLUMBING_CORE.iter().chain(HOT_CORE.iter()) {
            if present.contains(name) {
                core.insert(name.to_string());
            }
        }
        Self {
            order,
            core,
            catalog,
            idf,
            avg_len: total_len as f32 / n,
            discovered: RwLock::new(Vec::new()),
            enabled: schemas.len() > DEFERRED_TOOL_THRESHOLD,
        }
    }

    /// Deferred presentation active for this loop.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Core tool names present in this loop's list (catalog order).
    pub fn core_names(&self) -> Vec<String> {
        self.order
            .iter()
            .filter(|name| self.core.contains(*name))
            .cloned()
            .collect()
    }

    /// Append discoveries after the stable core so earlier schema bytes stay cacheable.
    pub fn presented(&self, schemas: &[ToolSchema]) -> Vec<ToolSchema> {
        let discovered = self.discovered.read().unwrap();
        schemas.iter()
            .filter(|s| self.core.contains(&s.name))
            .chain(discovered.iter().filter_map(|&i| schemas.get(i)))
            .cloned()
            .collect()
    }

    /// The system-prompt index block for deferred turns: every
    /// non-core tool by name + one-line description, plus the
    /// loading instructions. `None` when the deck is disabled or
    /// everything is core.
    pub fn index_block(&self, schemas: &[ToolSchema]) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let mut lines: Vec<String> = Vec::new();
        for schema in schemas {
            if self.core.contains(&schema.name) {
                continue;
            }
            lines.push(format!("- {}: {}", schema.name, one_line(&schema.description)));
        }
        if lines.is_empty() {
            return None;
        }
        Some(format!(
            "TOOL LOADING: Only your core tools are loaded with full schemas, to keep this \
             turn fast. The tools below are also yours — you may call any of them, but load \
             its exact input schema first: call `search_tools` with a few keywords describing \
             the capability (e.g. \"send email\", \"stripe payment\"); it returns up to \
             {SEARCH_RESULT_LIMIT} matching tools with full schemas and keeps them loaded \
             for this turn. Never say a capability or tool is unavailable \
             without searching first, and never guess an unloaded tool's arguments.\n\n\
             MORE TOOLS (load schemas with search_tools):\n{}",
            lines.join("\n")
        ))
    }

    /// Rank the scoped catalog against `query` and record the hits
    /// as discovered. Returns the hit schemas (cloned from the loop's
    /// list), best first, at most `limit`.
    pub fn search(&self, schemas: &[ToolSchema], query: &str, limit: usize) -> Vec<ToolSchema> {
        let hits = self.rank(query, limit);
        if hits.is_empty() {
            return Vec::new();
        }
        let by_name: HashMap<&str, &ToolSchema> =
            schemas.iter().map(|s| (s.name.as_str(), s)).collect();
        self.seed(&hits);
        let mut out = Vec::with_capacity(hits.len());
        for name in hits {
            if let Some(schema) = by_name.get(name.as_str()) {
                out.push((*schema).clone());
            }
        }
        out
    }

    /// Ranked hit names for `query` (no discovery recorded).
    pub fn rank(&self, query: &str, limit: usize) -> Vec<String> {
        if limit == 0 {
            return Vec::new();
        }
        let query_norm = query.trim().to_lowercase();
        if query_norm.is_empty() {
            return Vec::new();
        }
        let mut seen = HashSet::new();
        let query_tokens: Vec<String> = tokens(&query_norm)
            .into_iter()
            .filter(|t| seen.insert(t.clone()))
            .collect();
        if query_tokens.is_empty() {
            return Vec::new();
        }
        let mut scored: Vec<(f32, &CatalogEntry)> = self
            .catalog
            .iter()
            .map(|entry| (self.score(entry, &query_norm, &query_tokens), entry))
            .filter(|(s, _)| *s > 0.0)
            .collect();
        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.1.name.cmp(&b.1.name))
        });
        scored
            .into_iter()
            .take(limit)
            .map(|(_, entry)| entry.name.clone())
            .collect()
    }

    fn score(&self, entry: &CatalogEntry, query_norm: &str, query_tokens: &[String]) -> f32 {
        let mut score = 0.0f32;
        // Anchor contract (mirrors tools::discovery::rank_tools):
        // an exact name query always wins outright.
        if entry.name == query_norm {
            score += 1000.0;
        } else if query_norm.len() >= 3 && entry.name.contains(query_norm) {
            score += 500.0;
        }
        // Term frequencies over the corpus, computed once per query
        // token (corpora are a few hundred tokens at most).
        for token in query_tokens {
            if entry.name_tokens.iter().any(|t| t == token) {
                score += 100.0;
            } else if token.len() >= 3
                && (query_tokens.len() == 1 || token.len() >= 4)
                && entry
                    .name_tokens
                    .iter()
                    .any(|t| t.starts_with(token.as_str()))
            {
                // In phrases, short acronyms like CLI must not promote click/clipboard.
                score += 60.0;
            }
            let tf = entry.corpus.iter().filter(|t| *t == token).count() as f32;
            if tf > 0.0 {
                let idf = self.idf.get(token).copied().unwrap_or(0.0);
                // BM25 saturation + length normalization (k1 = 1.2, b = 0.75).
                let norm = 1.0 - 0.75 + 0.75 * (entry.corpus_len as f32 / self.avg_len.max(1.0));
                score += idf * (tf * 2.2) / (tf + 1.2 * norm);
            }
        }
        score
    }

    /// Seed discoveries (session retention: names loaded by earlier
    /// turns of this conversation). Names outside this loop's scoped
    /// list are ignored — a seed can never widen a bot's reach.
    pub fn seed(&self, names: &[String]) {
        let mut discovered = self.discovered.write().unwrap();
        for name in names {
            if self.core.contains(name) {
                continue;
            }
            if let Some(i) = self.order.iter().position(|n| n == name) {
                if !discovered.contains(&i) {
                    discovered.push(i);
                }
            }
        }
    }

    /// Preserve discovery order across turns, including after a session-cache hit.
    pub fn discovered_names(&self) -> Vec<String> {
        self.discovered.read().unwrap().iter().map(|&i| self.order[i].clone()).collect()
    }

    /// Execute a `search_tools` call against the deck and render the
    /// observation in the registry tool's result shape
    /// (`{count, tools: [{name, description, input_schema}]}`), so
    /// the model sees one contract whichever path serves the call.
    /// Returns `(output, is_error)`.
    pub fn execute_search(&self, schemas: &[ToolSchema], args: &Value) -> (String, bool) {
        let Some(query) = args.get("query").and_then(Value::as_str) else {
            return (
                json!({"error": "invalid arguments: missing required string argument 'query'"})
                    .to_string(),
                true,
            );
        };
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(SEARCH_RESULT_LIMIT as u64)
            .clamp(1, SEARCH_RESULT_LIMIT as u64) as usize;
        let hits = self.search(schemas, query, limit);
        let tools: Vec<Value> = hits
            .iter()
            .map(|s| {
                json!({
                    "name": s.name,
                    "description": s.description,
                    "input_schema": s.parameters,
                })
            })
            .collect();
        (json!({"count": tools.len(), "tools": tools}).to_string(), false)
    }
}

/// First line of a description, whitespace-collapsed, capped for the
/// index (the full text is one search away).
/// Cap for one index line's description text. The index rides in
/// EVERY step's system prompt (191-tool production catalog: 174
/// lines); the 2026-11-15 group-diet measurement put the block at
/// 26,723 chars with the old 140-char cap, the single largest
/// block in a group turn's input. 110 chars still carries the
/// verb + object a `search_tools` match needs — the tool NAME is
/// the primary findability signal — and trims ~4k chars (~1k
/// tokens) from every step of every turn.
const INDEX_DESC_CHARS: usize = 110;

fn one_line(description: &str) -> String {
    let first = description.lines().next().unwrap_or("");
    let collapsed = first.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > INDEX_DESC_CHARS {
        let mut out: String = collapsed.chars().take(INDEX_DESC_CHARS).collect();
        out.push('\u{2026}');
        out
    } else {
        collapsed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_caps_index_descriptions_at_the_diet_cap() {
        // The cap is a measured budget (see INDEX_DESC_CHARS): a
        // long description truncates to exactly the cap + ellipsis,
        // a short one rides verbatim, and only the first line is
        // used with whitespace collapsed.
        let long = "x".repeat(300);
        let out = one_line(&long);
        assert_eq!(out.chars().count(), INDEX_DESC_CHARS + 1);
        assert!(out.ends_with('\u{2026}'));
        assert_eq!(one_line("Short and sweet"), "Short and sweet");
        assert_eq!(
            one_line("First  line\nsecond line is dropped"),
            "First line"
        );
    }

    fn ts(name: &str, description: &str) -> ToolSchema {
        ToolSchema {
            name: name.to_string(),
            description: description.to_string(),
            parameters: json!({"type": "object", "properties": {}}),
        }
    }

    /// 45-tool catalog: core plumbing/hot names that exist in the
    /// real registry, one obscure tool, and inert fillers.
    fn big_catalog() -> Vec<ToolSchema> {
        let mut v = vec![
            ts(
                "search_tools",
                "Search the tool catalog by keywords and load matching tool schemas",
            ),
            ts("update_plan", "Create or update the step plan for this task"),
            ts("spawn_subagent", "Delegate a bounded subtask to a subagent"),
            ts("remember_fact", "Store a durable fact in memory"),
            ts("file_read", "Read a file from disk"),
            ts("file_write", "Write a file to disk"),
            ts("shell_run", "Run a shell command"),
            ts("web_search", "Search the web"),
            ts(
                "obscure_quantum_flux",
                "Rebalance the quantum flux capacitor grid harmonics",
            ),
        ];
        for i in 0..36 {
            v.push(ts(
                &format!("filler_tool_{i}"),
                &format!("Inert filler capability number {i} for catalog padding"),
            ));
        }
        v
    }

    #[test]
    fn deck_activates_only_above_threshold() {
        assert!(ToolDeck::build(&big_catalog()).enabled());
        let small: Vec<ToolSchema> =
            (0..13).map(|i| ts(&format!("t{i}"), "x")).collect();
        assert!(!ToolDeck::build(&small).enabled());
        // Exactly at the threshold the full presentation stays.
        let at: Vec<ToolSchema> = (0..DEFERRED_TOOL_THRESHOLD)
            .map(|i| ts(&format!("t{i}"), "x"))
            .collect();
        assert!(!ToolDeck::build(&at).enabled());
    }

    #[test]
    fn presented_starts_as_core_only() {
        let schemas = big_catalog();
        let deck = ToolDeck::build(&schemas);
        let presented = deck.presented(&schemas);
        let names: Vec<&str> = presented.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"search_tools"));
        assert!(names.contains(&"file_read"));
        assert!(!names.contains(&"obscure_quantum_flux"));
        assert!(!names.contains(&"filler_tool_3"));
        assert_eq!(presented.len(), deck.core_names().len());
    }

    #[test]
    fn search_by_description_keywords_finds_obscure_tool() {
        let schemas = big_catalog();
        let deck = ToolDeck::build(&schemas);
        let hits = deck.search(&schemas, "quantum flux capacitor rebalance", 5);
        assert_eq!(
            hits.first().map(|s| s.name.as_str()),
            Some("obscure_quantum_flux")
        );
        // Discovery persists: the schema joins the presented set.
        let presented = deck.presented(&schemas);
        assert!(presented.iter().any(|s| s.name == "obscure_quantum_flux"));
        assert!(deck
            .discovered_names()
            .contains(&"obscure_quantum_flux".to_string()));
    }

    #[test]
    fn exact_name_search_ranks_first() {
        let schemas = big_catalog();
        let deck = ToolDeck::build(&schemas);
        let hits = deck.rank("filler_tool_17", 5);
        assert_eq!(hits.first().map(String::as_str), Some("filler_tool_17"));
    }

    #[test]
    fn nonsense_query_finds_nothing() {
        let schemas = big_catalog();
        let deck = ToolDeck::build(&schemas);
        assert!(deck.rank("zzzqqq nonexistent", 5).is_empty());
    }

    #[test]
    fn search_respects_limit() {
        let schemas = big_catalog();
        let deck = ToolDeck::build(&schemas);
        assert!(deck.rank("filler", 3).len() <= 3);
        assert!(deck.search(&schemas, "filler", 5).len() <= 5);
    }

    #[test]
    fn discoveries_append_and_replay_the_same_schema_prefix() {
        let schemas = big_catalog();
        let deck = ToolDeck::build(&schemas);
        deck.seed(&["filler_tool_3".into()]);
        let prefix = deck.presented(&schemas);
        deck.search(&schemas, "obscure_quantum_flux", 1);
        let expanded = deck.presented(&schemas);
        assert_eq!(expanded.len(), prefix.len() + 1);
        assert_eq!(serde_json::to_vec(&expanded[..prefix.len()]).unwrap(),
                   serde_json::to_vec(&prefix).unwrap());
        let next = ToolDeck::build(&schemas);
        next.seed(&deck.discovered_names());
        assert_eq!(serde_json::to_vec(&next.presented(&schemas)).unwrap(),
                   serde_json::to_vec(&expanded).unwrap());
    }

    #[test]
    fn seed_never_widens_scope() {
        let schemas = big_catalog();
        let deck = ToolDeck::build(&schemas);
        deck.seed(&[
            "obscure_quantum_flux".to_string(),
            "not_a_real_tool".to_string(),
        ]);
        let names = deck.discovered_names();
        assert!(names.contains(&"obscure_quantum_flux".to_string()));
        assert!(!names.contains(&"not_a_real_tool".to_string()));
    }

    #[test]
    fn seeded_browser_tools_are_presented() {
        // A catalog carrying the browser tools plus enough filler to
        // engage the deck: browser tools start deferred (not core),
        // and seeding their names (the wiring layer's computer
        // signal) presents them without a `search_tools` round-trip.
        let mut schemas = big_catalog();
        for name in crate::tools::browser::BROWSER_TOOL_NAMES {
            schemas.push(ts(name, "Browser capability"));
        }
        let deck = ToolDeck::build(&schemas);
        assert!(deck.enabled());
        let before = deck.presented(&schemas);
        assert!(!before.iter().any(|s| s.name == "browser_open"));
        let seed: Vec<String> = crate::tools::browser::BROWSER_TOOL_NAMES
            .iter()
            .map(|s| s.to_string())
            .collect();
        deck.seed(&seed);
        let presented = deck.presented(&schemas);
        for name in crate::tools::browser::BROWSER_TOOL_NAMES {
            assert!(
                presented.iter().any(|s| s.name == *name),
                "seeded browser tool {name} must be presented"
            );
        }
    }

    #[test]
    fn seeded_browser_tools_stay_hidden_when_out_of_scope() {
        // A bot denied every browser tool has a scoped catalog with
        // no browser tools in it at all: seeding their names must
        // present nothing (the seed can never widen reach).
        let schemas = big_catalog();
        let deck = ToolDeck::build(&schemas);
        let seed: Vec<String> = crate::tools::browser::BROWSER_TOOL_NAMES
            .iter()
            .map(|s| s.to_string())
            .collect();
        deck.seed(&seed);
        let presented = deck.presented(&schemas);
        assert!(
            !presented
                .iter()
                .any(|s| crate::tools::browser::BROWSER_TOOL_NAMES.contains(&s.name.as_str()))
        );
        assert!(deck.discovered_names().is_empty());
    }

    #[test]
    fn index_lists_non_core_tools_only() {
        let schemas = big_catalog();
        let deck = ToolDeck::build(&schemas);
        let block = deck.index_block(&schemas).expect("index for big catalog");
        assert!(block.contains("TOOL LOADING"));
        assert!(block.contains("obscure_quantum_flux"));
        // Core tools are presented with schemas, not indexed.
        assert!(!block.lines().any(|l| l.starts_with("- file_read:")));
        // A disabled deck has no index.
        let small: Vec<ToolSchema> =
            (0..5).map(|i| ts(&format!("t{i}"), "x")).collect();
        assert!(ToolDeck::build(&small).index_block(&small).is_none());
    }

    #[test]
    fn execute_search_renders_registry_shape() {
        let schemas = big_catalog();
        let deck = ToolDeck::build(&schemas);
        let (out, is_error) =
            deck.execute_search(&schemas, &json!({"query": "quantum flux"}));
        assert!(!is_error);
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["tools"][0]["name"], "obscure_quantum_flux");
        assert!(v["tools"][0]["input_schema"].is_object());
        // A missing query is an honest argument error, not a panic.
        let (out, is_error) = deck.execute_search(&schemas, &json!({}));
        assert!(is_error);
        assert!(out.contains("missing required string argument 'query'"));
        // The limit clamps to the deck's result cap.
        let (out, _) = deck.execute_search(
            &schemas,
            &json!({"query": "filler", "limit": 25}),
        );
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(v["count"].as_u64().unwrap() <= SEARCH_RESULT_LIMIT as u64);
    }

    /// The production catalog: builtins + connector tools through
    /// the exact schema path a bot-less turn uses (MCP tools join
    /// per-server at runtime and are covered by construction — the
    /// deck is built from whatever list the turn actually has).
    fn live_schemas() -> Vec<ToolSchema> {
        let mut reg = crate::tools::ToolRegistry::with_builtins();
        crate::connectors::ConnectorRegistry::new().register_all_tools(&mut reg);
        crate::wiring::schemas_for_registry(&reg, &crate::server::state::BotTools::All)
    }

    /// Invariant (a) over the LIVE registry: every registered tool
    /// is findable — by its exact name (ranked first) and by
    /// keywords from its own description (inside the returned hit
    /// window). If a future tool's description makes it
    /// unfindable, this test names it.
    #[test]
    fn live_registry_every_tool_findable_by_name_and_description() {
        let schemas = live_schemas();
        assert!(
            schemas.len() > DEFERRED_TOOL_THRESHOLD,
            "standing registry should exceed the deck threshold, got {}",
            schemas.len()
        );
        let deck = ToolDeck::build(&schemas);
        assert!(deck.enabled());

        // (1) Exact name: the anchor contract ranks the tool first.
        for s in &schemas {
            let hits = deck.rank(&s.name, SEARCH_RESULT_LIMIT);
            assert_eq!(
                hits.first().map(String::as_str),
                Some(s.name.as_str()),
                "exact-name search must rank '{}' first (got {:?})",
                s.name,
                hits
            );
        }

        // (2) Description keywords: query = the description's three
        // rarest tokens (document frequency across all
        // descriptions) — the most distinctive words its own
        // documentation offers a searcher. Tokens that are part of
        // some tool's NAME are excluded from the probe: descriptions
        // cross-reference siblings ("use `grep` instead", "prefer
        // this over `dir_list`"), and a name token anchors the
        // ranking to that sibling by design — including it would
        // test the sibling's name anchor, not this tool's
        // findability by capability keywords.
        let mut df: HashMap<String, usize> = HashMap::new();
        for s in &schemas {
            let mut seen = HashSet::new();
            for t in tokens(&s.description) {
                if seen.insert(t.clone()) {
                    *df.entry(t).or_insert(0) += 1;
                }
            }
        }
        let name_tokens: HashSet<String> = schemas
            .iter()
            .flat_map(|s| tokens(&s.name))
            .collect();
        let mut unfindable: Vec<String> = Vec::new();
        let mut no_keywords = 0usize;
        for s in &schemas {
            let mut toks: Vec<String> = Vec::new();
            let mut seen = HashSet::new();
            for t in tokens(&s.description) {
                if name_tokens.contains(&t) {
                    continue;
                }
                if seen.insert(t.clone()) {
                    toks.push(t);
                }
            }
            if toks.is_empty() {
                no_keywords += 1;
                continue;
            }
            toks.sort_by(|a, b| df[a].cmp(&df[b]).then_with(|| a.cmp(b)));
            toks.truncate(3);
            let query = toks.join(" ");
            if !deck.rank(&query, SEARCH_RESULT_LIMIT).iter().any(|h| h == &s.name) {
                unfindable.push(format!("{} (query: {query})", s.name));
            }
        }
        assert_eq!(
            no_keywords, 0,
            "every live tool should carry a searchable description"
        );
        assert!(
            unfindable.is_empty(),
            "tools not findable by their description keywords: {unfindable:?}"
        );
    }

    /// Token accounting for MEASUREMENTS.md, using the codebase's
    /// own estimator (serialized schema JSON chars / 4 — see
    /// `ToolSelector::estimate_tokens`). Prints the numbers; the
    /// assertions pin the shape (deck start-of-turn under half the
    /// full-presentation cost), not exact counts, so registry
    /// growth alone never breaks this test.
    #[test]
    fn live_registry_presentation_measurements() {
        let schemas = live_schemas();
        let deck = ToolDeck::build(&schemas);
        let est = crate::harness::react::ToolSelector::estimate_tokens;

        let full_tokens = est(&schemas);
        let core = deck.presented(&schemas);
        let core_tokens = est(&core);
        let index = deck.index_block(&schemas).expect("index for live catalog");
        let index_tokens = index.len() / 4;
        let start_after = core_tokens + index_tokens;
        let previous_panel = ToolDeck::build(&schemas);
        previous_panel.seed(&schemas.iter()
            .filter(|s| s.name.starts_with("desktop_") && s.name != "desktop_screenshot")
            .map(|s| s.name.clone()).collect::<Vec<_>>());
        let previous = previous_panel.presented(&schemas);
        eprintln!("Skydive baseline: tools={} schemas_and_index={}",
            previous.len(), est(&previous) + index_tokens);

        // A scripted 6-step task: two discoveries (the first two
        // non-core tools in the catalog) land at steps 2 and 4, so
        // steps present [core, core, +A, +A, +A+B, +A+B] plus the
        // index on every step (it rides in the system prompt).
        // Before the deck, every step presented the full list.
        let non_core: Vec<String> = schemas
            .iter()
            .map(|s| s.name.clone())
            .filter(|n| !deck.core_names().contains(n))
            .collect();
        let (disc_a, disc_b) = (non_core[0].clone(), non_core[1].clone());
        let script: Vec<Vec<String>> = vec![
            vec![],
            vec![],
            vec![disc_a.clone()],
            vec![disc_a.clone()],
            vec![disc_a.clone(), disc_b.clone()],
            vec![disc_a.clone(), disc_b.clone()],
        ];
        let mut after_total = 0usize;
        for extra in &script {
            deck.seed(extra);
            after_total += est(&deck.presented(&schemas)) + index_tokens;
        }
        let before_total = full_tokens * script.len();
        // State right after the first discovery (start of step 3).
        deck.seed(&[disc_a.clone()]);
        let after_discovery = est(&deck.presented(&schemas)) + index_tokens;

        eprintln!(
            "MEASUREMENT live registry: tools={} core={} full_tokens={} core_tokens={} \
             index_tokens={} start_after={} start_saving_pct={:.1} \
             after_one_discovery={} six_step_before={} six_step_after={} \
             six_step_saving_pct={:.1}",
            schemas.len(),
            core.len(),
            full_tokens,
            core_tokens,
            index_tokens,
            start_after,
            100.0 * (1.0 - start_after as f64 / full_tokens as f64),
            after_discovery,
            before_total,
            after_total,
            100.0 * (1.0 - after_total as f64 / before_total as f64),
        );
        assert!(
            start_after * 2 < full_tokens,
            "deck start-of-turn ({start_after}) must be under half the full presentation ({full_tokens})"
        );
        assert!(after_total < before_total);
    }
}

