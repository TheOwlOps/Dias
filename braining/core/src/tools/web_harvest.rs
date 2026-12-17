//! `web_harvest` — Dias's unified native web harvesting, search-and-scrape,
//! multi-page structured extraction, site mapping, crawling, and change-tracking
//! engine. Zero external API keys required.
//!
//! Actions:
//! - `scrape`: single or batch URL scraping into clean Markdown / HTML / text /
//!   links / images / rich metadata (OpenGraph, Twitter Cards, canonical, lang,
//!   JSON-LD) / structured JSON / full-page screenshot / per-bot change tracking.
//!   Supports `include_tags`, `exclude_tags`, `only_main_content`, pre-scrape
//!   browser `actions` (`wait`, `scroll`, `click`, `click_at`, `type`, `key`),
//!   and real rendered DOM capture via the browser sidecar's `page_html` RPC.
//! - `extract`: multi-URL and wildcard (`https://site.com/docs/*`) extraction:
//!   discovers pages via sitemap + entry links, ranks candidates by relevance to
//!   `prompt` / schema fields, scrapes concurrently, and runs one validated
//!   structured model call with source attribution.
//! - `search`: web search via Dias's keyless multi-engine search + concurrent
//!   scraping of the top hits in a single tool call.
//! - `map`: fast site URL discovery (robots.txt + sitemaps + entry links) with
//!   optional `search` keyword ranking and subdomain control.
//! - `crawl`: bounded synchronous BFS site crawl respecting `robots.txt`,
//!   `include_paths` / `exclude_paths`, saving clean Markdown files with
//!   frontmatter inside the bot's sandboxed workspace.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine as _;
use futures_util::{stream, StreamExt};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::browser::{current_bot_id, render_in_browser_with_actions};
use super::crawl::{collect_sitemap_page_urls, origin_of, Robots};
use super::extract::{
    extract_json, parse_model_json, provider_caller, ExtractionCaller, MAX_EXTRACTION_INPUT_CHARS,
};
use super::fs::resolve_safe;
use super::http::{fetch_url, Fetched};
use super::scrape::{
    extract_links, html_to_markdown_filtered, page_metadata, resolve_url,
};
use super::web::{
    extract_text, fetch_looks_walled, normalize_url, query_is_news, region_for, search_all,
    snapshot_looks_challenged, unescape_entities,
};
use super::{opt_bool, opt_str, opt_u64, ssrf_check_url, Tool, ToolError};
use crate::server::state::dias_home_dir;

const MAX_BATCH_URLS: usize = 10;
const MAX_EXTRACT_PAGES: usize = 15;
const MAX_SEARCH_HITS: usize = 10;
const MAX_MAP_URLS: usize = 500;
const MAX_CRAWL_PAGES: usize = 50;
const MAX_CRAWL_DEPTH: usize = 4;
const MAX_CONCURRENT_FETCHES: usize = 4;
const DEFAULT_MAX_CHARS: usize = 30_000;
const MAX_TRACKED_URLS_PER_BOT: usize = 200;
const MAX_STORED_LINES_PER_URL: usize = 400;

static CHANGE_STATE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn sha256_hex(text: &str) -> String {
    let mut h = Sha256::new();
    h.update(text.as_bytes());
    format!("{:x}", h.finalize())
}

// ---------------------------------------------------------------------------
// Rich metadata + image extraction
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct RichMetadata {
    pub title: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canonical: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub og: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub twitter: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub json_ld: Vec<Value>,
}

pub(crate) fn extract_rich_metadata(html: &str, base_url: &str) -> RichMetadata {
    let (title, description) = page_metadata(html);
    let mut meta = RichMetadata {
        title,
        description,
        ..Default::default()
    };

    static LANG_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?is)<html\b[^>]*\blang\s*=\s*["']([^"']+)["']"#).unwrap());
    if let Some(c) = LANG_RE.captures(html) {
        let lang = c[1].trim();
        if !lang.is_empty() {
            meta.language = Some(lang.to_string());
        }
    }

    static LINK_TAG_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<link\b[^>]*>").unwrap());
    static ATTR_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap()
    });
    for m in LINK_TAG_RE.find_iter(html) {
        let tag = m.as_str();
        let mut rel = None;
        let mut href = None;
        for c in ATTR_RE.captures_iter(tag) {
            let k = c[1].to_lowercase();
            let v = c.get(2).or_else(|| c.get(3)).map(|x| x.as_str()).unwrap_or("");
            if k == "rel" {
                rel = Some(v.to_lowercase());
            } else if k == "href" {
                href = Some(v.to_string());
            }
        }
        if rel.as_deref().map(|r| r.split_whitespace().any(|t| t == "canonical")).unwrap_or(false) {
            if let Some(h) = href {
                if let Some(abs) = resolve_url(base_url, &unescape_entities(&h)) {
                    meta.canonical = Some(abs);
                    break;
                }
            }
        }
    }

    static META_TAG_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<meta\b[^>]*>").unwrap());
    for m in META_TAG_RE.find_iter(html) {
        let tag = m.as_str();
        let mut key = None;
        let mut content = None;
        for c in ATTR_RE.captures_iter(tag) {
            let k = c[1].to_lowercase();
            let v = c.get(2).or_else(|| c.get(3)).map(|x| x.as_str()).unwrap_or("");
            if k == "property" || k == "name" {
                key = Some(v.trim().to_lowercase());
            } else if k == "content" {
                content = Some(unescape_entities(v).trim().to_string());
            }
        }
        if let (Some(k), Some(val)) = (key, content) {
            if val.is_empty() {
                continue;
            }
            if let Some(og_k) = k.strip_prefix("og:") {
                meta.og.entry(og_k.to_string()).or_insert(val);
            } else if let Some(tw_k) = k.strip_prefix("twitter:") {
                meta.twitter.entry(tw_k.to_string()).or_insert(val);
            } else if k == "description" && meta.description.is_empty() {
                meta.description = val;
            }
        }
    }
    if meta.title.is_empty() {
        if let Some(og_t) = meta.og.get("title") {
            meta.title = og_t.clone();
        }
    }
    if meta.description.is_empty() {
        if let Some(og_d) = meta.og.get("description") {
            meta.description = og_d.clone();
        }
    }

    static JSONLD_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<script\b[^>]*type\s*=\s*["']application/ld\+json["'][^>]*>(.*?)</script>"#)
            .unwrap()
    });
    for c in JSONLD_RE.captures_iter(html).take(8) {
        let raw = c[1].trim();
        if raw.is_empty() || raw.len() > 64_000 {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(raw) {
            meta.json_ld.push(v);
        }
    }
    meta
}

/// Extract deduplicated resolved image URLs + alt text from HTML.
pub(crate) fn extract_images(html: &str, base_url: &str, cap: usize) -> Vec<Value> {
    static IMG_TAG_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<img\b[^>]*>").unwrap());
    static ATTR_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap()
    });
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for m in IMG_TAG_RE.find_iter(html) {
        if out.len() >= cap {
            break;
        }
        let mut src = None;
        let mut alt = String::new();
        for c in ATTR_RE.captures_iter(m.as_str()) {
            let k = c[1].to_lowercase();
            let v = c.get(2).or_else(|| c.get(3)).map(|x| x.as_str()).unwrap_or("");
            if k == "src" || (k == "data-src" && src.is_none()) {
                let s = v.trim();
                if !s.is_empty() && !s.starts_with("data:") {
                    src = Some(s.to_string());
                }
            } else if k == "alt" {
                alt = unescape_entities(v).trim().to_string();
            }
        }
        if let Some(raw_src) = src {
            if let Some(abs) = resolve_url(base_url, &unescape_entities(&raw_src)) {
                if seen.insert(abs.clone()) {
                    out.push(json!({ "url": abs, "alt": alt }));
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Per-bot durable change tracking
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TrackedSnapshot {
    hash: String,
    scraped_at: i64,
    lines: Vec<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ChangeStore {
    entries: HashMap<String, TrackedSnapshot>,
}

fn change_store_path(home: &Path, bot_id: &str) -> PathBuf {
    let safe_bot: String = bot_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let safe_bot = if safe_bot.is_empty() {
        "default".to_string()
    } else {
        safe_bot
    };
    home.join("bots").join(safe_bot).join("web_harvest_state.json")
}

fn normalize_lines(markdown: &str) -> Vec<String> {
    markdown
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .take(MAX_STORED_LINES_PER_URL)
        .map(|l| l.chars().take(300).collect())
        .collect()
}

pub(crate) fn record_change_tracking_at(
    home: &Path,
    bot_id: &str,
    url: &str,
    markdown: &str,
) -> Value {
    let key = normalize_url(url);
    let current_hash = sha256_hex(markdown);
    let current_lines = normalize_lines(markdown);
    let now = now_epoch();

    let _guard = CHANGE_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = change_store_path(home, bot_id);
    let mut store: ChangeStore = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    let prev = store.entries.get(&key).cloned();
    let report = match prev {
        None => json!({
            "status": "new",
            "current_hash": current_hash,
            "scraped_at": now,
        }),
        Some(old) if old.hash == current_hash => json!({
            "status": "same",
            "previous_scraped_at": old.scraped_at,
            "current_hash": current_hash,
            "scraped_at": now,
        }),
        Some(old) => {
            let old_set: HashSet<&str> = old.lines.iter().map(String::as_str).collect();
            let new_set: HashSet<&str> = current_lines.iter().map(String::as_str).collect();
            let added: Vec<&str> = current_lines
                .iter()
                .map(String::as_str)
                .filter(|l| !old_set.contains(l))
                .collect();
            let removed: Vec<&str> = old
                .lines
                .iter()
                .map(String::as_str)
                .filter(|l| !new_set.contains(l))
                .collect();
            let mut excerpt = String::new();
            for l in removed.iter().take(12) {
                excerpt.push_str("- ");
                excerpt.push_str(l);
                excerpt.push('\n');
            }
            for l in added.iter().take(12) {
                excerpt.push_str("+ ");
                excerpt.push_str(l);
                excerpt.push('\n');
            }
            json!({
                "status": "changed",
                "previous_scraped_at": old.scraped_at,
                "previous_hash": old.hash,
                "current_hash": current_hash,
                "added_lines": added.len(),
                "removed_lines": removed.len(),
                "diff_excerpt": excerpt.trim_end(),
                "scraped_at": now,
            })
        }
    };

    store.entries.insert(
        key,
        TrackedSnapshot {
            hash: current_hash,
            scraped_at: now,
            lines: current_lines,
        },
    );
    if store.entries.len() > MAX_TRACKED_URLS_PER_BOT {
        let mut by_age: Vec<(String, i64)> = store
            .entries
            .iter()
            .map(|(k, v)| (k.clone(), v.scraped_at))
            .collect();
        by_age.sort_by_key(|(_, ts)| *ts);
        let drop_n = store.entries.len() - MAX_TRACKED_URLS_PER_BOT;
        for (k, _) in by_age.into_iter().take(drop_n) {
            store.entries.remove(&k);
        }
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(body) = serde_json::to_string_pretty(&store) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, body).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
    report
}

// ---------------------------------------------------------------------------
// Core page shaping & scraping
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct ScrapeOpts {
    pub formats: Vec<String>,
    pub only_main: bool,
    pub include_tags: Vec<String>,
    pub exclude_tags: Vec<String>,
    pub render: String, // "auto" | "always" | "never"
    pub actions: Vec<Value>,
    pub max_chars: usize,
    pub timeout: u64,
    pub prompt: Option<String>,
    pub json_schema: Option<Value>,
    pub track_home: Option<PathBuf>,
    pub bot_id: String,
}

fn looks_like_js_shell(html: &str, text_len: usize) -> bool {
    let len = html.len();
    if len < 400 || text_len >= 180 {
        return false;
    }
    let lower = html.to_lowercase();
    lower.contains("__next_data__")
        || lower.contains("id=\"root\"")
        || lower.contains("id=\"app\"")
        || lower.contains("enable javascript")
        || lower.contains("noscript")
        || (len > 4_000 && text_len < 120)
}

fn save_screenshot_jpeg(home: &Path, bot_id: &str, b64: &str) -> Result<String, ToolError> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| ToolError::Other(format!("screenshot base64 decode: {e}")))?;
    let safe_bot: String = bot_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let dir = home
        .join("bots")
        .join(if safe_bot.is_empty() { "default" } else { &safe_bot })
        .join("screenshots");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("harvest_{}_{}.jpg", now_epoch(), std::process::id()));
    std::fs::write(&path, bytes)?;
    Ok(path.display().to_string())
}

fn build_page_payload(
    html: &str,
    final_url: &str,
    status: u16,
    via: &str,
    rendered: bool,
    opts: &ScrapeOpts,
) -> Value {
    let want = |f: &str| opts.formats.iter().any(|x| x == f);
    let md_full = html_to_markdown_filtered(
        html,
        final_url,
        opts.only_main,
        &opts.include_tags,
        &opts.exclude_tags,
    );
    let meta = extract_rich_metadata(html, final_url);
    let truncated = md_full.chars().count() > opts.max_chars;
    let md_capped: String = md_full.chars().take(opts.max_chars).collect();

    let mut out = json!({
        "url": final_url,
        "status": status,
        "via": via,
        "rendered": rendered,
        "truncated": truncated,
    });
    if want("markdown") {
        out["markdown"] = Value::String(md_capped);
    }
    if want("text") {
        let (_, plain) = extract_text(html);
        out["text"] = Value::String(plain.chars().take(opts.max_chars).collect());
    }
    if want("html") {
        out["html"] = Value::String(html.chars().take(opts.max_chars).collect());
    }
    if want("links") {
        let links: Vec<Value> = extract_links(html, final_url)
            .into_iter()
            .take(100)
            .map(|(href, text)| json!({ "text": text, "url": href }))
            .collect();
        out["links"] = Value::Array(links);
    }
    if want("images") {
        out["images"] = Value::Array(extract_images(html, final_url, 50));
    }
    if want("metadata") {
        out["metadata"] = serde_json::to_value(&meta).unwrap_or(Value::Null);
    } else {
        out["title"] = Value::String(meta.title);
    }
    if want("change_tracking") {
        let home = opts.track_home.clone().unwrap_or_else(dias_home_dir);
        out["change_tracking"] = record_change_tracking_at(&home, &opts.bot_id, final_url, &md_full);
    }
    out
}

/// Prompt-guided JSON extraction (when `prompt` is given without a strict
/// JSON Schema, or combined with a JSON Schema). Uses 1 repair retry on parse error.
pub(crate) async fn extract_structured(
    source_label: &str,
    content: &str,
    prompt: Option<&str>,
    schema: Option<&Value>,
    caller: &dyn ExtractionCaller,
) -> Result<(Value, String, bool, bool), ToolError> {
    if let Some(schema_val) = schema {
        let framed = if let Some(p) = prompt.filter(|s| !s.trim().is_empty()) {
            format!("Extraction instructions:\n{}\n\n{}", p.trim(), content)
        } else {
            content.to_string()
        };
        let outcome = extract_json(source_label, &framed, schema_val, caller).await?;
        return Ok((outcome.data, outcome.model, true, outcome.input_truncated));
    }

    let prompt_text = prompt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ToolError::InvalidArgs(
                "structured extraction requires `json_schema` and/or `prompt`".into(),
            )
        })?;
    let input_truncated = content.chars().count() > MAX_EXTRACTION_INPUT_CHARS;
    let body: String = content.chars().take(MAX_EXTRACTION_INPUT_CHARS).collect();
    let sys = "You extract structured data from web content.\n\
               Answer with ONLY a valid JSON object or array — no markdown fences, no prose.\n\
               Extract only facts present in the content; never invent values.";
    let user = format!(
        "Target: {source_label}\n\nExtraction prompt:\n{prompt_text}\n\nContent:\n{body}\n\nReturn JSON only."
    );
    let first = caller.complete(sys, &user).await?;
    match parse_model_json(&first) {
        Ok(val) => Ok((val, caller.model_label(), false, input_truncated)),
        Err(err) => {
            let repair = format!(
                "{user}\n\nYour previous reply was not valid JSON ({err}):\n{first}\n\nReturn valid JSON only."
            );
            let second = caller.complete(sys, &repair).await?;
            let val = parse_model_json(&second).map_err(|e2| {
                ToolError::Other(format!(
                    "web_harvest extraction failed: invalid JSON after repair retry ({e2})"
                ))
            })?;
            Ok((val, caller.model_label(), false, input_truncated))
        }
    }
}

/// Core single-URL scrape accepting a pluggable HTTP fetcher (for SSRF-safe
/// production use and local-HTTP integration tests).
pub(crate) async fn scrape_one_with_fetcher<F, Fut>(
    url: &str,
    opts: &ScrapeOpts,
    fetch: &F,
    allow_browser: bool,
    caller: Option<&dyn ExtractionCaller>,
) -> Result<Value, ToolError>
where
    F: Fn(String, u64) -> Fut,
    Fut: Future<Output = Result<Fetched, ToolError>>,
{
    let want_shot = opts.formats.iter().any(|f| f == "screenshot");
    let force_browser = opts.render == "always" || !opts.actions.is_empty() || want_shot;

    let mut page_json = if force_browser && allow_browser {
        scrape_via_browser_dom(url, opts, want_shot).await?
    } else {
        match fetch(url.to_string(), opts.timeout).await {
            Ok(f) => {
                let (_, plain) = extract_text(&f.body);
                let walled = fetch_looks_walled(f.status, &f.body, plain.len());
                let js_shell = looks_like_js_shell(&f.body, plain.len());
                if opts.render != "never" && allow_browser && (walled || js_shell) {
                    match scrape_via_browser_dom(url, opts, want_shot).await {
                        Ok(rendered) => rendered,
                        Err(_) => build_page_payload(&f.body, &f.final_url, f.status, "http", false, opts),
                    }
                } else {
                    build_page_payload(&f.body, &f.final_url, f.status, "http", false, opts)
                }
            }
            Err(e) if opts.render != "never" && allow_browser => {
                scrape_via_browser_dom(url, opts, want_shot)
                    .await
                    .map_err(|_| e)?
            }
            Err(e) => return Err(e),
        }
    };

    let want_json = opts.formats.iter().any(|f| f == "json")
        || opts.json_schema.is_some()
        || opts.prompt.is_some();
    if want_json {
        let md_for_extract = page_json["markdown"]
            .as_str()
            .or_else(|| page_json["text"].as_str())
            .unwrap_or("")
            .to_string();
        let final_url = page_json["url"].as_str().unwrap_or(url);
        let owned_caller;
        let active_caller: &dyn ExtractionCaller = match caller {
            Some(c) => c,
            None => {
                owned_caller = provider_caller()?;
                &owned_caller
            }
        };
        let (data, model, schema_validated, input_truncated) = extract_structured(
            final_url,
            &md_for_extract,
            opts.prompt.as_deref(),
            opts.json_schema.as_ref(),
            active_caller,
        )
        .await?;
        page_json["json"] = data;
        page_json["extraction"] = json!({
            "model": model,
            "schema_validated": schema_validated,
            "input_truncated": input_truncated,
        });
    }
    Ok(page_json)
}

async fn scrape_via_browser_dom(
    url: &str,
    opts: &ScrapeOpts,
    want_shot: bool,
) -> Result<Value, ToolError> {
    let rendered = render_in_browser_with_actions(url, &opts.actions, want_shot).await?;
    let html = rendered["html"].as_str().unwrap_or_default();
    let title = rendered["title"].as_str().unwrap_or_default();
    let text = rendered["text"].as_str().unwrap_or_default();
    let final_url = rendered["url"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(url);
    if snapshot_looks_challenged(title, text) {
        return Ok(json!({
            "url": final_url,
            "status": 200,
            "via": "browser",
            "rendered": true,
            "challenge": true,
            "title": title,
            "text": text.chars().take(opts.max_chars).collect::<String>(),
            "note": "Bot's real browser hit a human check (CAPTCHA/challenge). Ask the owner to clear it in the live browser view; do not present challenge text as page content.",
        }));
    }
    let mut out = build_page_payload(html, final_url, 200, "browser", true, opts);
    out["actions_run"] = rendered["actions_run"].clone();
    if want_shot {
        if let Some(b64) = rendered["screenshot"]["image_base64"].as_str() {
            let home = opts.track_home.clone().unwrap_or_else(dias_home_dir);
            if let Ok(path) = save_screenshot_jpeg(&home, &opts.bot_id, b64) {
                out["screenshot"] = json!({
                    "path": path,
                    "format": "jpeg",
                    "width": rendered["screenshot"]["width"],
                    "height": rendered["screenshot"]["height"],
                });
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Map, wildcard expansion, prompt-keyword ranking, and multi-page extract
// ---------------------------------------------------------------------------

fn host_of(url: &str) -> Option<String> {
    let origin = origin_of(url)?;
    let after = origin.split("://").nth(1)?;
    Some(after.split(':').next().unwrap_or(after).to_lowercase())
}

fn matches_domain_policy(candidate: &str, base_origin: &str, include_subdomains: bool) -> bool {
    if origin_of(candidate).as_deref() == Some(base_origin) {
        return true;
    }
    if !include_subdomains {
        return false;
    }
    let (Some(cand_host), Some(base_host)) = (host_of(candidate), host_of(base_origin)) else {
        return false;
    };
    let root = base_host.strip_prefix("www.").unwrap_or(&base_host);
    cand_host == root || cand_host.ends_with(&format!(".{root}"))
}

fn path_of_url(url: &str) -> String {
    let after = url.find("://").map(|i| &url[i + 3..]).unwrap_or(url);
    match after.find('/') {
        Some(i) => after[i..].split(['?', '#']).next().unwrap_or("/").to_string(),
        None => "/".to_string(),
    }
}

fn tokenize_keywords(text: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "from", "that", "this", "into", "about", "what", "list",
        "all", "get", "extract", "find", "page", "pages", "site", "url", "urls", "json", "data",
    ];
    let mut out = Vec::new();
    for raw in text.split(|c: char| !c.is_alphanumeric()) {
        let w = raw.to_lowercase();
        if w.len() >= 3 && !STOP.contains(&w.as_str()) && !out.contains(&w) {
            out.push(w);
        }
    }
    out
}

pub(crate) fn rank_urls_by_keywords(urls: Vec<String>, query: &str) -> Vec<String> {
    let kws = tokenize_keywords(query);
    if kws.is_empty() {
        return urls;
    }
    let mut scored: Vec<(usize, usize, String)> = urls
        .into_iter()
        .enumerate()
        .map(|(idx, u)| {
            let lower = u.to_lowercase();
            let hits = kws.iter().filter(|k| lower.contains(k.as_str())).count();
            (hits, idx, u)
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, u)| u).collect()
}

pub(crate) async fn map_site_with_fetcher<F, Fut>(
    start_url: &str,
    search_query: Option<&str>,
    include_subdomains: bool,
    limit: usize,
    timeout: u64,
    fetch: &F,
) -> Result<Value, ToolError>
where
    F: Fn(String, u64) -> Fut,
    Fut: Future<Output = Result<Fetched, ToolError>>,
{
    let origin = origin_of(start_url)
        .ok_or_else(|| ToolError::InvalidArgs(format!("invalid URL: {start_url}")))?;
    let robots_url = format!("{origin}/robots.txt");
    let robots = match fetch(robots_url, timeout).await {
        Ok(f) if (200..300).contains(&f.status) => Robots::parse(&f.body),
        _ => Robots::default(),
    };
    let mut seed_sitemaps = vec![format!("{origin}/sitemap.xml")];
    // Collect any explicit Sitemap: directives from robots.txt via fresh parse if present.
    if let Ok(f) = fetch(format!("{origin}/robots.txt"), timeout).await {
        if (200..300).contains(&f.status) {
            for line in f.body.lines() {
                let l = line.trim();
                if l.len() > 8 && l[..8].eq_ignore_ascii_case("sitemap:") {
                    let sm = l[8..].trim();
                    if !sm.is_empty() && !seed_sitemaps.iter().any(|x| x == sm) {
                        seed_sitemaps.push(sm.to_string());
                    }
                }
            }
        }
    }

    let mut seen = HashSet::new();
    let mut collected = Vec::new();
    let mut push_candidate = |candidate: String| {
        let norm = normalize_url(&candidate);
        if matches_domain_policy(&candidate, &origin, include_subdomains)
            && robots.allowed(&candidate)
            && seen.insert(norm)
        {
            collected.push(candidate);
        }
    };

    push_candidate(start_url.to_string());
    let sitemap_urls = collect_sitemap_page_urls(fetch, seed_sitemaps, timeout, 8).await;
    for u in sitemap_urls {
        push_candidate(u);
    }
    if let Ok(entry) = fetch(start_url.to_string(), timeout).await {
        if (200..300).contains(&entry.status) {
            for (href, _) in extract_links(&entry.body, &entry.final_url) {
                push_candidate(href);
            }
        }
    }

    let total_found = collected.len();
    let ranked = match search_query.filter(|s| !s.trim().is_empty()) {
        Some(q) => rank_urls_by_keywords(collected, q),
        None => collected,
    };
    let links: Vec<String> = ranked.into_iter().take(limit.clamp(1, MAX_MAP_URLS)).collect();
    Ok(json!({
        "action": "map",
        "origin": origin,
        "total_found": total_found,
        "returned": links.len(),
        "links": links,
    }))
}

fn wildcard_prefix(pattern: &str) -> Option<String> {
    let star = pattern.find('*')?;
    Some(pattern[..star].to_string())
}

fn schema_keywords(schema: Option<&Value>) -> String {
    let mut out = Vec::new();
    if let Some(props) = schema.and_then(|s| s.get("properties")).and_then(|v| v.as_object()) {
        for k in props.keys() {
            out.push(k.clone());
        }
    }
    out.join(" ")
}

/// Multi-URL + wildcard structured extraction (Firecrawl `/extract` equivalent).
pub(crate) async fn extract_multi_with_fetcher<F, Fut>(
    raw_urls: &[String],
    prompt: Option<&str>,
    schema: Option<&Value>,
    limit: usize,
    timeout: u64,
    fetch: &F,
    caller: &dyn ExtractionCaller,
) -> Result<Value, ToolError>
where
    F: Fn(String, u64) -> Fut,
    Fut: Future<Output = Result<Fetched, ToolError>>,
{
    let cap = limit.clamp(1, MAX_EXTRACT_PAGES);
    let rank_hint = format!(
        "{} {}",
        prompt.unwrap_or(""),
        schema_keywords(schema)
    );
    let mut expanded: Vec<String> = Vec::new();
    let mut seen = HashSet::new();

    for raw in raw_urls {
        if let Some(prefix) = wildcard_prefix(raw) {
            let origin_seed = origin_of(&prefix).unwrap_or_else(|| prefix.clone());
            let mut seeds = vec![origin_seed.clone()];
            if prefix.ends_with('/') && prefix != format!("{origin_seed}/") && prefix != origin_seed {
                seeds.push(prefix.clone());
            }
            for seed in seeds {
                if let Ok(mapped) =
                    map_site_with_fetcher(&seed, Some(&rank_hint), false, cap * 4, timeout, fetch)
                        .await
                {
                    if let Some(arr) = mapped["links"].as_array() {
                        for item in arr {
                            if let Some(u) = item.as_str() {
                                if u.starts_with(&prefix) && seen.insert(normalize_url(u)) {
                                    expanded.push(u.to_string());
                                }
                            }
                        }
                    }
                }
            }
        } else if seen.insert(normalize_url(raw)) {
            expanded.push(raw.clone());
        }
    }

    let ranked = rank_urls_by_keywords(expanded, &rank_hint);
    let targets: Vec<String> = ranked.into_iter().take(cap).collect();
    if targets.is_empty() {
        return Err(ToolError::Other(
            "web_harvest extract found no matching URLs to read".into(),
        ));
    }

    let per_page_cap = (MAX_EXTRACTION_INPUT_CHARS / targets.len().max(1)).clamp(3_000, 15_000);
    let fetched_pages: Vec<(String, Result<Fetched, ToolError>)> = stream::iter(targets)
        .map(|u| async move {
            let res = fetch(u.clone(), timeout).await;
            (u, res)
        })
        .buffer_unordered(MAX_CONCURRENT_FETCHES)
        .collect()
        .await;

    let mut combined = String::new();
    let mut sources = Vec::new();
    let mut failed = Vec::new();
    for (u, res) in fetched_pages {
        match res {
            Ok(f) if (200..400).contains(&f.status) => {
                let md = html_to_markdown_filtered(&f.body, &f.final_url, true, &[], &[]);
                if md.trim().is_empty() {
                    failed.push(json!({ "url": u, "error": "empty extracted content" }));
                    continue;
                }
                let snippet: String = md.chars().take(per_page_cap).collect();
                combined.push_str(&format!("\n\n--- SOURCE: {} ---\n{}\n", f.final_url, snippet));
                sources.push(f.final_url);
            }
            Ok(f) => failed.push(json!({ "url": u, "error": format!("HTTP {}", f.status) })),
            Err(e) => failed.push(json!({ "url": u, "error": e.to_string() })),
        }
    }
    if sources.is_empty() {
        return Err(ToolError::Other(format!(
            "web_harvest extract could not read any target page ({} failed)",
            failed.len()
        )));
    }

    let label = if sources.len() == 1 {
        sources[0].clone()
    } else {
        format!("{} ({} pages)", sources[0], sources.len())
    };
    let (data, model, schema_validated, input_truncated) =
        extract_structured(&label, &combined, prompt, schema, caller).await?;

    Ok(json!({
        "action": "extract",
        "data": data,
        "sources": sources,
        "pages_read": sources.len(),
        "failed": failed,
        "model": model,
        "schema_validated": schema_validated,
        "input_truncated": input_truncated,
    }))
}

// ---------------------------------------------------------------------------
// Bounded synchronous BFS crawl saving Markdown into bot workspace
// ---------------------------------------------------------------------------

fn path_allowed_by_filters(path: &str, include: &[String], exclude: &[String]) -> bool {
    if !exclude.is_empty() && exclude.iter().any(|p| path.starts_with(p.as_str())) {
        return false;
    }
    if include.is_empty() {
        return true;
    }
    include.iter().any(|p| path.starts_with(p.as_str()))
}

fn slug_for_url(url: &str, idx: usize) -> String {
    let path = path_of_url(url);
    let trimmed = path.trim_matches('/');
    let raw = if trimmed.is_empty() { "index" } else { trimmed };
    let slug: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(64)
        .collect();
    format!("{:03}_{}.md", idx + 1, slug.trim_matches('_'))
}

pub(crate) async fn crawl_site_with_fetcher<F, Fut>(
    start_url: &str,
    max_depth: usize,
    limit: usize,
    include_paths: &[String],
    exclude_paths: &[String],
    only_main: bool,
    save_dir: &Path,
    timeout: u64,
    fetch: &F,
) -> Result<Value, ToolError>
where
    F: Fn(String, u64) -> Fut,
    Fut: Future<Output = Result<Fetched, ToolError>>,
{
    let origin = origin_of(start_url)
        .ok_or_else(|| ToolError::InvalidArgs(format!("invalid URL: {start_url}")))?;
    let robots = match fetch(format!("{origin}/robots.txt"), timeout).await {
        Ok(f) if (200..300).contains(&f.status) => Robots::parse(&f.body),
        _ => Robots::default(),
    };
    std::fs::create_dir_all(save_dir)?;

    let max_depth = max_depth.min(MAX_CRAWL_DEPTH);
    let limit = limit.clamp(1, MAX_CRAWL_PAGES);

    let mut visited = HashSet::new();
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    visited.insert(normalize_url(start_url));
    queue.push_back((start_url.to_string(), 0));

    let mut pages = Vec::new();
    let mut failed = Vec::new();

    while !queue.is_empty() && pages.len() < limit {
        let mut batch = Vec::new();
        while batch.len() < MAX_CONCURRENT_FETCHES
            && pages.len() + batch.len() < limit
        {
            let Some(item) = queue.pop_front() else { break };
            batch.push(item);
        }
        let results: Vec<(String, usize, Result<Fetched, ToolError>)> = stream::iter(batch)
            .map(|(u, depth)| async move {
                let res = fetch(u.clone(), timeout).await;
                (u, depth, res)
            })
            .buffer_unordered(MAX_CONCURRENT_FETCHES)
            .collect()
            .await;

        for (u, depth, res) in results {
            match res {
                Ok(f) if (200..400).contains(&f.status) => {
                    let meta = extract_rich_metadata(&f.body, &f.final_url);
                    let md = html_to_markdown_filtered(&f.body, &f.final_url, only_main, &[], &[]);
                    let filename = slug_for_url(&f.final_url, pages.len());
                    let file_path = save_dir.join(&filename);
                    let doc = format!(
                        "---\nurl: {}\ntitle: {}\nscraped_at: {}\n---\n\n{}\n",
                        f.final_url,
                        meta.title.replace('\n', " "),
                        now_epoch(),
                        md
                    );
                    std::fs::write(&file_path, &doc)?;
                    pages.push(json!({
                        "url": f.final_url,
                        "title": meta.title,
                        "depth": depth,
                        "file": file_path.display().to_string(),
                        "chars": md.chars().count(),
                    }));

                    if depth < max_depth {
                        for (href, _) in extract_links(&f.body, &f.final_url) {
                            if origin_of(&href).as_deref() != Some(origin.as_str()) {
                                continue;
                            }
                            if !robots.allowed(&href) {
                                continue;
                            }
                            let path = path_of_url(&href);
                            if !path_allowed_by_filters(&path, include_paths, exclude_paths) {
                                continue;
                            }
                            if visited.insert(normalize_url(&href)) {
                                queue.push_back((href, depth + 1));
                            }
                        }
                    }
                }
                Ok(f) => failed.push(json!({ "url": u, "error": format!("HTTP {}", f.status) })),
                Err(e) => failed.push(json!({ "url": u, "error": e.to_string() })),
            }
        }
    }

    Ok(json!({
        "action": "crawl",
        "origin": origin,
        "crawled": pages.len(),
        "failed": failed.len(),
        "save_dir": save_dir.display().to_string(),
        "pages": pages,
        "errors": failed,
    }))
}

// ---------------------------------------------------------------------------
// Argument parsing & Tool trait implementation
// ---------------------------------------------------------------------------

fn parse_string_list(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn prod_fetch(url: String, timeout: u64) -> impl Future<Output = Result<Fetched, ToolError>> {
    async move { fetch_url("GET", &url, &HashMap::new(), None, timeout).await }
}

pub struct WebHarvest;

#[async_trait]
impl Tool for WebHarvest {
    fn name(&self) -> &str {
        "web_harvest"
    }

    fn description(&self) -> &str {
        "Dias's unified native web intelligence tool (zero external API keys). Supports five \
         actions via `action`: \
         (1) `scrape` (default): scrape one `url` or batch `urls` (max 10) into clean `markdown`, \
         `html`, `text`, `links`, `images`, rich `metadata` (OpenGraph, Twitter, canonical, lang, \
         JSON-LD), `json` (schema-validated or prompt-guided), full-page `screenshot`, and per-bot \
         `change_tracking` (`new`/`same`/`changed` with line diff). Supports `include_tags`, \
         `exclude_tags`, `only_main_content`, `render` (`auto`|`always`|`never`), and pre-scrape \
         browser `actions` (`wait`, `scroll`, `click`, `click_at`, `type`, `key`) capturing full \
         rendered DOM HTML. \
         (2) `extract`: multi-URL and wildcard (`https://site.com/docs/*`) extraction — expands \
         wildcards via sitemap/links, ranks pages against `prompt`/schema, scrapes concurrently, \
         and returns one source-attributed structured JSON answer. \
         (3) `search`: keyless web search for `query` + concurrent scrape of the top hits in one call. \
         (4) `map`: fast site URL discovery (sitemaps + entry links) with `search` keyword ranking. \
         (5) `crawl`: bounded BFS site crawl respecting `robots.txt` and `include_paths`/`exclude_paths`, \
         saving Markdown files with frontmatter into the bot's workspace."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["scrape", "extract", "search", "map", "crawl"],
                    "description": "Operation to run (default 'scrape')."
                },
                "url": {
                    "type": "string",
                    "description": "Target URL (for scrape, extract, map, crawl; extract supports wildcards like 'https://site.com/docs/*')."
                },
                "urls": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "List of URLs (batch scrape max 10; multi-page extract supports wildcards)."
                },
                "query": {
                    "type": "string",
                    "description": "Search query (for action='search')."
                },
                "search": {
                    "type": "string",
                    "description": "Optional keyword filter/ranker for action='map'."
                },
                "formats": {
                    "type": "array",
                    "items": {
                        "type": "string",
                        "enum": ["markdown", "html", "text", "links", "images", "metadata", "json", "screenshot", "change_tracking"]
                    },
                    "description": "Output formats (default ['markdown', 'metadata'])."
                },
                "only_main_content": {
                    "type": "boolean",
                    "description": "Strip site chrome and keep primary content (default true)."
                },
                "include_tags": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Only convert matching elements (tag, .class, #id, tag.class)."
                },
                "exclude_tags": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Drop matching elements before conversion (tag, .class, #id, tag.class)."
                },
                "render": {
                    "type": "string",
                    "enum": ["auto", "always", "never"],
                    "description": "Browser JS rendering mode (default 'auto': escalates on bot walls, JS shells, actions, or screenshot)."
                },
                "actions": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "type": { "type": "string", "enum": ["wait", "scroll", "click", "click_at", "type", "key"] },
                            "milliseconds": { "type": "integer" },
                            "direction": { "type": "string" },
                            "amount": { "type": "integer" },
                            "ref": { "type": "string" },
                            "x": { "type": "integer" },
                            "y": { "type": "integer" },
                            "text": { "type": "string" },
                            "submit": { "type": "boolean" },
                            "key": { "type": "string" }
                        }
                    },
                    "description": "Optional pre-scrape browser actions before capturing rendered DOM."
                },
                "prompt": {
                    "type": "string",
                    "description": "Natural-language extraction instruction (for action='extract' or scrape with json)."
                },
                "json_schema": {
                    "type": "object",
                    "description": "JSON Schema to validate extracted structured JSON against."
                },
                "limit": {
                    "type": "integer",
                    "description": "Max pages/hits/links (extract default 5 max 15; search default 5 max 10; map default 100 max 500; crawl default 15 max 50)."
                },
                "max_depth": {
                    "type": "integer",
                    "description": "Crawl depth (default 2, max 4)."
                },
                "include_paths": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Path prefixes to include during crawl (e.g. ['/docs/'])."
                },
                "exclude_paths": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Path prefixes to skip during crawl (e.g. ['/blog/'])."
                },
                "include_subdomains": {
                    "type": "boolean",
                    "description": "Allow subdomains in action='map' (default false)."
                },
                "save_dir": {
                    "type": "string",
                    "description": "Relative workspace directory for crawled Markdown files (default 'web_harvest/<host>')."
                },
                "region": {
                    "type": "string",
                    "description": "Optional 2-letter region code for action='search' (e.g. 'vn', 'us')."
                },
                "max_chars": {
                    "type": "integer",
                    "description": "Per-page character cap (default 30000; search default 12000)."
                },
                "timeout": {
                    "type": "integer",
                    "description": "Per-request timeout in seconds (default 20, max 60)."
                }
            },
            "required": [],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let action = opt_str(&args, "action", "scrape").trim().to_lowercase();
        let timeout = opt_u64(&args, "timeout", 20).clamp(5, 60);
        let only_main = opt_bool(&args, "only_main_content", true);
        let include_tags = parse_string_list(&args, "include_tags");
        let exclude_tags = parse_string_list(&args, "exclude_tags");
        let render = opt_str(&args, "render", "auto").trim().to_lowercase();
        let actions = args
            .get("actions")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut formats = parse_string_list(&args, "formats");
        if formats.is_empty() {
            formats = vec!["markdown".to_string(), "metadata".to_string()];
        }
        let prompt = args
            .get("prompt")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let json_schema = args.get("json_schema").filter(|v| v.is_object()).cloned();
        let bot_id = current_bot_id();

        match action.as_str() {
            "scrape" => {
                let mut urls = parse_string_list(&args, "urls");
                let single = opt_str(&args, "url", "").trim().to_string();
                if !single.is_empty() && urls.is_empty() {
                    urls.push(single);
                }
                if urls.is_empty() {
                    return Err(ToolError::InvalidArgs(
                        "web_harvest scrape requires `url` or `urls`".into(),
                    ));
                }
                if urls.len() > MAX_BATCH_URLS {
                    return Err(ToolError::InvalidArgs(format!(
                        "too many URLs ({}); max is {MAX_BATCH_URLS}",
                        urls.len()
                    )));
                }
                for u in &urls {
                    ssrf_check_url(u).await?;
                }
                let opts = ScrapeOpts {
                    formats,
                    only_main,
                    include_tags,
                    exclude_tags,
                    render,
                    actions,
                    max_chars: opt_u64(&args, "max_chars", DEFAULT_MAX_CHARS as u64)
                        .clamp(500, 120_000) as usize,
                    timeout,
                    prompt,
                    json_schema,
                    track_home: None,
                    bot_id,
                };
                if urls.len() == 1 {
                    scrape_one_with_fetcher(&urls[0], &opts, &prod_fetch, true, None).await
                } else {
                    let results: Vec<Value> = stream::iter(urls)
                        .map(|u| {
                            let opts = opts.clone();
                            async move {
                                match scrape_one_with_fetcher(&u, &opts, &prod_fetch, true, None)
                                    .await
                                {
                                    Ok(v) => v,
                                    Err(e) => json!({ "url": u, "error": e.to_string() }),
                                }
                            }
                        })
                        .buffer_unordered(MAX_CONCURRENT_FETCHES)
                        .collect()
                        .await;
                    Ok(json!({
                        "action": "scrape",
                        "count": results.len(),
                        "results": results,
                    }))
                }
            }
            "extract" => {
                let mut urls = parse_string_list(&args, "urls");
                let single = opt_str(&args, "url", "").trim().to_string();
                if !single.is_empty() && urls.is_empty() {
                    urls.push(single);
                }
                if urls.is_empty() {
                    return Err(ToolError::InvalidArgs(
                        "web_harvest extract requires `url` or `urls`".into(),
                    ));
                }
                for u in &urls {
                    let check_target = wildcard_prefix(u).unwrap_or_else(|| u.clone());
                    let seed = origin_of(&check_target).unwrap_or(check_target);
                    ssrf_check_url(&seed).await?;
                }
                let limit = opt_u64(&args, "limit", 5) as usize;
                let caller = provider_caller()?;
                extract_multi_with_fetcher(
                    &urls,
                    prompt.as_deref(),
                    json_schema.as_ref(),
                    limit,
                    timeout,
                    &prod_fetch,
                    &caller,
                )
                .await
            }
            "search" => {
                let query = opt_str(&args, "query", "").trim().to_string();
                if query.is_empty() {
                    return Err(ToolError::InvalidArgs(
                        "web_harvest search requires `query`".into(),
                    ));
                }
                let limit = opt_u64(&args, "limit", 5).clamp(1, MAX_SEARCH_HITS as u64) as usize;
                let region_code = opt_str(&args, "region", "");
                let region = region_for(region_code);
                let want_news = query_is_news(&query);
                let (hits, channels_ok, channels_err, _) =
                    search_all(&query, limit, timeout, &region, want_news).await;
                let top: Vec<_> = hits.into_iter().take(limit).collect();
                let opts = ScrapeOpts {
                    formats,
                    only_main,
                    include_tags,
                    exclude_tags,
                    render: if render == "always" {
                        "always".to_string()
                    } else {
                        "never".to_string()
                    },
                    actions: Vec::new(),
                    max_chars: opt_u64(&args, "max_chars", 12_000).clamp(500, 60_000) as usize,
                    timeout,
                    prompt: None,
                    json_schema: None,
                    track_home: None,
                    bot_id,
                };
                let scraped: Vec<Value> = stream::iter(top)
                    .map(|hit| {
                        let opts = opts.clone();
                        async move {
                            let allow_browser = opts.render == "always";
                            match scrape_one_with_fetcher(
                                &hit.url,
                                &opts,
                                &prod_fetch,
                                allow_browser,
                                None,
                            )
                            .await
                            {
                                Ok(mut page) => {
                                    page["search_title"] = Value::String(hit.title);
                                    page["snippet"] = Value::String(hit.snippet);
                                    page["search_source"] = Value::String(hit.source);
                                    page
                                }
                                Err(e) => json!({
                                    "url": hit.url,
                                    "search_title": hit.title,
                                    "snippet": hit.snippet,
                                    "search_source": hit.source,
                                    "scrape_error": e.to_string(),
                                }),
                            }
                        }
                    })
                    .buffer_unordered(MAX_CONCURRENT_FETCHES)
                    .collect()
                    .await;
                let ok_count = scraped
                    .iter()
                    .filter(|r| r.get("scrape_error").is_none())
                    .count();
                Ok(json!({
                    "action": "search",
                    "query": query,
                    "channels_ok": channels_ok,
                    "channels_failed": channels_err,
                    "scraped": ok_count,
                    "total_hits": scraped.len(),
                    "results": scraped,
                }))
            }
            "map" => {
                let url = opt_str(&args, "url", "").trim().to_string();
                if url.is_empty() {
                    return Err(ToolError::InvalidArgs(
                        "web_harvest map requires `url`".into(),
                    ));
                }
                ssrf_check_url(&url).await?;
                let search_q = args
                    .get("search")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let include_subdomains = opt_bool(&args, "include_subdomains", false);
                let limit = opt_u64(&args, "limit", 100) as usize;
                map_site_with_fetcher(
                    &url,
                    search_q,
                    include_subdomains,
                    limit,
                    timeout,
                    &prod_fetch,
                )
                .await
            }
            "crawl" => {
                let url = opt_str(&args, "url", "").trim().to_string();
                if url.is_empty() {
                    return Err(ToolError::InvalidArgs(
                        "web_harvest crawl requires `url`".into(),
                    ));
                }
                ssrf_check_url(&url).await?;
                let host = host_of(&url).unwrap_or_else(|| "site".to_string());
                let default_dir = format!("web_harvest/{host}");
                let rel_dir = opt_str(&args, "save_dir", &default_dir);
                let save_dir = resolve_safe(rel_dir)?;
                let max_depth = opt_u64(&args, "max_depth", 2) as usize;
                let limit = opt_u64(&args, "limit", 15) as usize;
                let include_paths = parse_string_list(&args, "include_paths");
                let exclude_paths = parse_string_list(&args, "exclude_paths");
                crawl_site_with_fetcher(
                    &url,
                    max_depth,
                    limit,
                    &include_paths,
                    &exclude_paths,
                    only_main,
                    &save_dir,
                    timeout,
                    &prod_fetch,
                )
                .await
            }
            other => Err(ToolError::InvalidArgs(format!(
                "unknown web_harvest action '{other}' (use scrape, extract, search, map, crawl)"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    struct MockCaller {
        replies: Mutex<VecDeque<String>>,
    }

    impl MockCaller {
        fn new(replies: Vec<&str>) -> Self {
            Self {
                replies: Mutex::new(replies.into_iter().map(String::from).collect()),
            }
        }
    }

    #[async_trait]
    impl ExtractionCaller for MockCaller {
        async fn complete(&self, _system: &str, _user: &str) -> Result<String, ToolError> {
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| ToolError::Other("mock exhausted".into()))
        }
        fn model_label(&self) -> String {
            "mock/test-model".to_string()
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dias-harvest-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Tiny real local HTTP/1.1 test server so tests hit genuine TCP sockets
    /// and HTTP parsing without depending on external internet availability.
    async fn spawn_fixture_server(routes: HashMap<String, (u16, String, String)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let routes = std::sync::Arc::new(routes);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let routes = routes.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let (status, ctype, body) = routes.get(path).cloned().unwrap_or_else(|| {
                        (404, "text/plain".to_string(), "Not Found".to_string())
                    });
                    let resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        format!("http://{}", addr)
    }

    async fn local_fetch(url: String, _timeout: u64) -> Result<Fetched, ToolError> {
        let client = reqwest::Client::new();
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| ToolError::Other(e.to_string()))?;
        let status = resp.status().as_u16();
        let final_url = resp.url().to_string();
        let mut headers = HashMap::new();
        if let Some(ct) = resp.headers().get("content-type").and_then(|v| v.to_str().ok()) {
            headers.insert("content-type".to_string(), ct.to_string());
        }
        let body = resp.text().await.map_err(|e| ToolError::Other(e.to_string()))?;
        Ok(Fetched {
            status,
            final_url,
            headers,
            body,
            truncated: false,
        })
    }

    #[test]
    fn rich_metadata_and_images_extract_og_canonical_jsonld() {
        let html = r#"
        <html lang="vi">
          <head>
            <title>Dias Docs</title>
            <link rel="canonical" href="/docs/intro">
            <meta property="og:title" content="OG Dias">
            <meta property="og:description" content="Open source AI roster">
            <meta name="twitter:card" content="summary_large_image">
            <script type="application/ld+json">{"@type":"SoftwareApplication","name":"Dias","price":"0"}</script>
          </head>
          <body>
            <img src="/assets/hero.png" alt="Hero Banner">
            <img src="data:image/png;base64,AAA" alt="Inline ignored">
          </body>
        </html>"#;
        let meta = extract_rich_metadata(html, "https://dias.local/docs");
        assert_eq!(meta.title, "Dias Docs");
        assert_eq!(meta.language.as_deref(), Some("vi"));
        assert_eq!(meta.canonical.as_deref(), Some("https://dias.local/docs/intro"));
        assert_eq!(meta.og.get("description").map(String::as_str), Some("Open source AI roster"));
        assert_eq!(meta.twitter.get("card").map(String::as_str), Some("summary_large_image"));
        assert_eq!(meta.json_ld.len(), 1);
        assert_eq!(meta.json_ld[0]["name"], "Dias");

        let imgs = extract_images(html, "https://dias.local/docs", 10);
        assert_eq!(imgs.len(), 1);
        assert_eq!(imgs[0]["url"], "https://dias.local/assets/hero.png");
        assert_eq!(imgs[0]["alt"], "Hero Banner");
    }

    #[test]
    fn tag_filters_include_and_exclude_selectors() {
        let html = r#"
        <html><body>
          <div class="banner">Ad Banner</div>
          <article class="post">
            <h1>Release 2.0</h1>
            <p>Core engine upgraded.</p>
            <div class="ads">Buy now</div>
          </article>
        </body></html>"#;
        let md = html_to_markdown_filtered(
            html,
            "https://example.com",
            false,
            &["article.post".to_string()],
            &[".ads".to_string()],
        );
        assert!(md.contains("Release 2.0"), "md={md}");
        assert!(md.contains("Core engine upgraded."), "md={md}");
        assert!(!md.contains("Ad Banner"), "md={md}");
        assert!(!md.contains("Buy now"), "md={md}");
    }

    #[test]
    fn change_tracking_transitions_new_same_changed() {
        let home = temp_dir("ct");
        let r1 = record_change_tracking_at(&home, "bot_1", "https://example.com/pricing", "Pro: $20/mo\nTeam: $50/mo");
        assert_eq!(r1["status"], "new");
        let r2 = record_change_tracking_at(&home, "bot_1", "https://example.com/pricing", "Pro: $20/mo\nTeam: $50/mo");
        assert_eq!(r2["status"], "same");
        let r3 = record_change_tracking_at(&home, "bot_1", "https://example.com/pricing", "Pro: $29/mo\nTeam: $50/mo");
        assert_eq!(r3["status"], "changed");
        assert_eq!(r3["added_lines"], 1);
        assert_eq!(r3["removed_lines"], 1);
        let diff = r3["diff_excerpt"].as_str().unwrap_or("");
        assert!(diff.contains("- Pro: $20/mo") && diff.contains("+ Pro: $29/mo"), "diff={diff}");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn live_local_http_scrape_map_crawl_and_wildcard_extract() {
        let mut routes = HashMap::new();
        routes.insert(
            "/robots.txt".to_string(),
            (
                200,
                "text/plain".to_string(),
                "User-agent: *\nDisallow: /private/\n".to_string(),
            ),
        );
        routes.insert(
            "/".to_string(),
            (
                200,
                "text/html".to_string(),
                r#"<html lang="en"><head><title>Acme Home</title></head><body>
                   <main><h1>Acme</h1>
                   <a href="/docs/pricing">Pricing</a>
                   <a href="/docs/api">API Guide</a>
                   <a href="/private/secret">Secret</a>
                   </main></body></html>"#
                    .to_string(),
            ),
        );
        routes.insert(
            "/docs/pricing".to_string(),
            (
                200,
                "text/html".to_string(),
                r#"<html><head><title>Pricing</title><meta property="og:title" content="Acme Pricing"></head>
                   <body><main><h1>Pricing</h1><p>Starter $10/month, Pro $49/month.</p></main></body></html>"#
                    .to_string(),
            ),
        );
        routes.insert(
            "/docs/api".to_string(),
            (
                200,
                "text/html".to_string(),
                r#"<html><head><title>API</title></head>
                   <body><main><h1>API</h1><p>Rate limit: 1000 req/min.</p></main></body></html>"#
                    .to_string(),
            ),
        );
        routes.insert(
            "/private/secret".to_string(),
            (200, "text/html".to_string(), "<main>Secret</main>".to_string()),
        );

        let base = spawn_fixture_server(routes).await;

        // 1. Map respects robots.txt and ranks by search query
        let mapped = map_site_with_fetcher(&base, Some("pricing"), false, 20, 5, &local_fetch)
            .await
            .unwrap();
        let links: Vec<&str> = mapped["links"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(links.iter().any(|u| u.ends_with("/docs/pricing")), "links={links:?}");
        assert!(!links.iter().any(|u| u.contains("/private/")), "robots.txt violated: {links:?}");
        assert!(links[0].ends_with("/docs/pricing"), "pricing should rank first: {links:?}");

        // 2. Scrape with metadata + change_tracking
        let home = temp_dir("live-scrape");
        let opts = ScrapeOpts {
            formats: vec!["markdown".into(), "metadata".into(), "change_tracking".into()],
            only_main: true,
            include_tags: vec![],
            exclude_tags: vec![],
            render: "never".into(),
            actions: vec![],
            max_chars: 10_000,
            timeout: 5,
            prompt: None,
            json_schema: None,
            track_home: Some(home.clone()),
            bot_id: "bot_test".into(),
        };
        let scraped = scrape_one_with_fetcher(
            &format!("{base}/docs/pricing"),
            &opts,
            &local_fetch,
            false,
            None,
        )
        .await
        .unwrap();
        assert!(scraped["markdown"].as_str().unwrap().contains("Starter $10/month"));
        assert_eq!(scraped["metadata"]["og"]["title"], "Acme Pricing");
        assert_eq!(scraped["change_tracking"]["status"], "new");

        // 3. Wildcard extract across /docs/* with schema validation + repair retry
        let schema = json!({
            "type": "object",
            "properties": {
                "pro_price": { "type": "string" }
            },
            "required": ["pro_price"]
        });
        let caller = MockCaller::new(vec![
            "not valid json at all",
            r#"{"pro_price": "$49/month"}"#,
        ]);
        let extracted = extract_multi_with_fetcher(
            &[format!("{base}/docs/*")],
            Some("Extract the Pro plan price"),
            Some(&schema),
            5,
            5,
            &local_fetch,
            &caller,
        )
        .await
        .unwrap();
        assert_eq!(extracted["data"]["pro_price"], "$49/month");
        assert_eq!(extracted["schema_validated"], true);
        assert!(extracted["pages_read"].as_u64().unwrap() >= 1);

        // 4. Crawl writes frontmatted Markdown files and respects robots.txt
        let crawl_dir = temp_dir("live-crawl");
        let crawled = crawl_site_with_fetcher(
            &base,
            2,
            10,
            &[],
            &[],
            true,
            &crawl_dir,
            5,
            &local_fetch,
        )
        .await
        .unwrap();
        assert_eq!(crawled["crawled"], 3); // /, /docs/pricing, /docs/api (not /private/secret)
        for p in crawled["pages"].as_array().unwrap() {
            let fp = p["file"].as_str().unwrap();
            let txt = std::fs::read_to_string(fp).unwrap();
            assert!(txt.starts_with("---\nurl:"), "missing frontmatter in {fp}");
        }

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&crawl_dir);
    }

    #[tokio::test]
    async fn production_execute_enforces_ssrf_guard() {
        let tool = WebHarvest;
        let err = tool
            .execute(json!({ "action": "scrape", "url": "http://127.0.0.1:8080/secret" }))
            .await
            .unwrap_err();
        let msg = err.to_string().to_lowercase();
        assert!(
            msg.contains("private") || msg.contains("loopback") || msg.contains("ssrf") || msg.contains("blocked"),
            "unexpected error: {msg}"
        );
    }

    #[tokio::test]
    #[ignore = "live internet verification"]
    async fn live_internet_web_harvest_scrape_map_search() {
        let tool = WebHarvest;
        let scraped = tool
            .execute(json!({
                "action": "scrape",
                "url": "https://example.com",
                "formats": ["markdown", "metadata", "links", "change_tracking"],
                "render": "never"
            }))
            .await
            .expect("live scrape example.com");
        assert_eq!(scraped["status"], 200);
        assert_eq!(scraped["metadata"]["title"], "Example Domain");
        assert!(
            scraped["markdown"]
                .as_str()
                .unwrap_or("")
                .to_lowercase()
                .contains("documentation examples"),
            "markdown={}",
            scraped["markdown"]
        );
        println!(
            "[live web_harvest scrape] example.com status=200 md_chars={} change={}",
            scraped["markdown"].as_str().unwrap_or("").len(),
            scraped["change_tracking"]["status"]
        );

        let mapped = tool
            .execute(json!({
                "action": "map",
                "url": "https://example.com",
                "limit": 10
            }))
            .await
            .expect("live map example.com");
        assert!(mapped["returned"].as_u64().unwrap_or(0) >= 1);
        println!("[live web_harvest map] example.com links={}", mapped["returned"]);

        let searched = tool
            .execute(json!({
                "action": "search",
                "query": "rust programming language",
                "limit": 2
            }))
            .await
            .expect("live search");
        println!(
            "[live web_harvest search] hits={} scraped={} channels_ok={}",
            searched["total_hits"],
            searched["scraped"],
            searched["channels_ok"]
        );
        assert!(
            searched["total_hits"].as_u64().unwrap_or(0) >= 1
                || !searched["channels_failed"].as_array().unwrap_or(&vec![]).is_empty()
        );
    }
}
