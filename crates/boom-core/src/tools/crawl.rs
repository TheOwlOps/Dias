//! `web_map` + `web_crawl` — Firecrawl-style site discovery and
//! crawling, written natively for Boom.
//!
//! `web_map` discovers a site's URLs from its sitemap(s) and the
//! links on its entry page. `web_crawl` BFS-crawls a site from a
//! seed URL (same host, depth/limit bounded, robots.txt respected)
//! and returns every page as clean Markdown via `web_scrape`'s
//! converter.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;

use async_trait::async_trait;
use regex::Regex;
use serde_json::Value;

use super::http::{fetch_url, Fetched};
use super::scrape::{extract_links, html_to_markdown, page_metadata};
use super::web::normalize_url;
use super::{opt_str, opt_u64, req_str, schema_of, Tool, ToolError};

const BROWSER_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36";

fn headers() -> HashMap<String, String> {
    HashMap::from([("User-Agent".to_string(), BROWSER_UA.to_string())])
}

/// scheme://authority (lowercased) of a URL.
fn origin_of(url: &str) -> Option<String> {
    let scheme_end = url.find("://")?;
    let after = &url[scheme_end + 3..];
    let auth_end = after.find(['/', '?', '#']).unwrap_or(after.len());
    Some(format!(
        "{}://{}",
        &url[..scheme_end],
        after[..auth_end].to_lowercase()
    ))
}

fn path_of(url: &str) -> String {
    let scheme_end = url.find("://").map(|i| i + 3).unwrap_or(0);
    let after = &url[scheme_end..];
    match after.find('/') {
        Some(i) => after[i..].split(['?', '#']).next().unwrap_or("/").to_string(),
        None => "/".to_string(),
    }
}

// ---------------------------------------------------------------------------
// robots.txt
// ---------------------------------------------------------------------------

#[derive(Default, Debug)]
pub(crate) struct Robots {
    disallow: Vec<String>,
    sitemaps: Vec<String>,
}

impl Robots {
    /// Parse a robots.txt body. Only the `*` group (and any group
    /// naming Boom) is honored — that is what applies to this client.
    pub(crate) fn parse(body: &str) -> Robots {
        let mut robots = Robots::default();
        let mut applies = false;
        for line in body.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let Some((key, value)) = line.split_once(':') else { continue };
            let key = key.trim().to_lowercase();
            let value = value.trim();
            match key.as_str() {
                "user-agent" => {
                    let v = value.to_lowercase();
                    applies = v == "*" || v.starts_with("boom");
                }
                "disallow" if applies => {
                    if !value.is_empty() {
                        robots.disallow.push(value.to_string());
                    }
                }
                "sitemap" => robots.sitemaps.push(value.to_string()),
                _ => {}
            }
        }
        robots
    }

    pub(crate) fn allowed(&self, url: &str) -> bool {
        let path = path_of(url);
        !self.disallow.iter().any(|d| path.starts_with(d.as_str()))
    }
}

// ---------------------------------------------------------------------------
// Sitemaps
// ---------------------------------------------------------------------------

/// Extract <loc> values from a sitemap document; the bool reports
/// whether the document is a sitemap INDEX (locs = child sitemaps).
fn parse_sitemap(body: &str) -> (Vec<String>, bool) {
    let loc_re = Regex::new(r"(?is)<loc>\s*([^<\s]+)\s*</loc>").expect("hardcoded regex");
    let locs = loc_re
        .captures_iter(body)
        .map(|c| c[1].trim().to_string())
        .collect();
    (locs, body.contains("<sitemapindex"))
}

// ---------------------------------------------------------------------------
// web_map
// ---------------------------------------------------------------------------

pub struct WebMap;

#[async_trait]
impl Tool for WebMap {
    fn name(&self) -> &str {
        "web_map"
    }
    fn description(&self) -> &str {
        "Discover the URLs of a website: reads its sitemap.xml (and any sitemaps listed in \
         robots.txt) plus the links on the entry page, deduped. Use to see what a site \
         contains before crawling, or to find a specific page on a site. Optional `search` \
         filters URLs/titles by a substring. Pair with `web_crawl` when you also need the \
         pages' content."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("url", "string", "Site or page URL to map from"),
                ("search", "string", "Optional substring filter for URLs/titles"),
                ("limit", "integer", "Max URLs to return (default 100)"),
                ("timeout", "integer", "Timeout in seconds per fetch (default 15)"),
            ],
            &["url"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let url = req_str(&args, "url")?;
        let search = opt_str(&args, "search", "").to_lowercase();
        let limit = opt_u64(&args, "limit", 100).clamp(1, 500) as usize;
        let timeout = opt_u64(&args, "timeout", 15).clamp(3, 60);
        let origin = origin_of(&url)
            .ok_or_else(|| ToolError::InvalidArgs(format!("bad url: {url}")))?;

        let mut found: Vec<(String, String)> = Vec::new(); // (url, title)
        let mut seen: HashSet<String> = HashSet::new();
        let mut push = |u: String, title: String, found: &mut Vec<(String, String)>, seen: &mut HashSet<String>| {
            if origin_of(&u).as_deref() == Some(origin.as_str()) {
                let key = normalize_url(&u);
                if seen.insert(key) {
                    found.push((u, title));
                }
            }
        };

        // Robots first: it may list extra sitemaps.
        let mut sitemap_urls = vec![format!("{origin}/sitemap.xml")];
        if let Ok(f) = fetch_url("GET", &format!("{origin}/robots.txt"), &headers(), None, timeout).await {
            if (200..300).contains(&f.status) {
                let robots = Robots::parse(&f.body);
                for sm in robots.sitemaps {
                    if !sitemap_urls.contains(&sm) {
                        sitemap_urls.push(sm);
                    }
                }
            }
        }
        // Sitemaps (one level of index recursion, max 5 documents).
        let mut queue: VecDeque<String> = sitemap_urls.into_iter().collect();
        let mut docs = 0usize;
        while let Some(sm) = queue.pop_front() {
            if docs >= 5 {
                break;
            }
            docs += 1;
            let Ok(f) = fetch_url("GET", &sm, &headers(), None, timeout).await else {
                continue;
            };
            if !(200..300).contains(&f.status) {
                continue;
            }
            let (locs, is_index) = parse_sitemap(&f.body);
            if is_index {
                for child in locs {
                    queue.push_back(child);
                }
            } else {
                for loc in locs {
                    push(loc, String::new(), &mut found, &mut seen);
                }
            }
        }
        // Entry page links (anchor text doubles as a title hint).
        if let Ok(f) = fetch_url("GET", &url, &headers(), None, timeout).await {
            if (200..300).contains(&f.status) {
                for (link, text) in extract_links(&f.body, &f.final_url) {
                    push(link, text, &mut found, &mut seen);
                }
            }
        }

        let mut links: Vec<Value> = found
            .into_iter()
            .filter(|(u, t)| {
                search.is_empty()
                    || u.to_lowercase().contains(&search)
                    || t.to_lowercase().contains(&search)
            })
            .take(limit)
            .map(|(u, t)| serde_json::json!({ "url": u, "title": t }))
            .collect();
        links.sort_by(|a, b| a["url"].as_str().cmp(&b["url"].as_str()));
        Ok(serde_json::json!({
            "url": url,
            "count": links.len(),
            "links": links,
        }))
    }
}

// ---------------------------------------------------------------------------
// web_crawl
// ---------------------------------------------------------------------------

const ASSET_EXTENSIONS: &[&str] = &[
    ".png", ".jpg", ".jpeg", ".gif", ".svg", ".webp", ".ico", ".css", ".js", ".json", ".xml",
    ".pdf", ".zip", ".gz", ".tar", ".mp4", ".mp3", ".wav", ".woff", ".woff2", ".ttf",
];

fn is_asset_url(url: &str) -> bool {
    let path = path_of(url).to_lowercase();
    ASSET_EXTENSIONS.iter().any(|e| path.ends_with(e))
}

pub(crate) struct CrawlOutcome {
    pub(crate) pages: Vec<Value>,
    pub(crate) errors: Vec<Value>,
    pub(crate) skipped_robots: usize,
}

/// The crawl core, generic over the fetcher so tests can run it
/// against an in-memory site.
pub(crate) async fn crawl_site<F, Fut>(
    start: &str,
    max_depth: usize,
    limit: usize,
    per_page_chars: usize,
    timeout: u64,
    fetch: F,
) -> CrawlOutcome
where
    F: Fn(String, u64) -> Fut,
    Fut: Future<Output = Result<Fetched, ToolError>>,
{
    let origin = origin_of(start).unwrap_or_default();
    let mut outcome = CrawlOutcome { pages: Vec::new(), errors: Vec::new(), skipped_robots: 0 };

    // Robots for this origin (missing/unreadable robots = allow all).
    let robots = match fetch(format!("{origin}/robots.txt"), timeout).await {
        Ok(f) if (200..300).contains(&f.status) => Robots::parse(&f.body),
        _ => Robots::default(),
    };

    let mut seen: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    seen.insert(normalize_url(start));
    queue.push_back((start.to_string(), 0usize));

    while let Some((url, depth)) = queue.pop_front() {
        if outcome.pages.len() >= limit {
            break;
        }
        if !robots.allowed(&url) {
            outcome.skipped_robots += 1;
            continue;
        }
        let fetched = match fetch(url.clone(), timeout).await {
            Ok(f) => f,
            Err(e) => {
                outcome.errors.push(serde_json::json!({ "url": url, "error": e.to_string() }));
                continue;
            }
        };
        if !(200..300).contains(&fetched.status) {
            outcome
                .errors
                .push(serde_json::json!({ "url": url, "error": format!("status {}", fetched.status) }));
            continue;
        }
        let is_html = fetched
            .headers
            .get("content-type")
            .map(|ct| ct.contains("html"))
            .unwrap_or(true);
        if !is_html {
            continue;
        }
        let (title, _desc) = page_metadata(&fetched.body);
        let mut md = html_to_markdown(&fetched.body, &fetched.final_url, true);
        let truncated = md.chars().count() > per_page_chars;
        if truncated {
            md = md.chars().take(per_page_chars).collect();
        }
        outcome.pages.push(serde_json::json!({
            "url": fetched.final_url,
            "title": title,
            "markdown": md,
            "truncated": truncated,
        }));
        if depth < max_depth {
            for (link, _text) in extract_links(&fetched.body, &fetched.final_url) {
                if is_asset_url(&link) {
                    continue;
                }
                if origin_of(&link).as_deref() != Some(origin.as_str()) {
                    continue;
                }
                if seen.insert(normalize_url(&link)) {
                    queue.push_back((link, depth + 1));
                }
            }
        }
    }
    outcome
}

pub struct WebCrawl;

#[async_trait]
impl Tool for WebCrawl {
    fn name(&self) -> &str {
        "web_crawl"
    }
    fn description(&self) -> &str {
        "Crawl a website from a seed URL and return its pages as clean Markdown. Same-host \
         only, breadth-first, bounded by `max_depth` (default 2) and `limit` (default 20, \
         max 50 pages); robots.txt is respected and asset files (images, css, pdf...) are \
         skipped. Use to ingest a docs site or a small site section in one call. For a \
         single page use `web_scrape`; to list URLs without content use `web_map`."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("url", "string", "Seed URL to start crawling from"),
                ("max_depth", "integer", "Link depth from the seed (default 2, max 3)"),
                ("limit", "integer", "Max pages to return (default 20, max 50)"),
                ("max_chars_per_page", "integer", "Markdown cap per page (default 6000)"),
                ("timeout", "integer", "Timeout in seconds per page (default 15)"),
            ],
            &["url"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let url = req_str(&args, "url")?;
        let max_depth = opt_u64(&args, "max_depth", 2).clamp(0, 3) as usize;
        let limit = opt_u64(&args, "limit", 20).clamp(1, 50) as usize;
        let per_page = opt_u64(&args, "max_chars_per_page", 6_000).clamp(500, 50_000) as usize;
        let timeout = opt_u64(&args, "timeout", 15).clamp(3, 60);

        let outcome = crawl_site(&url, max_depth, limit, per_page, timeout, |u, t| async move {
            fetch_url("GET", &u, &headers(), None, t).await
        })
        .await;

        Ok(serde_json::json!({
            "url": url,
            "count": outcome.pages.len(),
            "pages": outcome.pages,
            "errors": outcome.errors,
            "skipped_robots": outcome.skipped_robots,
        }))
    }
}

#[cfg(test)]
#[path = "crawl_tests.rs"]
mod tests;
