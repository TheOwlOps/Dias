//! `web_map` + `web_crawl` — Firecrawl-style site discovery and
//! crawling, written natively for Boom.
//!
//! `web_map` discovers a site's URLs from its sitemap(s), the links
//! on its entry page, and a shallow one-level walk over the entry
//! page's same-host links. `web_crawl` BFS-crawls a site from a
//! seed URL (same host, depth/limit bounded, robots.txt respected,
//! sitemap-seeded, rate-paced) and writes every page as clean
//! Markdown into the calling bot's workspace via `web_scrape`'s
//! converter, returning a compact manifest instead of the content.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use regex::Regex;
use serde_json::Value;

use super::http::{fetch_url, Fetched};
use super::scrape::{extract_links, html_to_markdown, page_metadata};
use super::web::normalize_url;
use super::{opt_bool, opt_str, opt_u64, req_str, schema_of, Tool, ToolError};

const BROWSER_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36";

fn headers() -> HashMap<String, String> {
    HashMap::from([("User-Agent".to_string(), BROWSER_UA.to_string())])
}

/// The shared fetcher for map/crawl traffic: a plain GET through
/// the SSRF-guarded `fetch_url` with a browser user-agent.
async fn fetch_with_ua(u: String, t: u64) -> Result<Fetched, ToolError> {
    fetch_url("GET", &u, &headers(), None, t).await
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

/// Fetch sitemap documents (the seed list, one level of index
/// recursion, at most `max_docs` documents total) and return the
/// page URLs they list, unfiltered and in document order — callers
/// apply their own origin/robots policy. Shared by `web_map`
/// discovery and `web_crawl`'s sitemap seeding so both read
/// sitemaps exactly the same way. Unreadable/non-2xx documents are
/// skipped silently: a missing sitemap is normal, not an error.
pub(crate) async fn collect_sitemap_page_urls<F, Fut>(
    fetch: &F,
    seed_sitemaps: Vec<String>,
    timeout: u64,
    max_docs: usize,
) -> Vec<String>
where
    F: Fn(String, u64) -> Fut,
    Fut: Future<Output = Result<Fetched, ToolError>>,
{
    let mut out: Vec<String> = Vec::new();
    let mut queue: VecDeque<String> = seed_sitemaps.into_iter().collect();
    let mut docs = 0usize;
    while let Some(sm) = queue.pop_front() {
        if docs >= max_docs {
            break;
        }
        docs += 1;
        let Ok(f) = fetch(sm, timeout).await else {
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
            out.extend(locs);
        }
    }
    out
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
         robots.txt), the links on the entry page, and a shallow walk over the entry page's \
         same-host links (`walk_pages`, default 5 — set 0 to skip the walk), deduped. \
         Discovery only — no page content is fetched beyond what the walk needs for links. \
         Use to see what a site contains before crawling, or to find a specific page on a \
         site. Optional `search` filters URLs/titles by a substring. Pair with `web_crawl` \
         when you also need the pages' content."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("url", "string", "Site or page URL to map from"),
                ("search", "string", "Optional substring filter for URLs/titles"),
                ("limit", "integer", "Max URLs to return (default 100)"),
                ("walk_pages", "integer", "Entry-page links to also read for their links (default 5, max 20, 0 = no walk)"),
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

        // Robots first: it may list extra sitemaps, and its
        // disallow rules govern the walk fetches below.
        let mut robots = Robots::default();
        let mut sitemap_urls = vec![format!("{origin}/sitemap.xml")];
        if let Ok(f) = fetch_url("GET", &format!("{origin}/robots.txt"), &headers(), None, timeout).await {
            if (200..300).contains(&f.status) {
                robots = Robots::parse(&f.body);
                for sm in &robots.sitemaps {
                    if !sitemap_urls.contains(sm) {
                        sitemap_urls.push(sm.clone());
                    }
                }
            }
        }
        // Sitemaps (shared collector: one level of index recursion,
        // max 5 documents).
        for loc in collect_sitemap_page_urls(&fetch_with_ua, sitemap_urls, timeout, 5).await {
            push(loc, String::new(), &mut found, &mut seen);
        }
        // Entry page links (anchor text doubles as a title hint).
        let mut entry_links: Vec<String> = Vec::new();
        if let Ok(f) = fetch_url("GET", &url, &headers(), None, timeout).await {
            if (200..300).contains(&f.status) {
                for (link, text) in extract_links(&f.body, &f.final_url) {
                    entry_links.push(link.clone());
                    push(link, text, &mut found, &mut seen);
                }
            }
        }
        // Shallow walk: fetch a bounded number of the entry page's
        // same-host links and harvest THEIR links too, so discovery
        // reaches one level past the front page. Walk fetches are
        // real page reads, so robots disallow rules and the asset
        // filter apply to the targets (not to what gets listed).
        let walk_pages = opt_u64(&args, "walk_pages", 5).clamp(0, 20) as usize;
        let mut walked = 0usize;
        for link in &entry_links {
            if walked >= walk_pages {
                break;
            }
            if origin_of(link).as_deref() != Some(origin.as_str())
                || is_asset_url(link)
                || !robots.allowed(link)
            {
                continue;
            }
            walked += 1;
            if let Ok(f) = fetch_url("GET", link, &headers(), None, timeout).await {
                if (200..300).contains(&f.status) {
                    for (l2, text) in extract_links(&f.body, &f.final_url) {
                        push(l2, text, &mut found, &mut seen);
                    }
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

/// Knobs for the crawl core beyond the positional basics.
#[derive(Clone, Copy, Default)]
pub(crate) struct CrawlOptions {
    /// Politeness pause between page fetches (robots/sitemap
    /// fetches are not paced — they are a handful of requests).
    pub delay_ms: u64,
    /// Seed the queue with the site's sitemap URLs at depth 1.
    pub seed_from_sitemap: bool,
}

/// The crawl core, generic over the fetcher so tests can run it
/// against an in-memory site. Default options: no pacing, no
/// sitemap seeding.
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
    crawl_site_with_options(
        start,
        max_depth,
        limit,
        per_page_chars,
        timeout,
        CrawlOptions::default(),
        fetch,
    )
    .await
}

pub(crate) async fn crawl_site_with_options<F, Fut>(
    start: &str,
    max_depth: usize,
    limit: usize,
    per_page_chars: usize,
    timeout: u64,
    opts: CrawlOptions,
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

    // Sitemap seeding: sitemap URLs are the site's own table of
    // contents — pages the BFS might never reach from the seed's
    // links alone. They join at depth 1 (peers of the seed's direct
    // links); robots rules still apply when they are popped.
    if opts.seed_from_sitemap && max_depth >= 1 {
        let mut sitemap_urls = vec![format!("{origin}/sitemap.xml")];
        for sm in &robots.sitemaps {
            if !sitemap_urls.contains(sm) {
                sitemap_urls.push(sm.clone());
            }
        }
        for loc in collect_sitemap_page_urls(&fetch, sitemap_urls, timeout, 5).await {
            if is_asset_url(&loc) {
                continue;
            }
            if origin_of(&loc).as_deref() != Some(origin.as_str()) {
                continue;
            }
            if seen.insert(normalize_url(&loc)) {
                queue.push_back((loc, 1));
            }
        }
    }

    let mut fetched_any = false;
    while let Some((url, depth)) = queue.pop_front() {
        if outcome.pages.len() >= limit {
            break;
        }
        if !robots.allowed(&url) {
            outcome.skipped_robots += 1;
            continue;
        }
        // Rate pacing: one host, one polite queue — never burst.
        if fetched_any && opts.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(opts.delay_ms)).await;
        }
        fetched_any = true;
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
        // A converted page under the shared thin threshold is most
        // likely a JavaScript shell whose real content never made
        // it into the static HTML — flag it so the caller can
        // re-read that URL with web_scrape (which renders).
        let thin = md.chars().count() < 200;
        outcome.pages.push(serde_json::json!({
            "url": fetched.final_url,
            "title": title,
            "markdown": md,
            "truncated": truncated,
            "thin": thin,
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

/// Collapse a string into one filesystem-safe path segment: ASCII
/// alphanumerics and `_` survive, everything else folds into
/// single dashes, and an empty result becomes "index". Output is
/// pure ASCII, so byte-truncation is always on a char boundary.
fn slugify(s: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let out: String = out.trim_matches('-').chars().take(80).collect();
    if out.is_empty() {
        "index".to_string()
    } else {
        out
    }
}

/// The workspace file name for one crawled page, derived from its
/// URL path (`/docs/guide/` → `docs-guide.md`, `/` → `index.md`),
/// deduped within one crawl via `used`.
fn page_file_name(url: &str, used: &mut HashSet<String>) -> String {
    let slug = slugify(path_of(url).trim_matches('/'));
    let mut name = format!("{slug}.md");
    let mut n = 2usize;
    while !used.insert(name.clone()) {
        name = format!("{slug}-{n}.md");
        n += 1;
    }
    name
}

pub struct WebCrawl;

#[async_trait]
impl Tool for WebCrawl {
    fn name(&self) -> &str {
        "web_crawl"
    }
    fn description(&self) -> &str {
        "Crawl a website from a seed URL. Same-host only, breadth-first, bounded by \
         `max_depth` (default 2) and `limit` (default 20, max 50 pages); robots.txt is \
         respected, asset files (images, css, pdf...) are skipped, the site's sitemap \
         seeds the crawl (disable with `sitemap: false`), and requests are paced by \
         `delay_ms` (default 500). Every page is converted to clean Markdown and WRITTEN \
         into your workspace (default folder `crawls/<host>-<time>`, override with \
         `output_dir`) together with an `index.md` — the result is a compact manifest of \
         what was written, so read the files for the content (or pass `inline: true` to \
         also get the Markdown in the result). Pages flagged `thin` likely need \
         JavaScript rendering — re-read those URLs with `web_scrape`. Use to ingest a \
         docs site or a small site section in one call. For a single page use \
         `web_scrape`; to list URLs without content use `web_map`. This is Boom's native \
         crawler: NO API key needed (the keyed alternative is the Firecrawl MCP server)."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("url", "string", "Seed URL to start crawling from"),
                ("max_depth", "integer", "Link depth from the seed (default 2, max 3)"),
                ("limit", "integer", "Max pages to crawl (default 20, max 50)"),
                ("max_chars_per_page", "integer", "Markdown cap per page (default 6000)"),
                ("delay_ms", "integer", "Pause between page fetches in ms (default 500, max 5000)"),
                ("sitemap", "boolean", "Seed the crawl from the site's sitemap (default true)"),
                ("output_dir", "string", "Workspace-relative folder for the page files (default crawls/<host>-<time>)"),
                ("inline", "boolean", "Also return each page's Markdown in the result (default false — files only)"),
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
        let delay_ms = opt_u64(&args, "delay_ms", 500).clamp(0, 5_000);
        let seed_sitemap = opt_bool(&args, "sitemap", true);
        let inline = opt_bool(&args, "inline", false);

        let outcome = crawl_site_with_options(
            &url,
            max_depth,
            limit,
            per_page,
            timeout,
            CrawlOptions { delay_ms, seed_from_sitemap: seed_sitemap },
            fetch_with_ua,
        )
        .await;

        // Write the crawl into the calling bot's workspace (its
        // jail root — never outside it; every path goes through
        // the fs jail's own resolver) and answer with a compact
        // manifest. The Markdown bodies live in the files.
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let host_slug = origin_of(&url)
            .map(|o| slugify(o.split("://").nth(1).unwrap_or("site")))
            .unwrap_or_else(|| "site".to_string());
        let out_dir_arg = opt_str(&args, "output_dir", "").trim().trim_matches('/');
        let out_dir = if out_dir_arg.is_empty() {
            format!("crawls/{host_slug}-{stamp}")
        } else {
            out_dir_arg.to_string()
        };

        let write_file = |rel: &str, content: &str| -> Result<(), ToolError> {
            let target = super::fs::resolve_safe(rel)?;
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(ToolError::Io)?;
            }
            std::fs::write(&target, content).map_err(ToolError::Io)?;
            Ok(())
        };

        let mut used_names: HashSet<String> = HashSet::new();
        let mut manifest: Vec<Value> = Vec::new();
        let mut index_md = String::new();
        index_md.push_str(&format!(
            "# Crawl of {url}\n\n{count} pages · {errors} failures · {robots} robots-skipped · unix {stamp}\n\n## Pages\n\n",
            count = outcome.pages.len(),
            errors = outcome.errors.len(),
            robots = outcome.skipped_robots,
        ));
        let mut thin_count = 0usize;
        for page in &outcome.pages {
            let page_url = page["url"].as_str().unwrap_or_default();
            let title = page["title"].as_str().unwrap_or_default();
            let md = page["markdown"].as_str().unwrap_or_default();
            let chars = md.chars().count();
            let thin = page["thin"].as_bool().unwrap_or(false);
            if thin {
                thin_count += 1;
            }
            let file = page_file_name(page_url, &mut used_names);
            write_file(&format!("{out_dir}/{file}"), md)?;
            let mut entry = serde_json::json!({
                "url": page_url,
                "title": title,
                "file": file,
                "chars": chars,
                "thin": thin,
            });
            if inline {
                entry["markdown"] = Value::String(md.to_string());
                entry["truncated"] = page["truncated"].clone();
            }
            manifest.push(entry);
            let shown_title = if title.is_empty() { page_url } else { title };
            index_md.push_str(&format!(
                "- [{shown_title}]({file}) — {page_url} ({chars} chars){}\n",
                if thin { " — thin: likely needs JavaScript rendering; re-read with web_scrape" } else { "" },
            ));
        }
        if !outcome.errors.is_empty() {
            index_md.push_str("\n## Failures\n\n");
            for e in &outcome.errors {
                index_md.push_str(&format!(
                    "- {} — {}\n",
                    e["url"].as_str().unwrap_or_default(),
                    e["error"].as_str().unwrap_or_default(),
                ));
            }
        }
        write_file(&format!("{out_dir}/index.md"), &index_md)?;
        let index_json = serde_json::json!({
            "seed": url,
            "output_dir": out_dir,
            "pages": manifest,
            "errors": outcome.errors,
            "skipped_robots": outcome.skipped_robots,
        });
        write_file(
            &format!("{out_dir}/index.json"),
            &serde_json::to_string_pretty(&index_json).unwrap_or_default(),
        )?;

        let mut result = serde_json::json!({
            "url": url,
            "output_dir": out_dir,
            "index_file": format!("{out_dir}/index.md"),
            "count": manifest.len(),
            "pages": manifest,
            "errors": outcome.errors,
            "skipped_robots": outcome.skipped_robots,
            "note": "Every page's Markdown is written in the output_dir files (index.md \
                     lists them). Read those files for the content.",
        });
        if thin_count > 0 {
            result["thin_pages"] = Value::Number(thin_count.into());
            result["note"] = Value::String(format!(
                "Every page's Markdown is written in the output_dir files (index.md lists \
                 them). {thin_count} page(s) came back thin — likely JavaScript shells; \
                 re-read those URLs with web_scrape, which renders through the browser."
            ));
        }
        Ok(result)
    }
}

#[cfg(test)]
#[path = "crawl_tests.rs"]
mod tests;
