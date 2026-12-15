//! Claim-level QA for `deep_research` (research-QA wave, 2026-11-28).
//!
//! The research pipeline already fans out searches and digests sources;
//! what it never did was check the *content*: split digests into atomic
//! claims, machine-verify each claim's quote against the fetched page
//! text, group sources into INDEPENDENT groups (same registrable domain
//! or near-identical syndicated text = one group), and cross-check
//! claims between groups. This module is that layer.
//!
//! Design rules (approved design doc `research-qa-2026-11/DESIGN.md`):
//! - Claim extraction is the only LLM step (one call per digested
//!   source, through the research task-local LLM — no new LLM path).
//!   Everything else — quote checking, angle labels, independence
//!   grouping, source classification, verdicts — is deterministic
//!   code, auditable in tables below.
//! - A claim whose quote does not appear verbatim in its own source's
//!   fetched text never enters the checked set: it is carried with
//!   verdict `UNVERIFIED_QUOTE` instead.
//! - Corroboration counts INDEPENDENT GROUPS, never raw source count.
//!
//! Two-tier QA (Son's order, 2026-11-29): each bot is one agent whose
//! research fans out into parallel threads (one per plan sub-query).
//! TIER 1 — per-thread self-QA ([`self_qa_threads`] / [`self_qa_thread`]):
//! every thread extracts claims from ITS OWN sources, machine-checks
//! each quote against that source's fetched text, and stamps a
//! preliminary verdict (`QUOTE_VERIFIED` / `UNVERIFIED_QUOTE`) BEFORE
//! any synthesis; threads run in parallel and each logs one
//! `[research-qa] thread self-QA …` evidence line. A source belongs to
//! exactly one owner thread — the first query in its `via` — so it is
//! self-QA'd once even when several threads found it.
//! TIER 2 — synthesis QA ([`synthesize_qa`]): consumes only the
//! `ThreadQa`s (no re-extraction, no re-quote-check), cross-checks
//! claims across threads/independence groups, and assigns the final
//! verdicts. An `UNVERIFIED_QUOTE` claim from tier 1 keeps that verdict
//! forever: it never counts toward consensus or contestation.

use std::collections::{HashMap, HashSet};

use futures_util::future::join_all;

use super::research::{llm_complete, truncate_chars, SourceDigest};

// ---------------------------------------------------------------------------
// Quote machine-check
// ---------------------------------------------------------------------------

/// Collapse every run of whitespace to a single space (and trim). This
/// is the ONLY normalisation applied before quote comparison — case,
/// punctuation and wording must match exactly.
pub(crate) fn normalize_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// True when `quote` appears verbatim in `fetched_text` after
/// whitespace normalisation on both sides.
pub(crate) fn quote_verbatim(quote: &str, fetched_text: &str) -> bool {
    let q = normalize_ws(quote);
    if q.is_empty() {
        return false;
    }
    normalize_ws(fetched_text).contains(&q)
}

// ---------------------------------------------------------------------------
// Atomic claims
// ---------------------------------------------------------------------------

/// One atomic claim extracted from one source.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ExtractedClaim {
    pub text: String,
    pub quote: String,
    pub numbers: Vec<String>,
    /// 0-based index into the sources slice the claim came from.
    pub source_index: usize,
}

/// An extracted claim after the quote machine-check.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CheckedClaim {
    pub text: String,
    pub quote: String,
    pub numbers: Vec<String>,
    pub source_index: usize,
    pub quote_ok: bool,
}

/// Normalise one figure/date token for cross-source comparison:
/// lowercase, drop thousands separators and surrounding spaces.
/// "1,200" and "1200" are the same figure; "2024-01-05" stays itself.
pub(crate) fn normalize_number(raw: &str) -> String {
    raw.trim()
        .to_lowercase()
        .replace(',', "")
        .replace(' ', "")
}

const CLAIM_SYSTEM: &str = "You extract atomic claims from a web page for fact-checking. \
Reply with ONLY a JSON array — no prose, no code fence. Each element is an object \
{\"text\": ..., \"quote\": ..., \"numbers\": [...]} where: text is ONE atomic assertion \
from the page that bears on the question, keeping every figure and date exactly; quote is \
a SHORT excerpt copied VERBATIM from the page that supports the text (exact wording — \
it will be machine-checked against the page); numbers lists the key figures/dates in \
the claim as strings. At most 5 claims. Reply [] when the page has no relevant facts.";

/// Parse a claim-extraction reply tolerantly (same spirit as
/// `parse_query_plan`): find the JSON array inside prose/fences, skip
/// malformed elements instead of failing the whole source.
pub(crate) fn parse_claims(raw: &str, source_index: usize) -> Vec<ExtractedClaim> {
    let (Some(a), Some(b)) = (raw.find('['), raw.rfind(']')) else {
        return Vec::new();
    };
    if b <= a {
        return Vec::new();
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw[a..=b]) else {
        return Vec::new();
    };
    let Some(items) = v.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let text = item
            .get("text")
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if text.is_empty() {
            continue;
        }
        let quote = item
            .get("quote")
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let mut numbers = Vec::new();
        match item.get("numbers") {
            Some(serde_json::Value::Array(arr)) => {
                for n in arr {
                    let s = match n {
                        serde_json::Value::String(s) => s.clone(),
                        serde_json::Value::Number(n) => n.to_string(),
                        _ => continue,
                    };
                    let norm = normalize_number(&s);
                    if !norm.is_empty() && !numbers.contains(&norm) {
                        numbers.push(norm);
                    }
                }
            }
            Some(serde_json::Value::String(s)) => {
                let norm = normalize_number(s);
                if !norm.is_empty() {
                    numbers.push(norm);
                }
            }
            _ => {}
        }
        out.push(ExtractedClaim {
            text,
            quote,
            numbers,
            source_index,
        });
        if out.len() >= 5 {
            break;
        }
    }
    out
}

/// Extract claims from every digested source: at most ONE LLM call per
/// source, in parallel. A source whose call or parse fails contributes
/// zero claims — QA still completes with the rest (cost/failure cap).
pub(crate) async fn extract_claims(
    question: &str,
    sources: &[SourceDigest],
) -> Vec<ExtractedClaim> {
    let futs = sources.iter().enumerate().map(|(idx, src)| async move {
        if src.fetched_text.is_empty() {
            return Vec::new();
        }
        let prompt = format!(
            "Question: {question}\nSource title: {}\nURL: {}\n\nPage content:\n{}",
            src.title,
            src.url,
            truncate_chars(&src.fetched_text, 6_000)
        );
        match llm_complete(CLAIM_SYSTEM, &prompt).await {
            Some(raw) => parse_claims(&raw, idx),
            None => Vec::new(),
        }
    });
    join_all(futs)
        .await
        .into_iter()
        .flatten()
        .collect()
}

/// Run the quote machine-check over extracted claims against each
/// claim's OWN source text.
pub(crate) fn check_claims(
    claims: Vec<ExtractedClaim>,
    sources: &[SourceDigest],
) -> Vec<CheckedClaim> {
    claims
        .into_iter()
        .map(|c| {
            let quote_ok = sources
                .get(c.source_index)
                .map(|s| quote_verbatim(&c.quote, &s.fetched_text))
                .unwrap_or(false);
            CheckedClaim {
                text: c.text,
                quote: c.quote,
                numbers: c.numbers,
                source_index: c.source_index,
                quote_ok,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Tier 1 — per-thread self-QA
// ---------------------------------------------------------------------------

/// Preliminary verdict a thread stamps on its OWN claims at tier 1,
/// before any cross-thread synthesis. `QUOTE_VERIFIED` only means the
/// quote passed the verbatim machine-check in its own source — the
/// final verdict is tier 2's call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrelimVerdict {
    QuoteVerified,
    UnverifiedQuote,
}

impl PrelimVerdict {
    pub(crate) fn label(self) -> &'static str {
        match self {
            PrelimVerdict::QuoteVerified => "QUOTE_VERIFIED",
            PrelimVerdict::UnverifiedQuote => "UNVERIFIED_QUOTE",
        }
    }
}

/// One claim after its owner thread's self-QA.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ThreadClaim {
    pub text: String,
    pub quote: String,
    pub numbers: Vec<String>,
    /// Global 0-based index into the research sources slice.
    pub source_index: usize,
    pub source_url: String,
    pub quote_pass: bool,
    pub prelim: PrelimVerdict,
}

impl ThreadClaim {
    fn to_checked(&self) -> CheckedClaim {
        CheckedClaim {
            text: self.text.clone(),
            quote: self.quote.clone(),
            numbers: self.numbers.clone(),
            source_index: self.source_index,
            quote_ok: self.quote_pass,
        }
    }
}

/// Everything one research thread (one plan sub-query) found: its
/// angle, the sources it OWNS, and the claims extracted from those
/// sources (global `source_index`). Built by [`gather_thread_findings`]
/// in production; built directly in tests.
#[derive(Debug, Clone)]
pub(crate) struct ThreadFindings {
    pub query: String,
    pub angle: String,
    /// Owned sources (clones), parallel to `source_indices`.
    pub sources: Vec<SourceDigest>,
    /// Global index of each entry in `sources`.
    pub source_indices: Vec<usize>,
    pub claims: Vec<ExtractedClaim>,
}

/// The result of one thread's self-QA: its claims with preliminary
/// verdicts plus the thread's own statistics.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ThreadQa {
    pub query: String,
    pub angle: String,
    pub claims: Vec<ThreadClaim>,
    pub quote_pass: usize,
    pub unverified_quote: usize,
}

impl ThreadQa {
    pub(crate) fn total_claims(&self) -> usize {
        self.claims.len()
    }
}

/// The owner thread of a source: the FIRST query in its `via`. A
/// source found by several threads is self-QA'd once, by its owner;
/// at tier 2 it still cross-checks with every thread via the global
/// sources/groups (ownership only scopes tier 1).
pub(crate) fn owner_query(source: &SourceDigest) -> Option<&str> {
    source.via.first().map(|q| q.as_str())
}

/// Global indices of the sources owned by `query`, in slice order.
pub(crate) fn thread_source_indices(query: &str, sources: &[SourceDigest]) -> Vec<usize> {
    sources
        .iter()
        .enumerate()
        .filter(|(_, s)| owner_query(s) == Some(query))
        .map(|(i, _)| i)
        .collect()
}

/// Ordered thread queries for a research run: the plan's sub-queries
/// first (in plan order), then any owner query not in the plan (gap
/// round queries are appended to the plan before QA, so this is just
/// a safety net), in first-appearance order.
fn thread_queries(sub_queries: &[String], sources: &[SourceDigest]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for q in sub_queries {
        if !out.contains(q) {
            out.push(q.clone());
        }
    }
    for s in sources {
        if let Some(q) = owner_query(s) {
            if !out.iter().any(|x| x == q) {
                out.push(q.to_string());
            }
        }
    }
    out
}

/// Tier-1 self-QA of ONE thread (deterministic core): machine-check
/// every claim's quote against the fetched text of ITS OWN source,
/// stamp the preliminary verdict, log the thread's evidence line, and
/// return the thread's QA result. A claim whose quote fails is blocked
/// HERE — it reaches tier 2 only as `UNVERIFIED_QUOTE`, never as a
/// fact that can join consensus or contestation.
pub(crate) fn self_qa_thread(thread: &ThreadFindings) -> ThreadQa {
    let mut claims = Vec::with_capacity(thread.claims.len());
    let mut quote_pass = 0usize;
    let mut unverified_quote = 0usize;
    for c in &thread.claims {
        // The claim's own source, resolved inside this thread's owned
        // sources by global index; a claim pointing outside the thread
        // fails closed (quote cannot be verified here).
        let own = thread
            .source_indices
            .iter()
            .position(|g| *g == c.source_index)
            .and_then(|pos| thread.sources.get(pos));
        let ok = own
            .map(|s| quote_verbatim(&c.quote, &s.fetched_text))
            .unwrap_or(false);
        let prelim = if ok {
            quote_pass += 1;
            PrelimVerdict::QuoteVerified
        } else {
            unverified_quote += 1;
            PrelimVerdict::UnverifiedQuote
        };
        claims.push(ThreadClaim {
            text: c.text.clone(),
            quote: c.quote.clone(),
            numbers: c.numbers.clone(),
            source_index: c.source_index,
            source_url: own.map(|s| s.url.clone()).unwrap_or_default(),
            quote_pass: ok,
            prelim,
        });
    }
    // Evidence line (core logs via eprintln!): one per thread, emitted
    // at self-QA time — i.e. provably BEFORE synthesis runs.
    eprintln!(
        "[research-qa] thread self-QA angle={} query=\"{}\" claims={} quote_pass={} unverified_quote={}",
        thread.angle,
        truncate_chars(&thread.query, 80),
        claims.len(),
        quote_pass,
        unverified_quote,
    );
    ThreadQa {
        query: thread.query.clone(),
        angle: thread.angle.clone(),
        claims,
        quote_pass,
        unverified_quote,
    }
}

/// Gather one thread's findings: extract claims from the thread's OWN
/// sources only (one LLM call per source, reusing [`extract_claims`])
/// and remap the local source indices to global ones.
pub(crate) async fn gather_thread_findings(
    question: &str,
    query: &str,
    sources: &[SourceDigest],
) -> ThreadFindings {
    let source_indices = thread_source_indices(query, sources);
    let owned: Vec<SourceDigest> = source_indices
        .iter()
        .filter_map(|i| sources.get(*i).cloned())
        .collect();
    let local_claims = extract_claims(question, &owned).await;
    let claims = local_claims
        .into_iter()
        .map(|mut c| {
            if let Some(g) = source_indices.get(c.source_index) {
                c.source_index = *g;
            }
            c
        })
        .collect();
    ThreadFindings {
        query: query.to_string(),
        angle: angle_for_query(query).to_string(),
        sources: owned,
        source_indices,
        claims,
    }
}

/// Tier 1 entry point: self-QA every thread IN PARALLEL (`join_all`
/// over threads; extraction inside a thread is itself parallel over
/// its sources). Threads with no owned sources contribute nothing.
pub(crate) async fn self_qa_threads(
    question: &str,
    sub_queries: &[String],
    sources: &[SourceDigest],
) -> Vec<ThreadQa> {
    let queries = thread_queries(sub_queries, sources);
    let futs = queries.iter().map(|q| async move {
        if thread_source_indices(q, sources).is_empty() {
            return None;
        }
        let findings = gather_thread_findings(question, q, sources).await;
        Some(self_qa_thread(&findings))
    });
    join_all(futs).await.into_iter().flatten().collect()
}

// ---------------------------------------------------------------------------
// Tier 2 — synthesis QA
// ---------------------------------------------------------------------------

/// Tier-2 synthesis: cross-check the tier-1 `ThreadQa`s against each
/// other and assign FINAL verdicts. No extraction and no quote-check
/// happen here — claims arrive already quote-checked by their owner
/// threads. Independence groups are computed over ALL sources of all
/// threads (the caller passes the global `sources`/`groups`), so a
/// source found by several threads still cross-checks across every
/// group. `UNVERIFIED_QUOTE` claims keep their tier-1 verdict and are
/// invisible to consensus/contestation (the shared verdict core skips
/// `quote_ok == false` claims on both sides).
pub(crate) fn synthesize_qa(
    threads: &[ThreadQa],
    sources: &[SourceDigest],
    groups: &[usize],
) -> Vec<VerdictedClaim> {
    let checked: Vec<CheckedClaim> = threads
        .iter()
        .flat_map(|t| t.claims.iter().map(|c| c.to_checked()))
        .collect();
    evaluate_claims(&checked, sources, groups)
}

// ---------------------------------------------------------------------------
// Search angles
// ---------------------------------------------------------------------------

/// Deterministic angle label for one sub-query, from its wording.
/// Order matters: a query asking for criticism is criticism even if it
/// also mentions official sources.
pub(crate) fn angle_for_query(query: &str) -> &'static str {
    let q = query.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| q.contains(w));
    if has(&[
        "critic", "debunk", "contradict", "myth", "scam", "controvers",
        "drawback", "limitation", "false claim", "hoax",
        "phản biện", "tranh cãi", "sai sự thật", "phản chứng",
    ]) {
        "criticism"
    } else if has(&[
        "official", ".gov", "government", "primary source",
        "chính thức", "cơ quan", "trang chủ dự án",
    ]) {
        "official/primary"
    } else if has(&[
        "reddit", "forum", "community", "discussion",
        "cộng đồng", "diễn đàn",
    ]) {
        "community"
    } else if has(&[
        "documentation", "docs", "api reference", "technical", "specification",
        "github", "tài liệu kỹ thuật",
    ]) {
        "technical/docs"
    } else if has(&[
        "news", "latest", "breaking", "tin tức", "mới nhất", "hôm nay",
    ]) {
        "news"
    } else {
        "general"
    }
}

/// Ensure the plan carries a counter-evidence (criticism) angle: when
/// no sub-query already has one, append ONE built from the question's
/// leading keywords. The caller owns the cap (deep plan max + 1).
pub(crate) fn ensure_counter_angle(queries: Vec<String>, question: &str) -> Vec<String> {
    if queries.iter().any(|q| angle_for_query(q) == "criticism") {
        return queries;
    }
    let keywords: Vec<&str> = question
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3)
        .take(5)
        .collect();
    let base = if keywords.is_empty() {
        question.trim().to_string()
    } else {
        keywords.join(" ")
    };
    let mut out = queries;
    out.push(format!("{base} criticism debunk contradicts"));
    out
}

// ---------------------------------------------------------------------------
// Independence grouping
// ---------------------------------------------------------------------------

/// Two-level public suffixes handled by the short built-in list: when a
/// host ends with one of these, the registrable domain is 3 labels.
const TWO_LEVEL_SUFFIXES: &[&str] = &[
    "co.uk", "org.uk", "ac.uk", "gov.uk", "com.au", "net.au", "org.au",
    "gov.au", "co.jp", "co.kr", "com.vn", "net.vn", "org.vn", "gov.vn",
    "edu.vn", "com.br", "com.cn", "co.in", "com.sg", "com.tw", "com.hk",
    "co.nz", "com.mx", "com.ar", "co.za",
];

/// Host part of a URL (no userinfo/port), lowercased.
fn host_of(url: &str) -> String {
    let after = url.split("://").nth(1).unwrap_or(url);
    let host = after.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or(host);
    let host = host.split(':').next().unwrap_or(host);
    host.trim_end_matches('.').to_lowercase()
}

/// Registrable domain (eTLD+1, simplified): the last 2 host labels, or
/// 3 when the last 2 form a known two-level suffix (`bbc.co.uk`).
/// A leading `www.` is dropped first. Unparseable hosts return as-is.
pub(crate) fn registrable_domain(url: &str) -> String {
    let host = host_of(url);
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let labels: Vec<&str> = host.split('.').filter(|l| !l.is_empty()).collect();
    if labels.len() <= 2 {
        return labels.join(".");
    }
    let last2 = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    if TWO_LEVEL_SUFFIXES.contains(&last2.as_str()) {
        labels[labels.len() - 3..].join(".")
    } else {
        last2
    }
}

/// Words of a text after fingerprint normalisation: lowercase, every
/// non-alphanumeric character becomes a separator.
fn fingerprint_words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_string())
        .collect()
}

/// 5-gram word shingles of a text. A text shorter than 5 words yields
/// one whole-text shingle (empty text yields none).
pub(crate) fn shingles(text: &str) -> HashSet<String> {
    let words = fingerprint_words(text);
    if words.is_empty() {
        return HashSet::new();
    }
    if words.len() < 5 {
        return HashSet::from([words.join(" ")]);
    }
    words
        .windows(5)
        .map(|w| w.join(" "))
        .collect()
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = a.union(b).count() as f64;
    inter / union
}

/// Shingle Jaccard at/above which two texts count as the same
/// syndicated content even across domains.
pub(crate) const SYNDICATION_JACCARD: f64 = 0.6;

/// Assign each source an independence-group id (stable, sequential by
/// first appearance). Two sources share a group when they share a
/// registrable domain OR their fetched texts are near-identical
/// (syndication fingerprint). Transitive closure applies.
pub(crate) fn group_sources(sources: &[SourceDigest]) -> Vec<usize> {
    let n = sources.len();
    let domains: Vec<String> = sources.iter().map(|s| registrable_domain(&s.url)).collect();
    let prints: Vec<HashSet<String>> = sources.iter().map(|s| shingles(&s.fetched_text)).collect();
    // Union-find over source indices.
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    for i in 0..n {
        for j in (i + 1)..n {
            let same_domain = !domains[i].is_empty() && domains[i] == domains[j];
            let same_content = jaccard(&prints[i], &prints[j]) >= SYNDICATION_JACCARD;
            if same_domain || same_content {
                let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                if ri != rj {
                    parent[rj] = ri;
                }
            }
        }
    }
    let mut ids: HashMap<usize, usize> = HashMap::new();
    let mut next = 0usize;
    (0..n)
        .map(|i| {
            let root = find(&mut parent, i);
            *ids.entry(root).or_insert_with(|| {
                let id = next;
                next += 1;
                id
            })
        })
        .collect()
}

/// Number of distinct independence groups in a grouping.
pub(crate) fn group_count(groups: &[usize]) -> usize {
    groups.iter().collect::<HashSet<_>>().len()
}

// ---------------------------------------------------------------------------
// Source classification (deterministic rule table — no LLM)
// ---------------------------------------------------------------------------

/// Reliability class of a source, from its host only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceClass {
    /// Primary/official: government, standards bodies, papers,
    /// official project/vendor hosts.
    A,
    /// Reputable secondary: major press, encyclopedias, edited
    /// reference/synthesis outlets.
    B,
    /// Community: forums, social networks, personal blogs.
    C,
    /// Unknown / unclassified.
    U,
}

impl SourceClass {
    pub(crate) fn label(self) -> &'static str {
        match self {
            SourceClass::A => "A",
            SourceClass::B => "B",
            SourceClass::C => "C",
            SourceClass::U => "U",
        }
    }
}

/// Class-A hosts (exact host or any subdomain of the entry).
const A_DOMAINS: &[&str] = &[
    "arxiv.org", "w3.org", "ietf.org", "iso.org", "who.int", "un.org",
    "worldbank.org", "imf.org", "oecd.org", "doi.org", "pubmed.ncbi.nlm.nih.gov",
    "europa.eu",
];

/// Class-B hosts (exact host or any subdomain of the entry).
const B_DOMAINS: &[&str] = &[
    "wikipedia.org", "britannica.com", "reuters.com", "apnews.com",
    "bbc.com", "bbc.co.uk", "nytimes.com", "theguardian.com",
    "bloomberg.com", "ft.com", "wsj.com", "economist.com",
    "nature.com", "science.org", "nationalgeographic.com",
    "vnexpress.net", "tuoitre.vn", "thanhnien.vn", "vietnamnet.vn",
    "dantri.com.vn", "nhandan.vn", "baochinhphu.vn",
];

/// Class-C host fragments (substring match on the host).
const C_HOST_FRAGMENTS: &[&str] = &[
    "reddit.", "facebook.", "twitter.", "forum", "medium.com",
    "substack.", "blogspot.", "wordpress.", "quora.", "tiktok.",
    "youtube.", "instagram.", "threads.", "discord.",
];

fn host_matches(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

/// Classify one source URL by the rule table above. Suffix rules for
/// government/military/academic hosts run first (a `.gov.vn` agency
/// page is primary even when a press-like name appears in the path).
pub(crate) fn classify_source(url: &str) -> SourceClass {
    let raw = host_of(url);
    let host = raw.strip_prefix("www.").unwrap_or(&raw);
    if host.ends_with(".gov")
        || host.contains(".gov.")
        || host.ends_with(".mil")
        || host.ends_with(".edu")
    {
        return SourceClass::A;
    }
    if A_DOMAINS.iter().any(|d| host_matches(host, d)) {
        return SourceClass::A;
    }
    if B_DOMAINS.iter().any(|d| host_matches(host, d)) {
        return SourceClass::B;
    }
    if host == "x.com" || host.ends_with(".x.com") {
        return SourceClass::C;
    }
    if C_HOST_FRAGMENTS.iter().any(|f| host.contains(f)) {
        return SourceClass::C;
    }
    SourceClass::U
}

// ---------------------------------------------------------------------------
// Cross-source verdicts
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaimVerdict {
    Verified,
    Supported,
    Contested,
    SingleSource,
    UnverifiedQuote,
}

impl ClaimVerdict {
    pub(crate) fn label(self) -> &'static str {
        match self {
            ClaimVerdict::Verified => "VERIFIED",
            ClaimVerdict::Supported => "SUPPORTED",
            ClaimVerdict::Contested => "CONTESTED",
            ClaimVerdict::SingleSource => "SINGLE_SOURCE",
            ClaimVerdict::UnverifiedQuote => "UNVERIFIED_QUOTE",
        }
    }
}

/// One checked claim with its verdict and the evidence behind it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct VerdictedClaim {
    pub claim: CheckedClaim,
    pub verdict: ClaimVerdict,
    pub group_id: usize,
    pub class: SourceClass,
    /// Distinct independence groups agreeing with this claim
    /// (for CONTESTED: groups on all sides of the topic).
    pub topic_groups: usize,
    /// Source indices (0-based) whose claims contest this one.
    pub opposing_sources: Vec<usize>,
    /// The opposing claims themselves ("[n] text"), so a CONTESTED
    /// entry in the pack shows both sides, not just a source name.
    pub opposing_texts: Vec<String>,
}

fn is_year_like(n: &str) -> bool {
    n.len() == 4
        && n.chars().all(|c| c.is_ascii_digit())
        && (1900..=2099).contains(&n.parse::<i32>().unwrap_or(0))
}

/// Salient figures: everything except bare years. Years/dates anchor
/// a topic (two claims about 2024 revenue) but agreeing on the year
/// alone is not agreeing on the fact.
fn salient(numbers: &[String]) -> HashSet<String> {
    numbers.iter().filter(|n| !is_year_like(n)).cloned().collect()
}

fn word_set(text: &str) -> HashSet<String> {
    fingerprint_words(text).into_iter().collect()
}

/// Cross-check checked claims against each other. Conservative topic
/// matching: claims share a topic only when they share a salient
/// figure (agreement) or share a date anchor / near-identical wording
/// while their salient figures differ (contestation). Anything unsure
/// stays ungrouped — a claim would rather be SINGLE_SOURCE than be
/// merged into the wrong topic.
pub(crate) fn evaluate_claims(
    claims: &[CheckedClaim],
    sources: &[SourceDigest],
    groups: &[usize],
) -> Vec<VerdictedClaim> {
    let classes: Vec<SourceClass> = sources.iter().map(|s| classify_source(&s.url)).collect();
    claims
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let group_id = groups.get(c.source_index).copied().unwrap_or(usize::MAX);
            let class = classes
                .get(c.source_index)
                .copied()
                .unwrap_or(SourceClass::U);
            if !c.quote_ok {
                return VerdictedClaim {
                    claim: c.clone(),
                    verdict: ClaimVerdict::UnverifiedQuote,
                    group_id,
                    class,
                    topic_groups: 1,
                    opposing_sources: Vec::new(),
                    opposing_texts: Vec::new(),
                };
            }
            let my_salient = salient(&c.numbers);
            let my_words = word_set(&c.text);
            let mut agreeing: Vec<usize> = Vec::new(); // claim indices
            let mut opposing: Vec<usize> = Vec::new();
            for (j, other) in claims.iter().enumerate() {
                if j == i || !other.quote_ok || other.source_index == c.source_index {
                    continue;
                }
                let other_group = groups.get(other.source_index).copied().unwrap_or(usize::MAX);
                if other_group == group_id {
                    continue; // same independence group never corroborates itself
                }
                let other_salient = salient(&other.numbers);
                if !my_salient.is_empty() && !my_salient.is_disjoint(&other_salient) {
                    agreeing.push(j);
                } else if !my_salient.is_empty()
                    && !other_salient.is_empty()
                    && my_salient.is_disjoint(&other_salient)
                    && (c.numbers.iter().any(|n| other.numbers.contains(n))
                        || jaccard(&my_words, &word_set(&other.text)) >= 0.4)
                {
                    opposing.push(j);
                }
            }
            if !opposing.is_empty() {
                let mut gs: HashSet<usize> = HashSet::from([group_id]);
                for j in agreeing.iter().chain(opposing.iter()) {
                    if let Some(g) = groups.get(claims[*j].source_index) {
                        gs.insert(*g);
                    }
                }
                return VerdictedClaim {
                    claim: c.clone(),
                    verdict: ClaimVerdict::Contested,
                    group_id,
                    class,
                    topic_groups: gs.len(),
                    opposing_sources: opposing
                        .iter()
                        .map(|j| claims[*j].source_index)
                        .collect::<HashSet<_>>()
                        .into_iter()
                        .collect(),
                    opposing_texts: opposing
                        .iter()
                        .map(|j| {
                            format!(
                                "[{}] {}",
                                claims[*j].source_index + 1,
                                claims[*j].text
                            )
                        })
                        .collect(),
                };
            }
            let mut gs: HashSet<usize> = HashSet::from([group_id]);
            for j in &agreeing {
                if let Some(g) = groups.get(claims[*j].source_index) {
                    gs.insert(*g);
                }
            }
            let verdict = if gs.len() >= 2 {
                let any_ab = class == SourceClass::A
                    || class == SourceClass::B
                    || agreeing.iter().any(|j| {
                        classes
                            .get(claims[*j].source_index)
                            .map(|cl| *cl == SourceClass::A || *cl == SourceClass::B)
                            .unwrap_or(false)
                    });
                if any_ab {
                    ClaimVerdict::Verified
                } else {
                    ClaimVerdict::Supported
                }
            } else {
                ClaimVerdict::SingleSource
            };
            VerdictedClaim {
                claim: c.clone(),
                verdict,
                group_id,
                class,
                topic_groups: gs.len(),
                opposing_sources: Vec::new(),
                opposing_texts: Vec::new(),
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Verdict pack
// ---------------------------------------------------------------------------

/// QA runs by default in deep mode, and in any mode once the pack has
/// at least 2 independence groups to cross-check against each other.
pub(crate) fn qa_enabled(deep: bool, groups: &[usize]) -> bool {
    deep || group_count(groups) >= 2
}

/// Render the "KIỂM CHỨNG (QA)" section appended to the evidence pack:
/// every claim with its verdict, its source marker, how many
/// independent groups stand behind it, and the source class. Contested
/// claims name the opposing side; single-source and unverified claims
/// carry an explicit flag.
pub(crate) fn render_qa_section(
    verdicts: &[VerdictedClaim],
    _sources: &[SourceDigest],
) -> String {
    let mut out = String::new();
    out.push_str("KIỂM CHỨNG (QA)\n");
    out.push_str(
        "Verdicts are machine-assigned: VERIFIED = 2+ independent groups agree incl. \
         an A/B-class source; SUPPORTED = 2+ independent groups agree; CONTESTED = \
         independent groups disagree; SINGLE_SOURCE = only one independent group; \
         UNVERIFIED_QUOTE = the claim's quote was not found verbatim in its source.\n",
    );
    for v in verdicts {
        let n = v.claim.source_index + 1;
        out.push_str(&format!(
            "- [{}] {} — [{}] (nhóm độc lập #{}, lớp nguồn {}, {} nhóm độc lập trong chủ đề)\n",
            v.verdict.label(),
            v.claim.text,
            n,
            v.group_id + 1,
            v.class.label(),
            v.topic_groups,
        ));
        if v.verdict == ClaimVerdict::Contested {
            for opp_text in &v.opposing_texts {
                out.push_str(&format!("    Phía đối lập: {opp_text}\n"));
            }
        }
        if v.verdict == ClaimVerdict::SingleSource {
            out.push_str("    ⚠ Cờ: chỉ một nhóm nguồn độc lập — chưa được đối chiếu.\n");
        }
        if v.verdict == ClaimVerdict::UnverifiedQuote {
            out.push_str(
                "    ⚠ Cờ: quote không xuất hiện nguyên văn trong nguồn — claim bị loại khỏi tập đã kiểm.\n",
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(url: &str, text: &str) -> SourceDigest {
        SourceDigest {
            title: "T".to_string(),
            url: url.to_string(),
            via: vec!["q".to_string()],
            digest: "d".to_string(),
            fetched_text: text.to_string(),
        }
    }

    // -- quote check -------------------------------------------------

    #[test]
    fn quote_check_passes_verbatim_and_fails_altered() {
        let page = "The price rose to 1,200 USD on Monday, officials said.";
        assert!(quote_verbatim("rose to 1,200 USD on Monday", page));
        // Altered figure / wording must fail.
        assert!(!quote_verbatim("rose to 1,300 USD on Monday", page));
        assert!(!quote_verbatim("the price increased a lot", page));
        assert!(!quote_verbatim("", page));
    }

    #[test]
    fn quote_check_normalises_whitespace_only() {
        let page = "Revenue  was\n   42   billion\tin 2024.";
        assert!(quote_verbatim("Revenue was 42 billion in 2024.", page));
        assert!(quote_verbatim("Revenue   was 42 billion", page));
        // Case is NOT normalised.
        assert!(!quote_verbatim("revenue was 42 billion", page));
    }

    #[test]
    fn check_claims_marks_failed_quotes() {
        let sources = vec![src("https://a.com/x", "Alpha beta gamma delta.")];
        let claims = vec![
            ExtractedClaim {
                text: "ok".into(),
                quote: "Alpha beta gamma".into(),
                numbers: vec![],
                source_index: 0,
            },
            ExtractedClaim {
                text: "bad".into(),
                quote: "Alpha beta omega".into(),
                numbers: vec![],
                source_index: 0,
            },
        ];
        let checked = check_claims(claims, &sources);
        assert!(checked[0].quote_ok);
        assert!(!checked[1].quote_ok);
    }

    // -- claim parsing ------------------------------------------------

    #[test]
    fn parse_claims_reads_json_in_prose_and_normalises_numbers() {
        let raw = "Claims:\n[{\"text\":\"Price is 1,200 USD\",\"quote\":\"price 1,200 USD\",\"numbers\":[\"1,200\", 2024]}]\nDone";
        let claims = parse_claims(raw, 2);
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0].source_index, 2);
        assert_eq!(claims[0].numbers, vec!["1200".to_string(), "2024".to_string()]);
        assert!(parse_claims("no json here", 0).is_empty());
        assert!(parse_claims("[{\"quote\":\"x\"}]", 0).is_empty());
    }

    // -- angles --------------------------------------------------------

    #[test]
    fn angle_labels_follow_the_rule_table() {
        assert_eq!(angle_for_query("gold price official government source"), "official/primary");
        assert_eq!(angle_for_query("gold price news latest today"), "news");
        assert_eq!(angle_for_query("API documentation technical specification"), "technical/docs");
        assert_eq!(angle_for_query("reddit forum community discussion"), "community");
        assert_eq!(angle_for_query("product claims debunk criticism"), "criticism");
        assert_eq!(angle_for_query("gold price history chart"), "general");
        // Criticism outranks official when both appear.
        assert_eq!(angle_for_query("official report criticism debunk"), "criticism");
    }

    #[test]
    fn counter_angle_added_once_only() {
        let plan = vec!["gold price today".to_string()];
        let out = ensure_counter_angle(plan, "Is the gold rally real?");
        assert_eq!(out.len(), 2);
        assert_eq!(angle_for_query(&out[1]), "criticism");
        // Already present → unchanged.
        let plan2 = vec!["gold rally debunk".to_string()];
        assert_eq!(ensure_counter_angle(plan2.clone(), "q"), plan2);
    }

    // -- domains --------------------------------------------------------

    #[test]
    fn registrable_domain_reduces_hosts() {
        assert_eq!(registrable_domain("https://www.example.com/a/b"), "example.com");
        assert_eq!(registrable_domain("https://news.bbc.co.uk/x"), "bbc.co.uk");
        assert_eq!(registrable_domain("https://sub.domain.com.au/x"), "domain.com.au");
        assert_eq!(registrable_domain("https://tuoitre.vn/tin"), "tuoitre.vn");
        assert_eq!(registrable_domain("https://a.b.gov.vn/x"), "b.gov.vn");
        assert_eq!(registrable_domain("https://example.com:8080/x"), "example.com");
    }

    // -- grouping --------------------------------------------------------

    #[test]
    fn grouping_merges_same_domain_and_syndicated_text() {
        let wire = "the central bank raised rates by twenty five basis points today amid rising inflation pressure across markets";
        let sources = vec![
            src("https://a-news.com/story1", wire),
            src("https://a-news.com/story2", "completely different content about cooking recipes and kitchen tools for home chefs everywhere today"),
            src("https://other-site.org/copy", wire),
            src("https://third.net/unique", "unique reporting on local football match results and player interviews after the final whistle blew"),
        ];
        let groups = group_sources(&sources);
        // Same domain merges 0+1; syndicated text merges 0+2 → one group.
        assert_eq!(groups[0], groups[1]);
        assert_eq!(groups[0], groups[2]);
        assert_ne!(groups[0], groups[3]);
        assert_eq!(group_count(&groups), 2);
    }

    #[test]
    fn grouping_keeps_distinct_texts_and_domains_apart() {
        let sources = vec![
            src("https://one.com/a", "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu"),
            src("https://two.com/b", "red orange yellow green blue indigo violet black white gray brown pink"),
        ];
        let groups = group_sources(&sources);
        assert_ne!(groups[0], groups[1]);
        assert_eq!(group_count(&groups), 2);
    }

    #[test]
    fn shingle_jaccard_near_identical_texts_are_high() {
        let a = shingles("one two three four five six seven eight nine ten eleven");
        let b = shingles("one two three four five six seven eight nine ten twelve");
        assert!(jaccard(&a, &b) >= SYNDICATION_JACCARD);
        let c = shingles("totally unrelated words about cooking food recipes kitchen");
        assert!(jaccard(&a, &c) < 0.1);
    }

    // -- classification (P2) ------------------------------------------

    #[test]
    fn classification_rule_table_covers_a_b_c_u() {
        // A: government + primary/official + papers/standards.
        assert_eq!(classify_source("https://www.gso.gov.vn/du-lieu/"), SourceClass::A);
        assert_eq!(classify_source("https://data.gov.uk/x"), SourceClass::A);
        assert_eq!(classify_source("https://arxiv.org/abs/1234.5678"), SourceClass::A);
        assert_eq!(classify_source("https://www.w3.org/TR/html/"), SourceClass::A);
        // B: reputable secondary.
        assert_eq!(classify_source("https://www.reuters.com/world/x"), SourceClass::B);
        assert_eq!(classify_source("https://en.wikipedia.org/wiki/Gold"), SourceClass::B);
        assert_eq!(classify_source("https://vnexpress.net/tin-tuc"), SourceClass::B);
        assert_eq!(classify_source("https://www.bbc.co.uk/news/x"), SourceClass::B);
        // C: community / social / personal blog.
        assert_eq!(classify_source("https://www.reddit.com/r/gold/comments/x"), SourceClass::C);
        assert_eq!(classify_source("https://x.com/someone/status/1"), SourceClass::C);
        assert_eq!(classify_source("https://forum.example.org/thread/1"), SourceClass::C);
        assert_eq!(classify_source("https://someone.substack.com/p/post"), SourceClass::C);
        // U: everything else.
        assert_eq!(classify_source("https://random-shop.example.com/item"), SourceClass::U);
        assert_eq!(classify_source("https://one.com/a"), SourceClass::U);
    }

    // -- verdicts (P2) --------------------------------------------------

    fn checked(text: &str, numbers: &[&str], source_index: usize, quote_ok: bool) -> CheckedClaim {
        CheckedClaim {
            text: text.to_string(),
            quote: String::new(),
            numbers: numbers.iter().map(|n| n.to_string()).collect(),
            source_index,
            quote_ok,
        }
    }

    #[test]
    fn verdict_verified_when_two_groups_agree_with_a_class() {
        let sources = vec![
            src("https://www.gso.gov.vn/a", "t1"),
            src("https://other-press.net/b", "t2"),
        ];
        let groups = vec![0, 1];
        let claims = vec![
            checked("Revenue was 100 billion in 2024", &["100", "2024"], 0, true),
            checked("Revenue reached 100 billion in 2024", &["100", "2024"], 1, true),
        ];
        let v = evaluate_claims(&claims, &sources, &groups);
        assert_eq!(v[0].verdict, ClaimVerdict::Verified);
        assert_eq!(v[1].verdict, ClaimVerdict::Verified);
        assert_eq!(v[0].topic_groups, 2);
    }

    #[test]
    fn verdict_supported_when_two_community_groups_agree() {
        let sources = vec![
            src("https://www.reddit.com/r/a", "t1"),
            src("https://forum.example.org/t", "t2"),
        ];
        let groups = vec![0, 1];
        let claims = vec![
            checked("The fee is 50 dollars", &["50"], 0, true),
            checked("Fee charged: 50 dollars", &["50"], 1, true),
        ];
        let v = evaluate_claims(&claims, &sources, &groups);
        assert_eq!(v[0].verdict, ClaimVerdict::Supported);
        assert_eq!(v[0].class, SourceClass::C);
    }

    #[test]
    fn verdict_contested_when_groups_disagree_on_figures() {
        let sources = vec![
            src("https://www.reuters.com/a", "t1"),
            src("https://www.bbc.com/b", "t2"),
        ];
        let groups = vec![0, 1];
        let claims = vec![
            checked("Revenue was 100 billion in 2024", &["100", "2024"], 0, true),
            checked("Revenue was 120 billion in 2024", &["120", "2024"], 1, true),
        ];
        let v = evaluate_claims(&claims, &sources, &groups);
        assert_eq!(v[0].verdict, ClaimVerdict::Contested);
        assert_eq!(v[1].verdict, ClaimVerdict::Contested);
        assert_eq!(v[0].opposing_sources, vec![1]);
        assert!(v[0].opposing_texts[0].contains("120 billion"));
    }

    #[test]
    fn verdict_single_source_and_unverified_quote() {
        let sources = vec![
            src("https://www.reuters.com/a", "t1"),
            src("https://www.bbc.com/b", "t2"),
        ];
        let groups = vec![0, 1];
        let claims = vec![
            checked("Only here: fee is 77 dollars", &["77"], 0, true),
            checked("Fabricated: fee is 88 dollars", &["88"], 1, false),
        ];
        let v = evaluate_claims(&claims, &sources, &groups);
        assert_eq!(v[0].verdict, ClaimVerdict::SingleSource);
        assert_eq!(v[1].verdict, ClaimVerdict::UnverifiedQuote);
    }

    #[test]
    fn verdict_same_group_never_corroborates_itself() {
        // Two URLs, one syndication group: agreement inside the group
        // must NOT upgrade the verdict.
        let sources = vec![
            src("https://a-news.com/1", "t1"),
            src("https://mirror.net/2", "t2"),
        ];
        let groups = vec![0, 0];
        let claims = vec![
            checked("Revenue was 100 billion", &["100"], 0, true),
            checked("Revenue was 100 billion", &["100"], 1, true),
        ];
        let v = evaluate_claims(&claims, &sources, &groups);
        assert_eq!(v[0].verdict, ClaimVerdict::SingleSource);
        assert_eq!(v[0].topic_groups, 1);
    }

    // -- verdict pack (P2) ----------------------------------------------

    #[test]
    fn qa_enablement_follows_deep_or_two_groups() {
        assert!(qa_enabled(true, &[0]));
        assert!(qa_enabled(false, &[0, 1]));
        assert!(!qa_enabled(false, &[0, 0]));
        assert!(!qa_enabled(false, &[]));
    }

    #[test]
    fn qa_section_renders_verdicts_and_flags() {
        let sources = vec![
            src("https://www.reuters.com/a", "t1"),
            src("https://www.bbc.com/b", "t2"),
        ];
        let groups = vec![0, 1];
        let claims = vec![
            checked("Revenue was 100 billion in 2024", &["100", "2024"], 0, true),
            checked("Revenue was 120 billion in 2024", &["120", "2024"], 1, true),
            checked("Lonely fee is 77 dollars", &["77"], 0, true),
            checked("Made up fee is 88 dollars", &["88"], 1, false),
        ];
        let verdicts = evaluate_claims(&claims, &sources, &groups);
        let section = render_qa_section(&verdicts, &sources);
        assert!(section.contains("KIỂM CHỨNG (QA)"), "section: {section}");
        assert!(section.contains("[CONTESTED] Revenue was 100 billion"));
        assert!(section.contains("Phía đối lập: [2] Revenue was 120 billion"));
        assert!(section.contains("[SINGLE_SOURCE] Lonely fee"));
        assert!(section.contains("chỉ một nhóm nguồn độc lập"));
        assert!(section.contains("[UNVERIFIED_QUOTE] Made up fee"));
        assert!(section.contains("không xuất hiện nguyên văn"));
        assert!(section.contains("lớp nguồn B"));
    }

    // -- two-tier QA (2026-11-29 refactor) ------------------------------

    fn findings(
        query: &str,
        sources: Vec<SourceDigest>,
        source_indices: Vec<usize>,
        claims: Vec<ExtractedClaim>,
    ) -> ThreadFindings {
        ThreadFindings {
            query: query.to_string(),
            angle: angle_for_query(query).to_string(),
            sources,
            source_indices,
            claims,
        }
    }

    fn extracted(text: &str, quote: &str, numbers: &[&str], source_index: usize) -> ExtractedClaim {
        ExtractedClaim {
            text: text.to_string(),
            quote: quote.to_string(),
            numbers: numbers.iter().map(|n| n.to_string()).collect(),
            source_index,
        }
    }

    #[test]
    fn self_qa_thread_marks_unmatched_quote_unverified_and_synthesis_never_upgrades() {
        // Thread A owns source 0; its claim's quote does NOT appear in
        // source 0 → blocked at tier 1 as UNVERIFIED_QUOTE.
        let sources = vec![
            src("https://a-news.com/x", "Revenue was 100 billion in 2024."),
            src("https://b-wire.org/y", "Revenue was 999 billion in 2024, B reported."),
        ];
        let thread_a = findings(
            "revenue official",
            vec![sources[0].clone()],
            vec![0],
            vec![extracted(
                "Revenue was 999 billion in 2024",
                "Revenue was 999 billion",
                &["999", "2024"],
                0,
            )],
        );
        let qa_a = self_qa_thread(&thread_a);
        assert_eq!(qa_a.total_claims(), 1);
        assert_eq!(qa_a.quote_pass, 0);
        assert_eq!(qa_a.unverified_quote, 1);
        assert_eq!(qa_a.claims[0].prelim, PrelimVerdict::UnverifiedQuote);
        assert_eq!(qa_a.claims[0].prelim.label(), "UNVERIFIED_QUOTE");
        assert!(!qa_a.claims[0].quote_pass);
        assert_eq!(qa_a.claims[0].source_url, "https://a-news.com/x");

        // Thread B owns source 1 and agrees on the 999 figure with a
        // verbatim quote — consensus bait for tier 2.
        let thread_b = findings(
            "revenue news latest",
            vec![sources[1].clone()],
            vec![1],
            vec![extracted(
                "Revenue was 999 billion in 2024",
                "Revenue was 999 billion in 2024",
                &["999", "2024"],
                1,
            )],
        );
        let qa_b = self_qa_thread(&thread_b);
        assert_eq!(qa_b.claims[0].prelim, PrelimVerdict::QuoteVerified);

        // Tier 2 must NOT upgrade thread A's claim despite B agreeing,
        // and B gains no corroboration from an unverified claim.
        let groups = vec![0, 1];
        let verdicts = synthesize_qa(&[qa_a, qa_b], &sources, &groups);
        assert_eq!(verdicts.len(), 2);
        assert_eq!(verdicts[0].verdict, ClaimVerdict::UnverifiedQuote);
        assert_eq!(verdicts[1].verdict, ClaimVerdict::SingleSource);
    }

    #[test]
    fn self_qa_thread_marks_verbatim_quote_quote_verified() {
        let sources = vec![src(
            "https://a-news.com/x",
            "The fee is 50 dollars for members, the notice said.",
        )];
        let thread = findings(
            "fee general",
            sources.clone(),
            vec![0],
            vec![extracted(
                "The fee is 50 dollars",
                "The fee is 50 dollars for members",
                &["50"],
                0,
            )],
        );
        let qa = self_qa_thread(&thread);
        assert_eq!(qa.total_claims(), 1);
        assert_eq!(qa.quote_pass, 1);
        assert_eq!(qa.unverified_quote, 0);
        assert!(qa.claims[0].quote_pass);
        assert_eq!(qa.claims[0].prelim, PrelimVerdict::QuoteVerified);
        assert_eq!(qa.claims[0].prelim.label(), "QUOTE_VERIFIED");
        assert_eq!(qa.angle, angle_for_query("fee general"));
    }

    #[test]
    fn synthesis_over_two_thread_qas_marks_conflicting_figures_contested() {
        let sources = vec![
            src("https://www.reuters.com/a", "Revenue was 100 billion in 2024."),
            src("https://www.bbc.com/b", "Revenue was 120 billion in 2024."),
        ];
        let thread_a = findings(
            "revenue official",
            vec![sources[0].clone()],
            vec![0],
            vec![extracted(
                "Revenue was 100 billion in 2024",
                "Revenue was 100 billion in 2024",
                &["100", "2024"],
                0,
            )],
        );
        let thread_b = findings(
            "revenue news latest",
            vec![sources[1].clone()],
            vec![1],
            vec![extracted(
                "Revenue was 120 billion in 2024",
                "Revenue was 120 billion in 2024",
                &["120", "2024"],
                1,
            )],
        );
        let qa_a = self_qa_thread(&thread_a);
        let qa_b = self_qa_thread(&thread_b);
        assert_eq!(qa_a.claims[0].prelim, PrelimVerdict::QuoteVerified);
        assert_eq!(qa_b.claims[0].prelim, PrelimVerdict::QuoteVerified);
        let groups = vec![0, 1];
        let verdicts = synthesize_qa(&[qa_a, qa_b], &sources, &groups);
        assert_eq!(verdicts[0].verdict, ClaimVerdict::Contested);
        assert_eq!(verdicts[1].verdict, ClaimVerdict::Contested);
        assert!(verdicts[0].opposing_texts[0].contains("120 billion"));
    }

    #[test]
    fn thread_ownership_is_first_via_and_single() {
        // A source found by two threads belongs only to the first via.
        let mut multi = src("https://a-news.com/x", "text");
        multi.via = vec!["q-first".to_string(), "q-second".to_string()];
        let sources = vec![multi, src("https://b.org/y", "text2")];
        assert_eq!(owner_query(&sources[0]), Some("q-first"));
        assert_eq!(thread_source_indices("q-first", &sources), vec![0]);
        assert!(thread_source_indices("q-second", &sources).is_empty());
        // Default test helper source has via ["q"].
        assert_eq!(thread_source_indices("q", &sources), vec![1]);
    }
}
