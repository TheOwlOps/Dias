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
}
