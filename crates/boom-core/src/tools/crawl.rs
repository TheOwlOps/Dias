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
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use regex::Regex;
use serde::{Deserialize, Serialize};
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
pub(crate) fn origin_of(url: &str) -> Option<String> {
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
         `max_depth` (default 2) and `limit` (default 20); robots.txt is \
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
         crawler: NO API key needed (the keyed alternative is the Firecrawl MCP server). \
         SYNCHRONOUS bounds: 50 pages, depth 3. BACKGROUND mode (`background: true`, or \
         automatic when `limit` > 50 or `max_depth` > 3): up to 500 pages, depth 5, \
         30-minute cap — the call returns a `job_id` immediately; poll it with \
         `web_crawl_status`, read the manifest with `web_crawl_result`, stop it with \
         `web_crawl_cancel`. A background crawl writes its files when it completes \
         (a cancelled/timed-out crawl writes nothing)."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("url", "string", "Seed URL to start crawling from"),
                ("max_depth", "integer", "Link depth from the seed (default 2; max 3 synchronous, 5 in background)"),
                ("limit", "integer", "Max pages to crawl (default 20; max 50 synchronous, 500 in background)"),
                ("background", "boolean", "Run as a background job and return a job_id at once (default false; auto-enabled when limit > 50 or max_depth > 3)"),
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
        let plan = plan_crawl(
            args.get("background").and_then(Value::as_bool),
            opt_u64(&args, "limit", 20),
            opt_u64(&args, "max_depth", 2),
        );
        // The output folder is decided up front (not after the
        // crawl) so a background call can name it immediately; the
        // naming formula is the one the synchronous path has
        // always used.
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
        let params = CrawlParams {
            url: url.clone(),
            max_depth: plan.max_depth,
            limit: plan.limit,
            per_page: opt_u64(&args, "max_chars_per_page", 6_000).clamp(500, 50_000) as usize,
            timeout: opt_u64(&args, "timeout", 15).clamp(3, 60),
            delay_ms: opt_u64(&args, "delay_ms", 500).clamp(0, 5_000),
            seed_sitemap: opt_bool(&args, "sitemap", true),
            inline: opt_bool(&args, "inline", false),
            out_dir: out_dir.clone(),
            stamp,
        };
        if plan.background {
            let job_id = spawn_crawl_job(params);
            return Ok(serde_json::json!({
                "background": true,
                "job_id": job_id,
                "status": "running",
                "url": url,
                "output_dir": out_dir,
                "limit": plan.limit,
                "max_depth": plan.max_depth,
                "note": "The crawl is running in the background (background bounds: up to \
                         500 pages, depth 5, 30-minute cap). Poll web_crawl_status with \
                         this job_id; read the final manifest with web_crawl_result; stop \
                         it with web_crawl_cancel. Files are written into output_dir when \
                         the crawl completes.",
            }));
        }
        run_crawl(&params, None).await
    }
}

/// Synchronous bounds (unchanged from the original tool): a crawl
/// that blocks the turn stays small enough to finish inside it.
const SYNC_MAX_PAGES: usize = 50;
const SYNC_MAX_DEPTH: usize = 3;
/// Background bounds: the Firecrawl-gap fix — an async crawl may
/// roam a whole docs site, still hard-capped.
const BG_MAX_PAGES: usize = 500;
const BG_MAX_DEPTH: usize = 5;

/// How one `web_crawl` call will run, decided from the requested
/// bounds + the explicit `background` flag. Pure so the routing
/// matrix is unit-testable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CrawlPlan {
    pub background: bool,
    pub limit: usize,
    pub max_depth: usize,
}

pub(crate) fn plan_crawl(background: Option<bool>, limit_req: u64, depth_req: u64) -> CrawlPlan {
    let wants_big =
        limit_req > SYNC_MAX_PAGES as u64 || depth_req > SYNC_MAX_DEPTH as u64;
    if background.unwrap_or(wants_big) {
        CrawlPlan {
            background: true,
            limit: (limit_req as usize).clamp(1, BG_MAX_PAGES),
            max_depth: (depth_req as usize).min(BG_MAX_DEPTH),
        }
    } else {
        CrawlPlan {
            background: false,
            limit: (limit_req as usize).clamp(1, SYNC_MAX_PAGES),
            max_depth: (depth_req as usize).min(SYNC_MAX_DEPTH),
        }
    }
}

/// Everything one crawl run needs, decided by the tool entry point
/// before the run starts (synchronously or as a background job).
#[derive(Clone)]
pub(crate) struct CrawlParams {
    pub url: String,
    pub max_depth: usize,
    pub limit: usize,
    pub per_page: usize,
    pub timeout: u64,
    pub delay_ms: u64,
    pub seed_sitemap: bool,
    pub inline: bool,
    pub out_dir: String,
    pub stamp: u64,
}

/// Run one crawl to completion and write its output: the shared
/// body of the synchronous tool path and of background crawl jobs.
/// `progress`, when given, counts page fetches for job reporting.
pub(crate) async fn run_crawl(
    params: &CrawlParams,
    progress: Option<Arc<AtomicUsize>>,
) -> Result<Value, ToolError> {
    let url = &params.url;
    let out_dir = &params.out_dir;
    let inline = params.inline;
    let stamp = params.stamp;
    let fetch = move |u: String, t: u64| {
        let progress = progress.clone();
        async move {
            if let Some(p) = &progress {
                p.fetch_add(1, Ordering::SeqCst);
            }
            fetch_with_ua(u, t).await
        }
    };
    let outcome = crawl_site_with_options(
        url,
        params.max_depth,
        params.limit,
        params.per_page,
        params.timeout,
        CrawlOptions { delay_ms: params.delay_ms, seed_from_sitemap: params.seed_sitemap },
        fetch,
    )
    .await;

    // Write the crawl into the calling bot's workspace (its
    // jail root — never outside it; every path goes through
    // the fs jail's own resolver) and answer with a compact
    // manifest. The Markdown bodies live in the files.
    {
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

// ---------------------------------------------------------------------------
// Background crawl jobs
// ---------------------------------------------------------------------------
//
// The job machinery mirrors the subagent job store
// (`harness::subagent`): a process-wide registry persisted to a
// JSON file under $BOOM_HOME on every mutation (tmp + rename),
// with boot reconciliation — a job found `running` at load belongs
// to a process that died mid-crawl, is marked `interrupted`, and
// is never resumed. Cancellation rides a oneshot per job; progress
// (pages fetched) rides an atomic counter folded into the record
// whenever it is read or finished.

/// Hard wall-clock cap for one background crawl.
const BG_CRAWL_TIMEOUT_SECS: u64 = 30 * 60;
/// Storage bound for finished crawl jobs (running jobs are never
/// pruned), mirroring the subagent store's bound.
const MAX_STORED_FINISHED_CRAWL_JOBS: usize = 200;
/// How many jobs [`list_crawl_jobs`] returns at most.
const MAX_LISTED_CRAWL_JOBS: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CrawlJobStatus {
    Running,
    Done,
    Failed,
    /// The process died while the crawl was running. Terminal:
    /// never resumed.
    Interrupted,
    Cancelled,
}

impl CrawlJobStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            CrawlJobStatus::Running => "running",
            CrawlJobStatus::Done => "done",
            CrawlJobStatus::Failed => "failed",
            CrawlJobStatus::Interrupted => "interrupted",
            CrawlJobStatus::Cancelled => "cancelled",
        }
    }

    pub fn is_terminal(&self) -> bool {
        !matches!(self, CrawlJobStatus::Running)
    }

    /// Unknown persisted values map to `Failed` — terminal, so a
    /// foreign record can never resurrect as a fake `running`.
    fn from_record_str(s: &str) -> Self {
        match s {
            "running" => CrawlJobStatus::Running,
            "done" => CrawlJobStatus::Done,
            "interrupted" => CrawlJobStatus::Interrupted,
            "cancelled" => CrawlJobStatus::Cancelled,
            _ => CrawlJobStatus::Failed,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CrawlJob {
    pub id: String,
    pub status: CrawlJobStatus,
    pub seed_url: String,
    pub output_dir: String,
    pub started_at: i64,
    pub updated_at: i64,
    pub finished_at: Option<i64>,
    pub pages_fetched: usize,
    /// The crawl result manifest JSON (same shape the synchronous
    /// tool returns), on Done.
    pub result: Option<String>,
    pub error: Option<String>,
}

impl CrawlJob {
    pub fn status_json(&self) -> Value {
        let mut obj = serde_json::json!({
            "job_id": self.id,
            "kind": "web_crawl",
            "status": self.status.as_str(),
            "url": self.seed_url,
            "output_dir": self.output_dir,
            "pages_fetched": self.pages_fetched,
            "started_at": self.started_at,
            "updated_at": self.updated_at,
        });
        if let Some(finished) = self.finished_at {
            obj["finished_at"] = serde_json::json!(finished);
        }
        obj
    }
}

/// The `error` recorded on a crawl job found still `running` at
/// boot: the run died with the old process and will not resume.
const CRAWL_INTERRUPTED_NOTE: &str = "interrupted: the server restarted while this crawl was \
    still running. Background crawls are NOT resumed after a restart, so no result will \
    ever arrive for this job. Re-run the crawl if it is still needed.";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CrawlJobRecord {
    id: String,
    seed_url: String,
    output_dir: String,
    status: String,
    created_at: i64,
    updated_at: i64,
    #[serde(default)]
    finished_at: Option<i64>,
    #[serde(default)]
    pages_fetched: usize,
    #[serde(default)]
    result: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

impl From<&CrawlJob> for CrawlJobRecord {
    fn from(job: &CrawlJob) -> Self {
        Self {
            id: job.id.clone(),
            seed_url: job.seed_url.clone(),
            output_dir: job.output_dir.clone(),
            status: job.status.as_str().to_string(),
            created_at: job.started_at,
            updated_at: job.updated_at,
            finished_at: job.finished_at,
            pages_fetched: job.pages_fetched,
            result: job.result.clone(),
            error: job.error.clone(),
        }
    }
}

impl From<CrawlJobRecord> for CrawlJob {
    fn from(rec: CrawlJobRecord) -> Self {
        Self {
            id: rec.id,
            status: CrawlJobStatus::from_record_str(&rec.status),
            seed_url: rec.seed_url,
            output_dir: rec.output_dir,
            started_at: rec.created_at,
            updated_at: rec.updated_at,
            finished_at: rec.finished_at,
            pages_fetched: rec.pages_fetched,
            result: rec.result,
            error: rec.error,
        }
    }
}

fn crawl_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn new_crawl_job_id() -> String {
    let rand: String = uuid::Uuid::new_v4()
        .to_string()
        .chars()
        .take(8)
        .collect();
    format!("crawljob_{rand}")
}

fn prune_finished_crawl_jobs(jobs: &mut Vec<CrawlJob>) {
    loop {
        let finished = jobs.iter().filter(|j| j.status.is_terminal()).count();
        if finished <= MAX_STORED_FINISHED_CRAWL_JOBS {
            return;
        }
        match jobs.iter().position(|j| j.status.is_terminal()) {
            Some(pos) => {
                jobs.remove(pos);
            }
            None => return,
        }
    }
}

/// The crawl job store. A plain struct (not just free functions
/// over a static) so tests can exercise it in isolation, exactly
/// like the subagent store it mirrors.
pub(crate) struct CrawlJobStore {
    jobs: Mutex<Vec<CrawlJob>>,
    path: Option<PathBuf>,
    progress: Mutex<HashMap<String, Arc<AtomicUsize>>>,
    cancels: Mutex<HashMap<String, tokio::sync::oneshot::Sender<()>>>,
}

impl CrawlJobStore {
    pub(crate) fn new() -> Self {
        Self {
            jobs: Mutex::new(Vec::new()),
            path: None,
            progress: Mutex::new(HashMap::new()),
            cancels: Mutex::new(HashMap::new()),
        }
    }

    /// Load from `path` (missing/corrupt → empty store), marking
    /// stranded `running` records `interrupted` and persisting
    /// that verdict — the boot reconciliation.
    fn load_from(path: PathBuf) -> Self {
        let jobs: Vec<CrawlJob> = match std::fs::read_to_string(&path) {
            Ok(body) => match serde_json::from_str::<Vec<CrawlJobRecord>>(&body) {
                Ok(records) => records.into_iter().map(CrawlJob::from).collect(),
                Err(e) => {
                    eprintln!(
                        "[crawl-jobs] ignoring corrupt job store at {}: {e}",
                        path.display()
                    );
                    Vec::new()
                }
            },
            Err(_) => Vec::new(),
        };
        let now = crawl_now_secs();
        let mut jobs = jobs;
        let len_before = jobs.len();
        prune_finished_crawl_jobs(&mut jobs);
        let pruned = jobs.len() != len_before;
        let mut marked = false;
        for job in jobs.iter_mut() {
            if job.status == CrawlJobStatus::Running {
                job.status = CrawlJobStatus::Interrupted;
                job.finished_at = Some(now);
                job.updated_at = now;
                job.error = Some(CRAWL_INTERRUPTED_NOTE.to_string());
                marked = true;
            }
        }
        let store = Self {
            jobs: Mutex::new(jobs),
            path: Some(path),
            progress: Mutex::new(HashMap::new()),
            cancels: Mutex::new(HashMap::new()),
        };
        if marked || pruned {
            let guard = store.lock();
            store.persist_locked(&guard);
        }
        store
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<CrawlJob>> {
        self.jobs.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn persist_locked(&self, jobs: &[CrawlJob]) {
        let Some(path) = &self.path else {
            return;
        };
        let records: Vec<CrawlJobRecord> = jobs.iter().map(CrawlJobRecord::from).collect();
        let body = match serde_json::to_string_pretty(&records) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("[crawl-jobs] cannot encode job store: {e}");
                return;
            }
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("json.tmp");
        if let Err(e) = std::fs::write(&tmp, &body) {
            eprintln!("[crawl-jobs] cannot write {}: {e}", tmp.display());
            return;
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            eprintln!("[crawl-jobs] cannot replace {}: {e}", path.display());
        }
    }

    /// Register a fresh Running job; returns its id, the progress
    /// counter the crawl increments, and the cancel receiver.
    pub(crate) fn insert(
        &self,
        seed_url: &str,
        output_dir: &str,
    ) -> (String, Arc<AtomicUsize>, tokio::sync::oneshot::Receiver<()>) {
        let id = new_crawl_job_id();
        let now = crawl_now_secs();
        let counter = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.progress
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id.clone(), counter.clone());
        self.cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id.clone(), tx);
        let mut jobs = self.lock();
        jobs.push(CrawlJob {
            id: id.clone(),
            status: CrawlJobStatus::Running,
            seed_url: seed_url.to_string(),
            output_dir: output_dir.to_string(),
            started_at: now,
            updated_at: now,
            finished_at: None,
            pages_fetched: 0,
            result: None,
            error: None,
        });
        prune_finished_crawl_jobs(&mut jobs);
        self.persist_locked(&jobs);
        (id, counter, rx)
    }

    /// Move a job to a terminal state, folding the live progress
    /// counter into the record. Unknown ids are ignored.
    pub(crate) fn finish(
        &self,
        id: &str,
        status: CrawlJobStatus,
        result: Option<String>,
        error: Option<String>,
    ) {
        let fetched = self
            .progress
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id)
            .map(|c| c.load(Ordering::SeqCst));
        self.cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
        let mut jobs = self.lock();
        let mut changed = false;
        if let Some(job) = jobs.iter_mut().find(|j| j.id == id) {
            if job.status == CrawlJobStatus::Running {
                job.status = status;
                let now = crawl_now_secs();
                job.finished_at = Some(now);
                job.updated_at = now;
                if let Some(n) = fetched {
                    job.pages_fetched = n;
                }
                job.result = result;
                job.error = error;
                changed = true;
            }
        }
        if changed {
            prune_finished_crawl_jobs(&mut jobs);
            self.persist_locked(&jobs);
        }
    }

    /// Snapshot of one job, with the live progress counter folded
    /// in while it runs.
    pub(crate) fn get(&self, id: &str) -> Option<CrawlJob> {
        let mut job = self.lock().iter().find(|j| j.id == id).cloned()?;
        if job.status == CrawlJobStatus::Running {
            if let Some(counter) = self
                .progress
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(id)
            {
                job.pages_fetched = counter.load(Ordering::SeqCst);
            }
        }
        Some(job)
    }

    /// Signal a running job to stop. Returns false for unknown or
    /// already-terminal jobs.
    pub(crate) fn cancel(&self, id: &str) -> bool {
        let running = self
            .lock()
            .iter()
            .find(|j| j.id == id)
            .map(|j| j.status == CrawlJobStatus::Running)
            .unwrap_or(false);
        if !running {
            return false;
        }
        match self
            .cancels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id)
        {
            Some(tx) => tx.send(()).is_ok(),
            None => false,
        }
    }
}

static CRAWL_JOB_STORE: OnceLock<CrawlJobStore> = OnceLock::new();

fn crawl_jobs_path() -> PathBuf {
    crate::server::state::boom_home_dir().join("crawl-jobs.json")
}

fn crawl_job_store() -> &'static CrawlJobStore {
    CRAWL_JOB_STORE.get_or_init(|| CrawlJobStore::load_from(crawl_jobs_path()))
}

/// Load the crawl job store at server startup so boot
/// reconciliation happens then, not at the first poll (the
/// subagent store's `warm_global_store` pattern).
pub fn warm_crawl_job_store() {
    let _ = crawl_job_store();
}

pub(crate) fn crawl_job_snapshot(id: &str) -> Option<CrawlJob> {
    crawl_job_store().get(id)
}

pub(crate) fn list_crawl_jobs() -> Vec<CrawlJob> {
    crawl_job_store()
        .lock()
        .iter()
        .rev()
        .take(MAX_LISTED_CRAWL_JOBS)
        .cloned()
        .collect()
}

/// Spawn one background crawl job and return its id. The crawl
/// runs in a detached task pinned to the CALLING context's fs jail
/// root (captured now): a spawned task does not inherit the turn's
/// task-locals, and the crawl must write into the calling bot's
/// workspace — never into whatever root is ambient later.
fn spawn_crawl_job(params: CrawlParams) -> String {
    let store = crawl_job_store();
    let (id, counter, cancel_rx) = store.insert(&params.url, &params.out_dir);
    let root = super::fs::active_root();
    let job_id = id.clone();
    tokio::spawn(async move {
        let work = super::fs::with_fs_jail(root, run_crawl(&params, Some(counter)));
        let outcome = tokio::select! {
            r = tokio::time::timeout(
                Duration::from_secs(BG_CRAWL_TIMEOUT_SECS),
                work,
            ) => Some(r),
            _ = cancel_rx => None,
        };
        let store = crawl_job_store();
        match outcome {
            Some(Ok(Ok(result))) => store.finish(
                &job_id,
                CrawlJobStatus::Done,
                Some(result.to_string()),
                None,
            ),
            Some(Ok(Err(e))) => store.finish(
                &job_id,
                CrawlJobStatus::Failed,
                None,
                Some(e.to_string()),
            ),
            Some(Err(_elapsed)) => store.finish(
                &job_id,
                CrawlJobStatus::Failed,
                None,
                Some(format!(
                    "crawl exceeded the {}-minute background cap and was stopped; \
                     no output files were written (a crawl writes its files when it \
                     completes)",
                    BG_CRAWL_TIMEOUT_SECS / 60
                )),
            ),
            None => store.finish(
                &job_id,
                CrawlJobStatus::Cancelled,
                None,
                Some(
                    "cancelled by request; no output files were written (a crawl \
                     writes its files when it completes)"
                        .to_string(),
                ),
            ),
        }
    });
    id
}

fn crawl_job_or_err(id: &str) -> Result<CrawlJob, ToolError> {
    crawl_job_snapshot(id).ok_or_else(|| {
        ToolError::NotFound(format!(
            "no crawl job '{id}' — ids come from web_crawl with background=true \
             (or a crawl that auto-backgrounded past the synchronous bounds)"
        ))
    })
}

/// Note attached to polls of a still-running crawl job (the
/// subagent poll tools' discipline, in crawl terms).
const RUNNING_CRAWL_POLL_NOTE: &str = "still running — poll again after doing other work; \
    do not poll in a tight loop";

/// `web_crawl_status`: cheap progress check for one background crawl.
pub struct WebCrawlStatus;

#[async_trait]
impl Tool for WebCrawlStatus {
    fn name(&self) -> &str {
        "web_crawl_status"
    }
    fn description(&self) -> &str {
        "Check one background crawl job (started by web_crawl in background mode): \
         status — running, done, failed, cancelled or interrupted (server restarted \
         mid-crawl; never resumed) — plus pages fetched so far and timestamps. \
         Each poll costs a turn step: poll once, do other work, then poll again. \
         Use web_crawl_result for the final manifest."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[("job_id", "string", "The job_id returned by web_crawl in background mode")],
            &["job_id"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let id = req_str(&args, "job_id")?;
        let job = crawl_job_or_err(&id)?;
        let mut out = job.status_json();
        if job.status == CrawlJobStatus::Running {
            out["note"] = serde_json::json!(RUNNING_CRAWL_POLL_NOTE);
        }
        if let Some(error) = &job.error {
            out["error"] = serde_json::json!(error);
        }
        Ok(out)
    }
}

/// `web_crawl_result`: the final manifest of a background crawl.
pub struct WebCrawlResult;

#[async_trait]
impl Tool for WebCrawlResult {
    fn name(&self) -> &str {
        "web_crawl_result"
    }
    fn description(&self) -> &str {
        "Fetch the outcome of a background crawl job: {status: \"running\"} while it \
         is still working; {status: \"interrupted\"} (reason in `error`) when the \
         server restarted mid-crawl — such jobs are never resumed. Once done, the \
         same manifest the synchronous web_crawl returns, under `result` (page \
         files live in the job's output_dir; read them for content). \
         Unknown ids are an error."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[("job_id", "string", "The job_id returned by web_crawl in background mode")],
            &["job_id"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let id = req_str(&args, "job_id")?;
        let job = crawl_job_or_err(&id)?;
        let mut out = job.status_json();
        if job.status == CrawlJobStatus::Running {
            out["note"] = serde_json::json!(RUNNING_CRAWL_POLL_NOTE);
        }
        if let Some(result) = &job.result {
            out["result"] = serde_json::from_str(result).unwrap_or(Value::Null);
        }
        if let Some(error) = &job.error {
            out["error"] = serde_json::json!(error);
        }
        Ok(out)
    }
}

/// `web_crawl_cancel`: stop one running background crawl.
pub struct WebCrawlCancel;

#[async_trait]
impl Tool for WebCrawlCancel {
    fn name(&self) -> &str {
        "web_crawl_cancel"
    }
    fn description(&self) -> &str {
        "Abandon one RUNNING background crawl job mid-flight: the crawl halts at \
         its current page and the job settles as cancelled (no output files are \
         written — a crawl writes its files only on a normal finish). Halting a \
         job that already ended changes nothing and simply reports its final \
         status; unknown ids are an error."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[("job_id", "string", "The job_id returned by web_crawl in background mode")],
            &["job_id"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let id = req_str(&args, "job_id")?;
        let job = crawl_job_or_err(&id)?;
        if job.status.is_terminal() {
            return Ok(serde_json::json!({
                "job_id": id,
                "status": job.status.as_str(),
                "cancelled": false,
                "note": "job already finished — nothing to cancel; fetch its outcome with web_crawl_result",
            }));
        }
        if crawl_job_store().cancel(&id) {
            Ok(serde_json::json!({
                "job_id": id,
                "status": "running",
                "cancelled": true,
                "note": "cancellation signalled: the crawl stops and its job settles as \
                         cancelled. Poll web_crawl_status for the terminal state.",
            }))
        } else {
            Ok(serde_json::json!({
                "job_id": id,
                "status": job.status.as_str(),
                "cancelled": false,
                "note": "the job finished before the cancellation landed; fetch its outcome with web_crawl_result",
            }))
        }
    }
}

#[cfg(test)]
#[path = "crawl_tests.rs"]
mod tests;
