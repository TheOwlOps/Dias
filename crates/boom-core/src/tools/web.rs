//! Web research tools — Rust port of the search/fetch side of
//! `agent/src/tools/web_tools.py` and `agent/src/tools/scraper.py`.
//!
//! `web_search` fans out to MULTIPLE keyless backends in parallel
//! (DuckDuckGo HTML + Bing HTML, plus the GitHub repository search API
//! when the query is about repos) and merges/dedupes/ranks the hits —
//! one backend being down or empty no longer means zero results.
//! `web_fetch` downloads a page and extracts its main readable text.
//! Both ride on the SSRF-protected fetcher in [`super::http`].

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// Simple in-memory TTL cache for search results and fetched pages.
/// Key insight from Claude: don't re-fetch what you just saw.
struct TtlCache {
    map: HashMap<String, (String, Instant)>,
    ttl: Duration,
    max_entries: usize,
}

impl TtlCache {
    fn new(ttl_secs: u64, max_entries: usize) -> Self {
        Self {
            map: HashMap::new(),
            ttl: Duration::from_secs(ttl_secs),
            max_entries,
        }
    }

    fn get(&mut self, key: &str) -> Option<String> {
        if let Some((val, at)) = self.map.get(key) {
            if at.elapsed() < self.ttl {
                return Some(val.clone());
            }
            self.map.remove(key);
        }
        None
    }

    fn put(&mut self, key: String, val: String) {
        if self.map.len() >= self.max_entries {
            // Evict the oldest entry (simple FIFO-ish: remove first).
            if let Some(k) = self.map.keys().next().cloned() {
                self.map.remove(&k);
            }
        }
        self.map.insert(key, (val, Instant::now()));
    }
}

static SEARCH_CACHE: LazyLock<Mutex<TtlCache>> =
    LazyLock::new(|| Mutex::new(TtlCache::new(3600, 200))); // 1h, 200 queries
static FETCH_CACHE: LazyLock<Mutex<TtlCache>> =
    LazyLock::new(|| Mutex::new(TtlCache::new(1800, 200))); // 30min, 200 pages

use async_trait::async_trait;
use regex::Regex;
use serde_json::Value;

use super::http::{fetch_url, Fetched};
use super::{opt_u64, req_str, schema_of, Tool, ToolError};

/// Remove every `<...>` tag from HTML-ish text.
fn strip_tags(re: &Regex, s: &str) -> String {
    re.replace_all(s, "").into_owned()
}

/// Minimal percent-decoder for DuckDuckGo's `uddg=` redirect parameter.
fn percent_decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut bytes = s.as_bytes().iter();
    while let Some(&b) = bytes.next() {
        if b == b'%' {
            let hi = bytes.next().copied().unwrap_or(b'0');
            let lo = bytes.next().copied().unwrap_or(b'0');
            let hex = |c: u8| match c {
                b'0'..=b'9' => c - b'0',
                b'a'..=b'f' => c - b'a' + 10,
                b'A'..=b'F' => c - b'A' + 10,
                _ => 0,
            };
            out.push((hex(hi) * 16 + hex(lo)) as char);
        } else if b == b'+' {
            out.push(' ');
        } else {
            out.push(b as char);
        }
    }
    out
}

/// HTML entity unescaper: numeric references (&#183; / &#x27;) are
/// decoded generically, plus the named ones search backends emit.
pub(crate) fn unescape_entities(s: &str) -> String {
    let num_re = Regex::new(r"&#(x?[0-9a-fA-F]+);").expect("hardcoded regex");
    let decoded = num_re.replace_all(s, |caps: &regex::Captures| {
        let raw = &caps[1];
        let n = match raw.strip_prefix('x').or_else(|| raw.strip_prefix('X')) {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => raw.parse::<u32>(),
        };
        match n.ok().and_then(char::from_u32) {
            Some(c) => c.to_string(),
            None => caps[0].to_string(),
        }
    });
    decoded
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
}

/// Percent-encode a query string for a URL.
fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Multi-source search: shared hit type, per-backend parsers, merging
// ---------------------------------------------------------------------------

/// One search result, tagged with the backend that produced it.
#[derive(Clone, Debug)]
pub(crate) struct SearchHit {
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) snippet: String,
    pub(crate) source: String,
}

/// Browser UA for search backends that bot-wall obvious bot agents.
const BROWSER_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36";

fn engine_headers() -> HashMap<String, String> {
    HashMap::from([("User-Agent".to_string(), BROWSER_UA.to_string())])
}

/// Parse DuckDuckGo HTML results.
fn parse_ddg_html(body: &str, max: usize) -> Vec<SearchHit> {
    let link_re = Regex::new(r#"(?s)<a[^>]*class="result__a"[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#)
        .expect("hardcoded regex");
    let snip_re = Regex::new(r#"(?s)<a[^>]*class="result__snippet"[^>]*>(.*?)</a>"#)
        .expect("hardcoded regex");
    let tag_re = Regex::new(r"<[^>]+>").expect("hardcoded regex");
    let snippets: Vec<String> = snip_re
        .captures_iter(body)
        .map(|c| unescape_entities(strip_tags(&tag_re, &c[1]).trim()))
        .collect();
    let mut results = Vec::new();
    for (i, cap) in link_re.captures_iter(body).enumerate() {
        if results.len() >= max {
            break;
        }
        let href = cap[1].to_string();
        // DDG wraps outbound links: //duckduckgo.com/l/?uddg=<url>&...
        let target = if let Some(pos) = href.find("uddg=") {
            let rest = &href[pos + 5..];
            let end = rest.find('&').unwrap_or(rest.len());
            percent_decode(&rest[..end])
        } else {
            href.clone()
        };
        if target.starts_with("//") || !target.starts_with("http") {
            continue;
        }
        let title = unescape_entities(strip_tags(&tag_re, &cap[2]).trim());
        results.push(SearchHit {
            title,
            url: target,
            snippet: snippets.get(i).cloned().unwrap_or_default(),
            source: "duckduckgo".to_string(),
        });
    }
    results
}

/// Decode a base64url string (no padding required). Used for Bing's
/// `u=a1<base64url>` redirect parameter.
fn base64_url_decode(s: &str) -> Option<String> {
    let mut vals = Vec::with_capacity(s.len() * 3 / 4 + 3);
    let mut acc: u32 = 0;
    let mut nbits: u32 = 0;
    for &b in s.as_bytes() {
        let v: u32 = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a') as u32 + 26,
            b'0'..=b'9' => (b - b'0') as u32 + 52,
            b'-' => 62,
            b'_' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | v;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            vals.push((acc >> nbits) as u8);
        }
    }
    String::from_utf8(vals).ok()
}

/// Unwrap a Bing result href: `https://www.bing.com/ck/a?...&u=a1<...>`
/// carries the real URL base64url-encoded in `u` (prefix `a1`).
fn bing_unwrap(href: &str) -> Option<String> {
    if !href.contains("bing.com/ck/") {
        return if href.starts_with("http") { Some(href.to_string()) } else { None };
    }
    let pos = href.find("&u=")?;
    let rest = &href[pos + 3..];
    let end = rest.find('&').unwrap_or(rest.len());
    let raw = &rest[..end];
    let encoded = raw.strip_prefix("a1")?;
    base64_url_decode(encoded).filter(|u| u.starts_with("http"))
}

/// Parse Bing HTML results (`li.b_algo` blocks).
fn parse_bing_html(body: &str, max: usize) -> Vec<SearchHit> {
    let block_re = Regex::new(r#"(?s)<li class="b_algo"[^>]*>(.*?)</li>"#).expect("hardcoded regex");
    let title_re = Regex::new(r#"(?s)<h2[^>]*>\s*<a[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#)
        .expect("hardcoded regex");
    let snip_re = Regex::new(r#"(?s)<p[^>]*>(.*?)</p>"#).expect("hardcoded regex");
    let tag_re = Regex::new(r"<[^>]+>").expect("hardcoded regex");
    let mut results = Vec::new();
    for block in block_re.captures_iter(body) {
        if results.len() >= max {
            break;
        }
        let inner = &block[1];
        let Some(tcap) = title_re.captures(inner) else { continue };
        let href = tcap[1].replace("&amp;", "&");
        let Some(target) = bing_unwrap(&href) else { continue };
        let title = unescape_entities(strip_tags(&tag_re, &tcap[2]).trim());
        if title.is_empty() {
            continue;
        }
        let snippet = snip_re
            .captures(inner)
            .map(|c| unescape_entities(strip_tags(&tag_re, &c[1]).trim()))
            .unwrap_or_default();
        results.push(SearchHit {
            title,
            url: target,
            snippet,
            source: "bing".to_string(),
        });
    }
    results
}

/// Normalize a URL for dedupe: lowercase host, drop `www.`, fragment,
/// tracking params and a trailing slash.
pub(crate) fn normalize_url(url: &str) -> String {
    let no_frag = url.split('#').next().unwrap_or(url);
    let (scheme_host, rest) = match no_frag.find("://") {
        Some(i) => {
            let after = &no_frag[i + 3..];
            let slash = after.find(['/', '?']).unwrap_or(after.len());
            let host = after[..slash].to_lowercase();
            let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
            (format!("{}://{}{}", &no_frag[..i], host, ""), &after[slash..])
        }
        None => (String::new(), no_frag),
    };
    let (path, query) = match rest.find('?') {
        Some(q) => (&rest[..q], &rest[q + 1..]),
        None => (rest, ""),
    };
    let path = path.strip_suffix('/').unwrap_or(path);
    let mut kept: Vec<&str> = query
        .split('&')
        .filter(|kv| {
            !kv.is_empty()
                && !kv.starts_with("utm_")
                && !kv.starts_with("fbclid")
                && !kv.starts_with("gclid")
        })
        .collect();
    kept.sort();
    if kept.is_empty() {
        format!("{scheme_host}{path}")
    } else {
        format!("{scheme_host}{path}?{}", kept.join("&"))
    }
}

/// Merge per-backend hit lists: dedupe by normalized URL, score by
/// reciprocal rank summed across backends (a hit two backends agree
/// on outranks a hit only one found), keep the richest snippet.
fn merge_hits(lists: Vec<Vec<SearchHit>>, max: usize) -> Vec<SearchHit> {
    use std::collections::HashMap as Map;
    let mut order: Vec<String> = Vec::new();
    let mut by_url: Map<String, (SearchHit, f64, Vec<String>)> = Map::new();
    for list in lists {
        for (rank, hit) in list.into_iter().enumerate() {
            let key = normalize_url(&hit.url);
            let score = 1.0 / (rank as f64 + 2.0);
            match by_url.get_mut(&key) {
                Some((existing, total, sources)) => {
                    *total += score;
                    if hit.snippet.len() > existing.snippet.len() {
                        existing.snippet = hit.snippet;
                    }
                    if !sources.contains(&hit.source) {
                        sources.push(hit.source);
                    }
                }
                None => {
                    order.push(key.clone());
                    by_url.insert(key, (hit.clone(), score, vec![hit.source]));
                }
            }
        }
    }
    let mut merged: Vec<(SearchHit, f64, Vec<String>)> =
        order.into_iter().filter_map(|k| by_url.remove(&k)).collect();
    merged.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    merged.truncate(max);
    merged
        .into_iter()
        .map(|(mut hit, _, sources)| {
            hit.source = sources.join("+");
            hit
        })
        .collect()
}

/// Does this query call for the GitHub repository search booster?
fn query_is_about_repos(query: &str) -> bool {
    let q = query.to_lowercase();
    q.contains("github") || q.contains("repo") || q.contains("repository")
        || q.contains("repositories")
}

/// Fetch one backend page (search results HTML/JSON) with the shared
/// SSRF-protected fetcher and a browser UA.
async fn fetch_backend(url: &str, timeout: u64) -> Result<String, String> {
    let fetched = fetch_url("GET", url, &engine_headers(), None, timeout)
        .await
        .map_err(|e| e.to_string())?;
    if !(200..300).contains(&fetched.status) {
        return Err(format!("status {}", fetched.status));
    }
    Ok(fetched.body)
}

/// DuckDuckGo backend.
async fn search_ddg(query: &str, max: usize, timeout: u64) -> Result<Vec<SearchHit>, String> {
    let url = format!("https://html.duckduckgo.com/html/?q={}", url_encode(query));
    let body = fetch_backend(&url, timeout).await?;
    Ok(parse_ddg_html(&body, max))
}

/// Bing backend.
async fn search_bing(query: &str, max: usize, timeout: u64) -> Result<Vec<SearchHit>, String> {
    let url = format!("https://www.bing.com/search?q={}&count=20", url_encode(query));
    let body = fetch_backend(&url, timeout).await?;
    Ok(parse_bing_html(&body, max))
}

/// GitHub repository search API backend (keyless; sorted by stars).
/// Snippets carry the star count so repo answers show real numbers.
async fn search_github_repos(query: &str, max: usize, timeout: u64) -> Result<Vec<SearchHit>, String> {
    // Strip the word "github" itself — it only pollutes the API query.
    let cleaned = query
        .split_whitespace()
        .filter(|w| !w.eq_ignore_ascii_case("github"))
        .collect::<Vec<_>>()
        .join(" ");
    let q = if cleaned.is_empty() { query.to_string() } else { cleaned };
    let url = format!(
        "https://api.github.com/search/repositories?q={}&sort=stars&order=desc&per_page={}",
        url_encode(&q),
        max.min(10)
    );
    let body = fetch_backend(&url, timeout).await?;
    let json: Value = serde_json::from_str(&body).map_err(|e| format!("github api parse: {e}"))?;
    let mut hits = Vec::new();
    if let Some(items) = json["items"].as_array() {
        for item in items.iter().take(max) {
            let name = item["full_name"].as_str().unwrap_or_default();
            let url = item["html_url"].as_str().unwrap_or_default();
            if name.is_empty() || url.is_empty() {
                continue;
            }
            let stars = item["stargazers_count"].as_u64().unwrap_or(0);
            let lang = item["language"].as_str().unwrap_or("");
            let desc = item["description"].as_str().unwrap_or("");
            let snippet = format!("★ {stars} · {lang} · {desc}");
            hits.push(SearchHit {
                title: name.to_string(),
                url: url.to_string(),
                snippet,
                source: "github".to_string(),
            });
        }
    }
    Ok(hits)
}

// ---------------------------------------------------------------------------
// web_search
// ---------------------------------------------------------------------------

/// One full backend fan-out for `query`: merged hits, the sources
/// that produced them, failure notes, and how many backends answered
/// at all (0 = everything is down, distinct from "no results").
pub(crate) async fn search_all(
    query: &str,
    max_results: usize,
    timeout: u64,
) -> (Vec<SearchHit>, Vec<String>, Vec<String>, usize) {
    let want_github = query_is_about_repos(query);
    let (ddg_res, bing_res, gh_res) = tokio::join!(
        search_ddg(query, max_results, timeout),
        search_bing(query, max_results, timeout),
        async {
            if want_github {
                search_github_repos(query, max_results, timeout).await
            } else {
                Ok(Vec::new())
            }
        }
    );
    let mut lists: Vec<Vec<SearchHit>> = Vec::new();
    let mut sources: Vec<String> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    let mut answered = 0usize;
    for (name, res) in [
        ("duckduckgo", ddg_res),
        ("bing", bing_res),
        ("github", gh_res),
    ] {
        if !want_github && name == "github" {
            continue;
        }
        match res {
            Ok(hits) => {
                answered += 1;
                if !hits.is_empty() {
                    sources.push(name.to_string());
                    lists.push(hits);
                }
            }
            Err(e) => failures.push(format!("{name}: {e}")),
        }
    }
    if lists.is_empty() {
        return (Vec::new(), sources, failures, answered);
    }
    (merge_hits(lists, max_results), sources, failures, answered)
}

/// Question tails that make HTML search backends drift or return
/// nothing, in Vietnamese and English. The keyword core before the
/// tail is what the backends can actually match.
const QUESTION_TAILS: &[&str] = &[
    "bao nhiêu",
    "là bao nhiêu",
    "là gì",
    "như thế nào",
    "thế nào",
    "ở đâu",
    "khi nào",
    "tại sao",
    "có những gì",
    "gồm những gì",
    "how much",
    "how many",
    "what is",
    "what's",
    "tell me",
    "please",
];

/// Reduce a question-shaped query to its keyword core: cut at the
/// first question tail, cap at 8 words. `None` when nothing would
/// change or the core would be too short to mean anything.
pub(crate) fn simplify_query(query: &str) -> Option<String> {
    let lowered = query.to_lowercase();
    let mut cut = lowered.len();
    for tail in QUESTION_TAILS {
        if let Some(pos) = lowered.find(tail) {
            cut = cut.min(pos);
        }
    }
    // Work on the lowered text throughout: `cut` is a byte index
    // into it, and backends match case-insensitively anyway.
    let core = lowered[..cut].trim().trim_end_matches(['?', '.', ',', ';']);
    let words: Vec<&str> = core.split_whitespace().collect();
    if words.len() < 2 {
        return None;
    }
    let capped: String = words.iter().take(8).cloned().collect::<Vec<_>>().join(" ");
    if capped == lowered.trim() {
        return None;
    }
    Some(capped)
}

/// Keep only hits whose title/snippet shares at least one query
/// word. Safety valve: if that would drop everything, return the
/// hits unchanged — a weak result beats a false "no results".
pub(crate) fn filter_relevant(query: &str, hits: Vec<SearchHit>) -> Vec<SearchHit> {
    let tokens: Vec<String> = query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 2)
        .map(|w| w.to_string())
        .collect();
    if tokens.is_empty() {
        return hits;
    }
    let kept: Vec<SearchHit> = hits
        .iter()
        .filter(|h| {
            let text = format!("{} {}", h.title, h.snippet).to_lowercase();
            tokens.iter().any(|t| text.contains(t.as_str()))
        })
        .cloned()
        .collect();
    if kept.is_empty() {
        hits
    } else {
        kept
    }
}

pub struct WebSearch;
#[async_trait]
impl Tool for WebSearch {
    fn name(&self) -> &str {
        "web_search"
    }
    fn description(&self) -> &str {
        "Search the web across MULTIPLE backends at once (DuckDuckGo + Bing merged and ranked; \
         GitHub's repository API joins in automatically for repo/GitHub queries). No API key needed. \
         Returns title/URL/snippet/source per result. \
         Use for factual lookups, current events, documentation, or finding a page to read next. \
         For GitHub TRENDING repos specifically, use `github_trending` -- it reads the real \
         trending page (stars today), which a general search cannot reproduce. \
         Do NOT use when you already have a URL -- use `web_fetch` to read it directly. \
         `query` is required; keep queries SHORT and keyword-style, in the language of the \
         information sought (Vietnamese facts → Vietnamese keywords) — full-sentence questions \
         ('giá vàng hôm nay bao nhiêu một lượng') make the backends drift to unrelated pages, \
         while keywords ('giá vàng SJC hôm nay') return the actual sources. \
         Set `fetch_top: true` to also fetch the full text of the top result in one call \
         (saves a round-trip when you need details, not just links). \
         The snippets ARE citable evidence: when a fact you need (a price, a date, a figure) \
         appears in a snippet, you may answer from it with attribution — you do not have to \
         fetch the page first, and a failed fetch never erases what the snippets already gave you. \
         VAGUE QUERIES: when the user asks vaguely (e.g. 'tìm list nhạc Sơn Tùng'), expand the query \
         intelligently yourself -- 'Sơn Tùng M-TP playlist hay nhất 2024'. If a music/video/product \
         tool exists (spotify_search, etc.) and fits better, prefer it over web_search."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("query", "string", "Search query"),
                ("max_results", "integer", "Max results to return (default 8)"),
                ("timeout", "integer", "Timeout in seconds (default 12)"),
                ("fetch_top", "boolean", "Also fetch the top result's full text (default false)"),
            ],
            &["query"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let query = req_str(&args, "query")?;
        let max_results = opt_u64(&args, "max_results", 8).clamp(1, 20) as usize;
        let timeout = opt_u64(&args, "timeout", 12).clamp(3, 60);
        let fetch_top = args.get("fetch_top").and_then(|v| v.as_bool()).unwrap_or(false);

        // Cache hit: skip the network entirely.
        let cache_key = format!("{query}|{max_results}");
        if let Ok(mut cache) = SEARCH_CACHE.lock() {
            if let Some(cached) = cache.get(&cache_key) {
                if let Ok(v) = serde_json::from_str::<Value>(&cached) {
                    return Ok(v);
                }
            }
        }

        // Fan out to every backend in parallel; each is independent,
        // so one being down/slow/empty cannot sink the search.
        let (mut merged, mut sources, failures, answered) =
            search_all(&query, max_results, timeout).await;

        // Conversational queries defeat the backends: measured live,
        // "giá vàng SJC hôm nay bao nhiêu 1 lượng" returned ZERO hits
        // while the keyword form "giá vàng SJC hôm nay" returned six
        // good ones. When a long question-shaped query finds almost
        // nothing, retry once with its keyword core.
        let mut simplified_query: Option<String> = None;
        if merged.len() < 2 {
            if let Some(simple) = simplify_query(&query) {
                let (m2, s2, _, _) = search_all(&simple, max_results, timeout).await;
                if m2.len() > merged.len() {
                    merged = m2;
                    sources = s2;
                    simplified_query = Some(simple);
                }
            }
        }

        if merged.is_empty() {
            if answered == 0 {
                // Every backend that ran failed — say so honestly
                // instead of pretending there were no results.
                return Err(ToolError::Http(format!(
                    "all search backends failed: {}",
                    failures.join("; ")
                )));
            }
            // Backends answered but found nothing.
            return Ok(serde_json::json!({
                "query": query,
                "results": [],
                "count": 0,
                "sources": sources,
            }));
        }

        // Drop junk hits that share no word with the query (measured:
        // tea-set shops ranking for a population question). The
        // filter never empties the list — if everything looks
        // unrelated, the original hits stand.
        let merged = filter_relevant(&query, merged);
        let results: Vec<Value> = merged
            .iter()
            .map(|h| {
                serde_json::json!({
                    "title": h.title,
                    "url": h.url,
                    "snippet": h.snippet,
                    "source": h.source,
                })
            })
            .collect();

        let mut out = serde_json::json!({
            "query": query,
            "results": results,
            "count": results.len(),
            "sources": sources,
        });
        if let Some(simple) = &simplified_query {
            out["simplified_query"] = serde_json::json!(simple);
        }

        // fetch_top: save the LLM a round-trip by fetching the best result now.
        if fetch_top {
            if let Some(top) = out["results"].as_array().and_then(|r| r.first()) {
                if let Some(top_url) = top["url"].as_str() {
                    match fetch_page_text(top_url, timeout).await {
                        Ok(text) => {
                            out["top_content"] = serde_json::json!({
                                "url": top_url,
                                "text": text.chars().take(8000).collect::<String>(),
                            });
                        }
                        Err(e) => {
                            out["top_content_error"] = serde_json::json!(e.to_string());
                        }
                    }
                }
            }
        }

        // Cache the response (without top_content — that's fetched fresh).
        if !fetch_top {
            if let Ok(mut cache) = SEARCH_CACHE.lock() {
                cache.put(cache_key, out.to_string());
            }
        }
        Ok(out)
    }
}

/// Fetch a page and extract its readable text. Uses the fetch cache.
pub(crate) async fn fetch_page_text(url: &str, timeout: u64) -> Result<String, ToolError> {
    if let Ok(mut cache) = FETCH_CACHE.lock() {
        if let Some(cached) = cache.get(url) {
            return Ok(cached);
        }
    }
    let fetched: Fetched = fetch_url("GET", url, &HashMap::new(), None, timeout).await?;
    if !(200..300).contains(&fetched.status) {
        return Err(ToolError::Http(format!(
            "fetch returned status {}",
            fetched.status
        )));
    }
    let (_title, text) = extract_text(&fetched.body);
    if let Ok(mut cache) = FETCH_CACHE.lock() {
        cache.put(url.to_string(), text.clone());
    }
    Ok(text)
}

// ---------------------------------------------------------------------------
// web_fetch — download a page and extract readable text
// ---------------------------------------------------------------------------

pub struct WebFetch;
#[async_trait]
impl Tool for WebFetch {
    fn name(&self) -> &str {
        "web_fetch"
    }
    fn description(&self) -> &str {
        "Fetch one web page and extract its title and readable text (SSRF-protected, follows redirects). \
         Use when you have a specific URL to read -- typically a URL found via `web_search`. \
         Do NOT use to discover URLs -- use `web_search` first. Do NOT use for pages needing login or JavaScript rendering. \
         Pages that load their data with JavaScript (price boards, dashboards) often return little or \
         no text — that is a property of the page, not a reason to give up: fall back to the \
         `web_search` snippets for that page or try another result. \
         `url` is required and must be http(s)."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("url", "string", "Page URL (http/https only)"),
                ("max_chars", "integer", "Max text characters to return (default 20000)"),
                ("timeout", "integer", "Timeout in seconds (default 30)"),
            ],
            &["url"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let url = req_str(&args, "url")?;
        let max_chars = opt_u64(&args, "max_chars", 20_000).clamp(100, 200_000) as usize;
        let timeout = opt_u64(&args, "timeout", 20).clamp(3, 60);

        // Cache hit: return instantly.
        let cache_key = format!("{url}|{max_chars}");
        if let Ok(mut cache) = FETCH_CACHE.lock() {
            if let Some(cached) = cache.get(&cache_key) {
                if let Ok(v) = serde_json::from_str::<Value>(&cached) {
                    return Ok(v);
                }
            }
        }

        let fetched = fetch_url("GET", &url, &HashMap::new(), None, timeout).await?;
        if !(200..300).contains(&fetched.status) {
            return Err(ToolError::Http(format!(
                "fetch returned status {}",
                fetched.status
            )));
        }

        let is_html = fetched
            .headers
            .get("content-type")
            .map(|ct| ct.contains("html"))
            .unwrap_or(true);

        let (title, text) = if is_html {
            extract_text(&fetched.body)
        } else {
            (String::new(), fetched.body.clone())
        };

        let truncated = text.len() > max_chars;
        let text: String = text.chars().take(max_chars).collect();

        let out = serde_json::json!({
            "url": url,
            "final_url": fetched.final_url,
            "status": fetched.status,
            "title": title,
            "text": text,
            "truncated": truncated || fetched.truncated,
        });
        // Cache for 30 minutes.
        if let Ok(mut cache) = FETCH_CACHE.lock() {
            cache.put(cache_key, out.to_string());
        }
        Ok(out)
    }
}

/// The page's main content region, when marked up: the longest
/// `<main>` or `<article>` block. Falls back to the whole document.
pub(crate) fn main_region(html: &str) -> &str {
    let mut best: Option<&str> = None;
    for tag in ["main", "article"] {
        let re = Regex::new(&format!(r"(?is)<{tag}[^>]*>(.*?)</{tag}>")).expect("hardcoded regex");
        for cap in re.captures_iter(html) {
            let inner = cap.get(1).map(|m| m.as_str()).unwrap_or("");
            if best.map(|b| inner.len() > b.len()).unwrap_or(true) {
                best = Some(inner);
            }
        }
    }
    match best {
        Some(region) if region.len() >= 400 => region,
        _ => html,
    }
}

/// Extract (title, readable text) from raw HTML: boilerplate blocks
/// (nav/header/footer/aside/forms/scripts) are dropped, the main
/// region is preferred, and block boundaries become newlines so the
/// paragraph structure survives for the reader.
pub(crate) fn extract_text(html: &str) -> (String, String) {
    let title_re = Regex::new(r"(?is)<title[^>]*>(.*?)</title>").expect("hardcoded regex");
    let ws_re = Regex::new(r"\s+").expect("hardcoded regex");
    let title = title_re
        .captures(html)
        .map(|c| unescape_entities(ws_re.replace_all(c[1].trim(), " ").into_owned().as_str()))
        .unwrap_or_default();

    let region = main_region(html);
    // Note: the `regex` crate has no backreferences, so closing tags
    // are matched loosely (`</\w+>`) — good enough for stripping.
    let block_re = Regex::new(
        r"(?is)<(script|style|noscript|nav|header|footer|aside|form|iframe|svg|button|select|textarea)[^>]*>.*?</\w+>",
    )
    .expect("hardcoded regex");
    let no_blocks = block_re.replace_all(region, " ");
    let break_re =
        Regex::new(r"(?i)</(p|div|li|ul|ol|h[1-6]|tr|article|section|blockquote|pre)>|<br\s*/?>")
            .expect("hardcoded regex");
    let with_breaks = break_re.replace_all(&no_blocks, "\n");
    let tag_re = Regex::new(r"<[^>]+>").expect("hardcoded regex");
    let no_tags = tag_re.replace_all(&with_breaks, " ");
    let unescaped = unescape_entities(&no_tags);
    // Per-line cleanup: collapse spaces, drop empty lines.
    let mut lines: Vec<String> = Vec::new();
    for line in unescaped.lines() {
        let clean = ws_re.replace_all(line.trim(), " ").into_owned();
        if !clean.is_empty() {
            lines.push(clean);
        }
    }
    (title, lines.join("\n"))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ddg_redirect_unwraps() {
        let href = "//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fa%3Fx%3D1&rut=abc";
        let pos = href.find("uddg=").unwrap();
        let rest = &href[pos + 5..];
        let end = rest.find('&').unwrap();
        assert_eq!(percent_decode(&rest[..end]), "https://example.com/a?x=1");
    }

    #[test]
    fn html_text_extraction() {
        let html = r#"<html><head><title>My Page</title><style>.x{}</style></head>
            <body><script>alert(1)</script><h1>Hello</h1><p>World &amp; co</p></body></html>"#;
        let (title, text) = extract_text(html);
        assert_eq!(title, "My Page");
        assert!(text.contains("Hello"));
        assert!(text.contains("World & co"));
        assert!(!text.contains("alert"));
    }

    #[tokio::test]
    async fn fetch_blocks_private_host() {
        let err = WebFetch
            .execute(serde_json::json!({"url": "http://127.0.0.1:9/"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("blocked"));
    }

    #[tokio::test]
    async fn fetch_example_com_when_online() {
        let res = WebFetch
            .execute(serde_json::json!({"url": "https://example.com", "timeout": 15}))
            .await;
        match res {
            Ok(v) => {
                assert_eq!(v["title"], "Example Domain");
                assert!(v["text"].as_str().unwrap().contains("Example Domain"));
            }
            Err(ToolError::Http(_)) | Err(ToolError::Timeout(_)) => {
                eprintln!("skipping live assertion: no usable internet");
            }
            Err(e) => panic!("unexpected error: {e}"),
        }
    }

    #[test]
    fn bing_unwrap_decodes_ck_redirect() {
        // u=a1<base64url("https://example.com/")>
        let href = "https://www.bing.com/ck/a?!&&p=abc&u=a1aHR0cHM6Ly9leGFtcGxlLmNvbS8&ntb=1";
        assert_eq!(bing_unwrap(href).as_deref(), Some("https://example.com/"));
        assert_eq!(
            bing_unwrap("https://rust-lang.org/").as_deref(),
            Some("https://rust-lang.org/")
        );
        assert_eq!(bing_unwrap("/relative/path"), None);
    }

    #[test]
    fn bing_html_parses_blocks() {
        let html = r#"<ol id="b_results">
          <li class="b_algo"><h2><a target="_blank" href="https://www.bing.com/ck/a?!&amp;&amp;p=x&amp;u=a1aHR0cHM6Ly9ydXN0LWxhbmcub3JnLw&amp;ntb=1">Rust Language</a></h2>
          <div class="b_caption"><p>A language empowering everyone.</p></div></li>
          <li class="b_algo"><h2><a href="https://doc.rust-lang.org/">Rust Docs</a></h2>
          <p>Documentation for Rust.</p></li>
        </ol>"#;
        let hits = parse_bing_html(html, 8);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].url, "https://rust-lang.org/");
        assert_eq!(hits[0].title, "Rust Language");
        assert_eq!(hits[0].snippet, "A language empowering everyone.");
        assert_eq!(hits[0].source, "bing");
        assert_eq!(hits[1].url, "https://doc.rust-lang.org/");
    }

    #[test]
    fn normalize_url_for_dedupe() {
        assert_eq!(
            normalize_url("https://www.Example.com/path/?utm_source=x&b=1#frag"),
            "https://example.com/path?b=1"
        );
        assert_eq!(normalize_url("https://example.com/a/"), "https://example.com/a");
        assert_eq!(normalize_url("https://example.com/a"), "https://example.com/a");
    }

    #[test]
    fn merge_dedupes_and_rewards_agreement() {
        let hit = |url: &str, title: &str, src: &str| SearchHit {
            title: title.to_string(),
            url: url.to_string(),
            snippet: String::new(),
            source: src.to_string(),
        };
        let merged = merge_hits(
            vec![
                vec![hit("https://a.dev/1", "A1", "duckduckgo"), hit("https://shared.dev/x", "S", "duckduckgo")],
                vec![hit("https://shared.dev/x/", "S2", "bing"), hit("https://b.dev/2", "B2", "bing")],
            ],
            10,
        );
        // The shared URL (both backends) ranks first and merges sources.
        assert_eq!(merged[0].url, "https://shared.dev/x");
        assert_eq!(merged[0].source, "duckduckgo+bing");
        assert_eq!(merged.len(), 3);
    }

    #[test]
    fn entities_decode_numeric_and_nbsp() {
        assert_eq!(unescape_entities("a &#183; b&nbsp;c &#x27;q&#x27; &#39;x&#39;"), "a · b c 'q' 'x'");
        assert_eq!(unescape_entities("fish &amp; chips"), "fish & chips");
    }

    #[test]
    fn repo_queries_detected() {
        assert!(query_is_about_repos("github trending repos"));
        assert!(query_is_about_repos("best rust repositories"));
        assert!(!query_is_about_repos("thời tiết hôm nay"));
    }

    #[tokio::test]
    async fn search_parses_ddg_html_when_online() {
        let res = WebSearch
            .execute(serde_json::json!({"query": "rust programming language", "max_results": 3, "timeout": 20}))
            .await;
        match res {
            Ok(v) => {
                let results = v["results"].as_array().unwrap();
                assert!(!results.is_empty(), "expected at least one result");
                assert!(results[0]["url"].as_str().unwrap().starts_with("http"));
            }
            Err(ToolError::Http(_)) | Err(ToolError::Timeout(_)) => {
                eprintln!("skipping live assertion: no usable internet / DDG blocked");
            }
            Err(e) => panic!("unexpected error: {e}"),
        }
    }
}

#[cfg(test)]
mod search_quality_tests {
    use super::*;

    #[test]
    fn simplify_query_cuts_question_tails() {
        assert_eq!(
            simplify_query("giá vàng SJC hôm nay bao nhiêu 1 lượng").as_deref(),
            Some("giá vàng sjc hôm nay")
        );
        assert_eq!(
            simplify_query("dân số Việt Nam năm 2024 là bao nhiêu").as_deref(),
            Some("dân số việt nam năm 2024")
        );
        assert_eq!(
            simplify_query("how much is the iPhone 17 in Vietnam").as_deref(),
            None // tail at position 0 -> core too short, no retry
        );
        assert_eq!(simplify_query("giá vàng SJC hôm nay"), None); // already keywords
        assert_eq!(simplify_query("rust"), None); // single word
    }

    #[test]
    fn filter_relevant_drops_zero_overlap_junk() {
        let hits = vec![
            SearchHit {
                title: "Giá vàng SJC hôm nay".into(),
                url: "https://example.com/a".into(),
                snippet: "Bảng giá vàng mới nhất".into(),
                source: "bing".into(),
            },
            SearchHit {
                title: "Tea Set Deluxe".into(),
                url: "https://example.com/tea".into(),
                snippet: "Curated tea sets and teapots".into(),
                source: "bing".into(),
            },
        ];
        let kept = filter_relevant("giá vàng SJC", hits.clone());
        assert_eq!(kept.len(), 1);
        assert!(kept[0].url.ends_with("/a"));
        // Safety valve: all junk -> original list stands.
        let junk = vec![hits[1].clone()];
        assert_eq!(filter_relevant("giá vàng SJC", junk).len(), 1);
    }
}
