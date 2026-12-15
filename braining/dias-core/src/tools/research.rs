//! `deep_research` — broad + deep web research in ONE tool call.
//!
//! Why this exists: plain `web_search` does a single lookup and leaves the
//! chaining to the calling model — models quit early, fetch one JS-walled
//! page, and answer thin. This tool runs a fixed research pipeline instead:
//!
//! 1. **Plan** — one LLM call splits the question into sub-queries.
//! 2. **Broaden** — every sub-query is searched IN PARALLEL via the same
//!    backends `web_search` uses (with the same simplify-retry and junk
//!    filter), hits are merged, de-duplicated and ranked by how many
//!    sub-queries pointed at them.
//! 3. **Read** — the top sources are fetched in parallel.
//! 4. **Digest** — one small LLM call per source extracts the facts that
//!    bear on the question (figures and dates kept verbatim).
//! 5. **Deepen** (`depth="deep"` only) — one gap-check call names what is
//!    still missing; up to 3 follow-up queries run through steps 2–4.
//!
//! The tool is a READ-ONLY fan-out worker: it never writes the final
//! answer. The calling model stays the single decision thread and answers
//! from the evidence pack this tool returns — the shape the multi-agent
//! literature converges on (fan-out for reads, one synthesis thread,
//! corroboration preferred over volume).
//!
//! LLM access: the wiring layer installs [`RESEARCH_LLM`] as a task-local
//! for the duration of a turn (same pattern as `PLAN_CONTEXT`), a factory
//! that rebuilds the turn's own provider/model — including per-bot
//! overrides — so research plans and digests run on the user's real
//! provider. Outside a wired turn (tests, MCP) the factory is absent and
//! the tool degrades honestly: raw queries, snippet/excerpt digests, and
//! a note in the pack saying so.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::future::join_all;
use serde_json::{json, Value};

use super::web::{
    fetch_page_text, filter_relevant, query_is_news, region_for, search_all, simplify_query,
    Region, SearchHit,
};
use super::{opt_str, req_str, schema_of, Tool, ToolError};
use crate::harness::types::{LlmClient, Message};

/// Factory that builds the current turn's LLM client on demand.
pub type ResearchLlmFactory = dyn Fn() -> Option<Arc<dyn LlmClient>> + Send + Sync;

tokio::task_local! {
    /// Installed by the wiring layer for the duration of a turn.
    pub static RESEARCH_LLM: Arc<ResearchLlmFactory>;
}

/// The turn's LLM client, if the wiring layer installed the factory.
fn llm_client() -> Option<Arc<dyn LlmClient>> {
    RESEARCH_LLM.try_with(|f| f()).ok().flatten()
}

/// The model id of the turn's LLM client, when the wiring layer
/// installed the factory and the client names its model. Tools that
/// send work to the model mid-task (e.g. video frame captions)
/// declare this in their results so the destination is auditable.
pub(crate) fn llm_model_id() -> Option<String> {
    llm_client().and_then(|c| c.model_id())
}

/// One completion with explicit messages through the turn's LLM;
/// `None` on any failure (callers degrade). Shared with other tools
/// that need the model mid-task (e.g. `analyze_image` sends a message
/// carrying an image through this exact path).
pub(crate) async fn complete_with_messages(messages: &[Message]) -> Option<String> {
    let client = llm_client()?;
    let out = client.complete(messages).await.ok()?;
    let out = out.trim().to_string();
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// One planning/digest completion; `None` on any failure (callers degrade).
/// Shared with `research_qa` so claim extraction runs on the same
/// task-local turn LLM — no second LLM path.
pub(crate) async fn llm_complete(system: &str, user: &str) -> Option<String> {
    let msgs = vec![Message::system(system), Message::user(user)];
    complete_with_messages(&msgs).await
}

// ---------------------------------------------------------------------------
// Pure helpers (unit-tested)
// ---------------------------------------------------------------------------

/// Parse an LLM query plan: a JSON array of strings, possibly wrapped in
/// prose or code fences. Falls back to treating non-empty lines as
/// queries. De-duplicates (case-insensitive), trims, caps at `max`.
pub(crate) fn parse_query_plan(raw: &str, max: usize) -> Vec<String> {
    let mut items: Vec<String> = Vec::new();
    if let (Some(a), Some(b)) = (raw.find('['), raw.rfind(']')) {
        if b > a {
            if let Ok(v) = serde_json::from_str::<Vec<String>>(&raw[a..=b]) {
                items = v;
            }
        }
    }
    if items.is_empty() {
        items = raw
            .lines()
            .map(|l| {
                l.trim()
                    .trim_start_matches(['-', '*', '•'])
                    .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.')
                    .trim()
                    .trim_matches('"')
                    .to_string()
            })
            .filter(|l| l.chars().count() >= 3)
            .collect();
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for it in items {
        let it = it.trim().to_string();
        if it.is_empty() || !seen.insert(it.to_lowercase()) {
            continue;
        }
        out.push(it);
        if out.len() >= max {
            break;
        }
    }
    out
}

/// A search hit merged across sub-queries.
pub(crate) struct RankedSource {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub score: usize,
    pub via: Vec<String>,
}

/// Merge per-query hit lists: one entry per URL, scored by result
/// position summed over every sub-query that surfaced it (a source two
/// different angles agree on outranks a source one angle found).
pub(crate) fn merge_hits(per_query: Vec<(String, Vec<SearchHit>)>) -> Vec<RankedSource> {
    let mut by_url: HashMap<String, RankedSource> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for (query, hits) in per_query {
        let n = hits.len();
        for (idx, hit) in hits.into_iter().enumerate() {
            let entry = by_url.entry(hit.url.clone()).or_insert_with(|| {
                order.push(hit.url.clone());
                RankedSource {
                    title: hit.title.clone(),
                    url: hit.url.clone(),
                    snippet: hit.snippet.clone(),
                    score: 0,
                    via: Vec::new(),
                }
            });
            entry.score += n.saturating_sub(idx);
            if !entry.via.contains(&query) {
                entry.via.push(query.clone());
            }
            if entry.snippet.is_empty() && !hit.snippet.is_empty() {
                entry.snippet = hit.snippet.clone();
            }
        }
    }
    let mut out: Vec<RankedSource> = order
        .into_iter()
        .filter_map(|u| by_url.remove(&u))
        .collect();
    out.sort_by(|a, b| b.score.cmp(&a.score));
    out
}

/// Char-boundary-safe truncation with an ellipsis marker.
pub(crate) fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max).collect();
    format!("{cut}…")
}

/// Render the evidence pack the calling model answers from.
pub(crate) fn render_pack(
    question: &str,
    sub_queries: &[String],
    sources: &[SourceDigest],
    notes: &[String],
) -> String {
    render_pack_with_qa(question, sub_queries, sources, notes, None)
}

/// [`render_pack`] plus an optional research-QA verdict section,
/// inserted after the evidence and before the citation instruction
/// (which always stays last, unchanged).
pub(crate) fn render_pack_with_qa(
    question: &str,
    sub_queries: &[String],
    sources: &[SourceDigest],
    notes: &[String],
    qa_section: Option<&str>,
) -> String {
    let mut out = String::new();
    out.push_str("RESEARCH EVIDENCE PACK\n");
    out.push_str(&format!("Question: {question}\n"));
    out.push_str(&format!(
        "Sub-queries searched: {}\n",
        sub_queries.join(" | ")
    ));
    out.push_str(&format!("Sources read: {}\n\n", sources.len()));
    for (i, s) in sources.iter().enumerate() {
        out.push_str(&format!("[{}] {} — {}\n", i + 1, s.title, s.url));
        out.push_str(&format!("    Found via: {}\n", s.via.join("; ")));
        out.push_str(&format!("    {}\n\n", s.digest.replace('\n', "\n    ")));
    }
    for n in notes {
        out.push_str(&format!("Note: {n}\n"));
    }
    if let Some(qa) = qa_section {
        out.push_str("\n");
        out.push_str(qa);
    }
    out.push_str(
        "\nAnswer the user's question from THIS evidence. Prefer facts supported by 2+ \
         independent sources; flag single-source facts as such. Cite sources inline as [n] \
         and include the URL. If part of the question is not covered by the pack, say so \
         plainly instead of filling the gap from memory.",
    );
    out
}

// ---------------------------------------------------------------------------
// Pipeline
// ---------------------------------------------------------------------------

/// One source after fetching + digesting.
#[derive(Debug, Clone)]
pub(crate) struct SourceDigest {
    pub title: String,
    pub url: String,
    pub via: Vec<String>,
    pub digest: String,
    /// The fetched page text (capped), kept alongside the digest so the
    /// research-QA layer can machine-check claim quotes against the
    /// exact text the digest was made from. Empty when the fetch failed.
    pub fetched_text: String,
}

/// Format per-channel search failures as ONE evidence-pack note
/// (de-duplicated), or `None` when nothing failed. M6c: failures
/// used to be bound as `_failures` and dropped entirely, so a
/// degraded search looked identical to a complete one.
pub(crate) fn search_failure_note(failures: &[String]) -> Option<String> {
    let mut uniq: Vec<&str> = Vec::new();
    for f in failures {
        if !uniq.contains(&f.as_str()) {
            uniq.push(f.as_str());
        }
    }
    if uniq.is_empty() {
        None
    } else {
        Some(format!(
            "Some search channels failed during research: {}",
            uniq.join("; ")
        ))
    }
}

/// Search one query with the web_search quality rules: simplify-retry
/// when the backend answers a conversational query with almost nothing,
/// then drop zero-overlap junk hits. `region` localizes every channel;
/// the Google News channel joins for news-shaped queries or any
/// explicit region (dated headlines are the verification payload).
/// Also returns the per-channel failure notes from BOTH fan-outs
/// (M6c) so callers can surface a degraded search honestly.
async fn search_one(query: &str, region: &Region) -> (Vec<SearchHit>, usize, Vec<String>) {
    let want_news = query_is_news(query) || !region.code.is_empty();
    let (hits, _sources, mut failures, up) = search_all(query, 6, 20, region, want_news).await;
    if hits.len() < 2 {
        if let Some(simple) = simplify_query(query) {
            let (h2, _s, f2, up2) = search_all(&simple, 6, 20, region, want_news).await;
            failures.extend(f2);
            if h2.len() > hits.len() {
                return (filter_relevant(query, h2), up.max(up2), failures);
            }
        }
    }
    (filter_relevant(query, hits), up, failures)
}

/// Run a batch of sub-queries in parallel; returns merged ranked sources,
/// how many search backends answered at all (0 = all down), and the
/// per-channel failures across the whole round (M6c).
async fn search_round(
    queries: &[String],
    region: &Region,
) -> (Vec<RankedSource>, usize, Vec<String>) {
    let futs = queries.iter().map(|q| search_one(q, region));
    let results = join_all(futs).await;
    let mut backends_up = 0usize;
    let mut per_query = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    for (q, (hits, up, f)) in queries.iter().zip(results) {
        backends_up = backends_up.max(up);
        failures.extend(f);
        per_query.push((q.clone(), hits));
    }
    (merge_hits(per_query), backends_up, failures)
}

/// Fetch + digest the top `cap` ranked sources in parallel. Sources that
/// fail to fetch keep a snippet-based digest rather than disappearing.
async fn digest_sources(
    question: &str,
    ranked: Vec<RankedSource>,
    cap: usize,
    have_llm: bool,
) -> Vec<SourceDigest> {
    let top: Vec<RankedSource> = ranked.into_iter().take(cap).collect();
    let futs = top.into_iter().map(|src| async move {
        let fetched = fetch_page_text(&src.url, 25).await.unwrap_or_default();
        let digest = if have_llm && !fetched.is_empty() {
            let prompt = format!(
                "Question: {question}\nSource title: {}\nURL: {}\n\nPage content:\n{}",
                src.title,
                src.url,
                truncate_chars(&fetched, 6_000)
            );
            llm_complete(DIGEST_SYSTEM, &prompt)
                .await
                .map(|d| truncate_chars(&d, 1_200))
                .unwrap_or_else(|| fallback_digest(&src, &fetched))
        } else {
            fallback_digest(&src, &fetched)
        };
        SourceDigest {
            title: src.title,
            url: src.url,
            via: src.via,
            digest,
            fetched_text: truncate_chars(&fetched, 8_000),
        }
    });
    join_all(futs).await
}

/// Digest used when no LLM is available (or a digest call failed):
/// the search snippet plus the opening of the fetched page.
fn fallback_digest(src: &RankedSource, fetched: &str) -> String {
    let mut parts = Vec::new();
    if !src.snippet.is_empty() {
        parts.push(src.snippet.clone());
    }
    if !fetched.is_empty() {
        parts.push(truncate_chars(fetched, 700));
    }
    if parts.is_empty() {
        "(no readable content)".to_string()
    } else {
        parts.join(" — ")
    }
}

const PLAN_SYSTEM: &str = "You plan web research. Reply with ONLY a JSON array of search-query \
strings — no prose, no code fence. Each query must be keyword-style (search engines punish \
full-sentence questions), 3-9 words. Cover different angles of the question: the fact itself, \
official/primary sources, recent developments, and an English variant when the question is \
not in English.";

const DIGEST_SYSTEM: &str = "You extract evidence from a web page for a research question. \
Reply with compact bullet lines of ONLY the facts that bear on the question. Keep every \
figure, name and date exactly as written in the page, and include the date the page itself \
reports when it shows one. If the page has no relevant facts, reply exactly: no relevant facts.";

const GAP_SYSTEM: &str = "You audit research coverage. Given the question and the evidence \
collected so far, reply with ONLY a JSON array of up to 3 NEW keyword-style search queries \
for aspects still missing or supported by just one source. Reply [] when coverage is enough.";

// ---------------------------------------------------------------------------
// Tool
// ---------------------------------------------------------------------------

pub struct DeepResearch;

#[async_trait]
impl Tool for DeepResearch {
    fn name(&self) -> &str {
        "deep_research"
    }

    fn description(&self) -> &str {
        "Research a question broadly AND deeply in one call: it plans sub-queries, searches \
         them in parallel, reads the best sources, digests each one, and (in deep mode) runs a \
         second round for whatever is still missing — then returns one evidence pack with \
         citations to answer from. Use for multi-part, comparison, survey or 'research / \
         deep-dive' questions and anything needing several different current facts. Do NOT use \
         for a single quick fact (use `web_search`) or when you already have the exact URL \
         (use `web_fetch`). This tool is SLOW and thorough (tens of seconds to minutes) — \
         that is the trade for depth; call it once per question, not repeatedly."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                ("question", "string", "The full research question, in the user's own words"),
                (
                    "depth",
                    "string",
                    "\"standard\" (default): plan + parallel search + read + digest. \"deep\": adds a gap-check and a second search round",
                ),
                (
                    "region",
                    "string",
                    "Country code (in, vn, us, gb, jp, kr, cn, ...) to research that country's editions of every channel. Default: global",
                ),
            ],
            &["question"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let question = req_str(&args, "question")?;
        let deep = opt_str(&args, "depth", "standard") == "deep";
        let region = region_for(opt_str(&args, "region", ""));
        let have_llm = llm_client().is_some();
        let mut notes: Vec<String> = Vec::new();

        // 1. Plan.
        let plan_max = if deep { 7 } else { 5 };
        let mut sub_queries = if have_llm {
            let ask = format!(
                "Question: {question}\nReturn at most {plan_max} sub-queries."
            );
            match llm_complete(PLAN_SYSTEM, &ask).await {
                Some(raw) => parse_query_plan(&raw, plan_max),
                None => Vec::new(),
            }
        } else {
            Vec::new()
        };
        if sub_queries.is_empty() {
            sub_queries = vec![question.clone()];
            if let Some(simple) = simplify_query(&question) {
                sub_queries.push(simple);
            }
            if have_llm {
                notes.push(
                    "LLM planning returned nothing usable; searched the raw question instead."
                        .to_string(),
                );
            } else {
                notes.push(
                    "No turn LLM available: searched raw queries and used snippet/excerpt \
                     digests instead of LLM digests."
                        .to_string(),
                );
            }
        }

        // Deep plans must carry a counter-evidence angle (research-QA
        // P1): append one criticism/debunk sub-query when the plan has
        // none — the deep cap grows by exactly this one query.
        if deep {
            sub_queries = super::research_qa::ensure_counter_angle(sub_queries, &question);
        }

        // 2–4. Broaden, read, digest.
        let fetch_cap = if deep { 10 } else { 6 };
        let (ranked, backends_up, round_failures) = search_round(&sub_queries, &region).await;
        if let Some(note) = search_failure_note(&round_failures) {
            notes.push(note);
        }
        if backends_up == 0 {
            return Err(ToolError::Other(
                "deep_research: every search backend is unreachable right now — \
                 say so honestly instead of answering current facts from memory"
                    .to_string(),
            ));
        }
        let mut sources = digest_sources(&question, ranked, fetch_cap, have_llm).await;
        let mut seen_urls: std::collections::HashSet<String> =
            sources.iter().map(|s| s.url.clone()).collect();

        // 5. Deepen: gap-check, then one follow-up round on NEW sources.
        if deep && have_llm {
            let evidence = sources
                .iter()
                .enumerate()
                .map(|(i, s)| format!("[{}] {}: {}", i + 1, s.title, s.digest))
                .collect::<Vec<_>>()
                .join("\n");
            let ask = format!("Question: {question}\n\nEvidence so far:\n{evidence}");
            if let Some(raw) = llm_complete(GAP_SYSTEM, &ask).await {
                let gaps: Vec<String> = parse_query_plan(&raw, 3)
                    .into_iter()
                    .filter(|q| !sub_queries.iter().any(|s| s.eq_ignore_ascii_case(q)))
                    .collect();
                if !gaps.is_empty() {
                    notes.push(format!(
                        "Deep round 2 searched the gaps: {}",
                        gaps.join(" | ")
                    ));
                    let (ranked2, _up, round2_failures) = search_round(&gaps, &region).await;
                    if let Some(note) = search_failure_note(&round2_failures) {
                        notes.push(note);
                    }
                    let fresh: Vec<RankedSource> = ranked2
                        .into_iter()
                        .filter(|r| !seen_urls.contains(&r.url))
                        .collect();
                    let extra = digest_sources(&question, fresh, 4, have_llm).await;
                    for s in &extra {
                        seen_urls.insert(s.url.clone());
                    }
                    sources.extend(extra);
                    sub_queries.extend(gaps);
                }
            }
        }

        // 6. Claim-level QA, two tiers (research-QA P2 + 2026-11-29
        // refactor): only over sources already digested — no extra
        // fetching, one extraction call per source. Tier 1: every
        // research thread (plan sub-query) self-QAs its OWN sources in
        // parallel — quote machine-check + preliminary verdict, one
        // log line per thread. Tier 2: synthesis cross-checks the
        // thread results into final verdicts. Runs by default in deep
        // mode, or whenever the pack holds 2+ independence groups. Any
        // extraction failure degrades to the plain pack, never to a
        // failed tool call.
        let mut qa_section: Option<String> = None;
        if have_llm {
            let groups = super::research_qa::group_sources(&sources);
            if super::research_qa::qa_enabled(deep, &groups) {
                let thread_qas =
                    super::research_qa::self_qa_threads(&question, &sub_queries, &sources)
                        .await;
                if thread_qas.iter().any(|t| !t.claims.is_empty()) {
                    let verdicts = super::research_qa::synthesize_qa(
                        &thread_qas, &sources, &groups,
                    );
                    qa_section = Some(super::research_qa::render_qa_section(
                        &verdicts, &sources,
                    ));
                }
            }
        }

        // 7. Pack.
        let report = render_pack_with_qa(
            &question,
            &sub_queries,
            &sources,
            &notes,
            qa_section.as_deref(),
        );
        // Record what this execution actually did into the turn's
        // retrieval collector (no-op outside a chat turn): the
        // sub-queries searched (gap round included — `sub_queries`
        // was extended above) and the sources read/digested. This
        // tool calls `search_all`/`fetch_page_text` directly, never
        // `WebSearch`/`WebFetch::execute`, so nothing double-counts.
        super::retrieval::record_research(
            sub_queries.len(),
            &sources
                .iter()
                .map(|s| (s.title.clone(), s.url.clone()))
                .collect::<Vec<_>>(),
        );
        Ok(json!({
            "question": question,
            "depth": if deep { "deep" } else { "standard" },
            "sub_queries": sub_queries,
            "source_count": sources.len(),
            "report": report,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(url: &str, snippet: &str) -> SearchHit {
        SearchHit {
            title: format!("T-{url}"),
            url: url.to_string(),
            snippet: snippet.to_string(),
            source: "test".to_string(),
        }
    }

    #[test]
    fn parse_plan_reads_json_array_in_prose() {
        let raw = "Here is the plan:\n[\"gold price SJC today\", \"gold price world\", \"giá vàng SJC hôm nay\"]\nDone.";
        let plan = parse_query_plan(raw, 5);
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0], "gold price SJC today");
    }

    #[test]
    fn parse_plan_falls_back_to_lines_and_dedups() {
        let raw = "- alpha query\n- beta query\n- ALPHA QUERY\n* gamma query";
        let plan = parse_query_plan(raw, 5);
        assert_eq!(plan, vec!["alpha query", "beta query", "gamma query"]);
    }

    #[test]
    fn parse_plan_caps_at_max() {
        let raw = "[\"q1 long\",\"q2 long\",\"q3 long\",\"q4 long\"]";
        assert_eq!(parse_query_plan(raw, 2).len(), 2);
    }

    #[test]
    fn merge_ranks_cross_query_sources_first_and_dedups() {
        let merged = merge_hits(vec![
            (
                "q1".to_string(),
                vec![hit("https://a", "sa"), hit("https://b", "sb")],
            ),
            (
                "q2".to_string(),
                vec![hit("https://b", "sb2"), hit("https://c", "sc")],
            ),
        ]);
        assert_eq!(merged.len(), 3);
        // b: via both queries → score (2-1)+(2-0)=3; a: 2; c: 1.
        assert_eq!(merged[0].url, "https://b");
        assert_eq!(merged[0].via.len(), 2);
        assert_eq!(merged[1].url, "https://a");
    }

    #[test]
    fn render_pack_has_citations_and_guidance() {
        let sources = vec![SourceDigest {
            title: "Example".to_string(),
            url: "https://example.com".to_string(),
            via: vec!["q".to_string()],
            digest: "Fact one.".to_string(),
            fetched_text: "Fact one.".to_string(),
        }];
        let pack = render_pack("Q?", &["q".to_string()], &sources, &[]);
        assert!(pack.contains("[1] Example — https://example.com"));
        assert!(pack.contains("Fact one."));
        assert!(pack.contains("2+ independent sources"));
    }

    #[test]
    fn verdict_pack_inserts_qa_before_citation_instruction() {
        let sources = vec![SourceDigest {
            title: "Example".to_string(),
            url: "https://example.com".to_string(),
            via: vec!["q".to_string()],
            digest: "Fact one.".to_string(),
            fetched_text: "Fact one.".to_string(),
        }];
        let qa = "KIỂM CHỨNG (QA)\n- [VERIFIED] Fact one. — [1]\n";
        let pack = render_pack_with_qa("Q?", &["q".to_string()], &sources, &[], Some(qa));
        let qa_pos = pack.find("KIỂM CHỨNG (QA)").expect("qa section present");
        let cite_pos = pack.find("Answer the user's question").expect("instruction present");
        assert!(qa_pos < cite_pos, "QA section must precede the citation instruction");
        assert!(pack.contains("[VERIFIED] Fact one."));
        // Standard pack (no QA) carries no QA section at all.
        let plain = render_pack("Q?", &["q".to_string()], &sources, &[]);
        assert!(!plain.contains("KIỂM CHỨNG"));
    }

    #[test]
    fn search_failure_note_dedups_and_surfaces_failures() {
        // M6c: failures become a visible note in the evidence pack.
        assert_eq!(search_failure_note(&[]), None);
        let note = search_failure_note(&[
            "bing: status 500".to_string(),
            "bing: status 500".to_string(),
            "qwant: suspended (cooling down after repeated failures)".to_string(),
        ])
        .expect("failures must produce a note");
        assert!(note.contains("bing: status 500"), "note: {note}");
        assert_eq!(note.matches("bing: status 500").count(), 1);
        assert!(note.contains("qwant"), "note: {note}");
        // And the note actually reaches the pack the caller reads.
        let pack = render_pack("Q?", &["q".to_string()], &[], &[note]);
        assert!(pack.contains("Note: Some search channels failed"), "pack: {pack}");
    }

    #[test]
    fn truncate_is_char_safe() {
        let s = truncate_chars("giá vàng hôm nay", 4);
        assert_eq!(s, "giá …");
    }
}
