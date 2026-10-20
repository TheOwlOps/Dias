//! `web_scrape` — Firecrawl-style single/batch URL scraping, written
//! natively for Boom: fetch a page and convert it to clean Markdown
//! (headings, links, lists, code blocks, tables), plain text, and/or
//! a link list. Includes a small DOM-lite parser and an HTML→Markdown
//! renderer — no external scraping service, no API key.

use std::collections::HashMap;

use async_trait::async_trait;
use regex::Regex;
use serde_json::Value;

use super::http::fetch_url;
use super::web::{extract_text, main_region, unescape_entities};
use super::{opt_bool, opt_u64, schema_of, Tool, ToolError};

// ---------------------------------------------------------------------------
// URL resolution + link extraction (shared with the crawl tools)
// ---------------------------------------------------------------------------

/// Resolve `href` against `base` (RFC 3986-lite). Returns None for
/// non-navigable hrefs (mailto:, javascript:, bare fragments, ...).
pub(crate) fn resolve_url(base: &str, href: &str) -> Option<String> {
    let href = href.trim();
    if href.is_empty() || href.starts_with('#') {
        return None;
    }
    let lower = href.to_lowercase();
    for scheme in ["mailto:", "tel:", "javascript:", "data:", "sms:"] {
        if lower.starts_with(scheme) {
            return None;
        }
    }
    if href.starts_with("http://") || href.starts_with("https://") {
        return Some(href.to_string());
    }
    // Split the base into scheme://authority + path.
    let scheme_end = base.find("://")?;
    let scheme = &base[..scheme_end];
    let after = &base[scheme_end + 3..];
    let auth_end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let authority = &after[..auth_end];
    let base_path = {
        let rest = &after[auth_end..];
        let rest = rest.split(['?', '#']).next().unwrap_or("");
        if rest.is_empty() { "/" } else { rest }
    };
    if let Some(rest) = href.strip_prefix("//") {
        return Some(format!("{scheme}://{rest}"));
    }
    if let Some(abs) = href.strip_prefix('/') {
        return Some(format!("{scheme}://{authority}/{abs}"));
    }
    // Relative: join with the base's directory, then normalize ./ ../
    let dir = match base_path.rfind('/') {
        Some(i) => &base_path[..=i],
        None => "/",
    };
    let joined = format!("{dir}{href}");
    let mut parts: Vec<&str> = Vec::new();
    for seg in joined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(seg),
        }
    }
    Some(format!("{scheme}://{authority}/{}", parts.join("/")))
}

/// Extract (absolute_url, anchor_text) pairs from raw HTML.
pub(crate) fn extract_links(html: &str, base: &str) -> Vec<(String, String)> {
    let a_re = Regex::new(r#"(?is)<a[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#).expect("hardcoded regex");
    let tag_re = Regex::new(r"<[^>]+>").expect("hardcoded regex");
    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for cap in a_re.captures_iter(html) {
        let Some(abs) = resolve_url(base, &cap[1]) else { continue };
        if !abs.starts_with("http") {
            continue;
        }
        let text = unescape_entities(&tag_re.replace_all(&cap[2], " "))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if seen.insert(abs.clone()) {
            out.push((abs, text));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// DOM-lite parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Node {
    Text(String),
    Elem {
        tag: String,
        attrs: Vec<(String, String)>,
        children: Vec<Node>,
    },
}

const VOID_TAGS: &[&str] = &[
    "br", "img", "hr", "meta", "link", "input", "area", "base", "col", "embed", "source", "track",
    "wbr",
];

/// Tags whose whole subtree is never rendered.
const DROP_TAGS: &[&str] = &[
    "script", "style", "noscript", "iframe", "svg", "template", "head", "button", "select",
    "textarea", "input", "form",
];

fn attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

/// Parse HTML into a Node tree. Tolerant by design: unmatched close
/// tags are ignored, unclosed tags close at EOF, `p`/`li`/`tr`/`td`
/// auto-close when a sibling of the same kind opens.
fn parse_html(html: &str) -> Node {
    let bytes = html.as_bytes();
    // Stack of open elements; the bottom is always #root.
    let mut stack: Vec<Node> = vec![Node::Elem {
        tag: "#root".into(),
        attrs: vec![],
        children: vec![],
    }];

    let push_text = |stack: &mut Vec<Node>, text: &str| {
        if !text.is_empty() {
            if let Some(Node::Elem { children, .. }) = stack.last_mut() {
                children.push(Node::Text(text.to_string()));
            }
        }
    };
    let pop_into_parent = |stack: &mut Vec<Node>| {
        if stack.len() > 1 {
            let done = stack.pop().unwrap();
            if let Some(Node::Elem { children, .. }) = stack.last_mut() {
                children.push(done);
            }
        }
    };

    let mut i = 0usize;
    let n = bytes.len();
    while i < n {
        if bytes[i] == b'<' {
            // Comment / doctype / processing instruction: skip.
            if html[i..].starts_with("<!--") {
                i = html[i..].find("-->").map(|p| i + p + 3).unwrap_or(n);
                continue;
            }
            if html[i..].starts_with("<!") || html[i..].starts_with("<?") {
                i = html[i..].find('>').map(|p| i + p + 1).unwrap_or(n);
                continue;
            }
            // Find the end of the tag (respecting quoted attr values).
            let mut j = i + 1;
            let mut quote: Option<u8> = None;
            while j < n {
                let c = bytes[j];
                match quote {
                    Some(q) if c == q => quote = None,
                    Some(_) => {}
                    None if c == b'"' || c == b'\'' => quote = Some(c),
                    None if c == b'>' => break,
                    None => {}
                }
                j += 1;
            }
            if j >= n {
                break;
            }
            let tag_src = &html[i + 1..j];
            i = j + 1;
            if let Some(close) = tag_src.strip_prefix('/') {
                let name = close
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_lowercase();
                // Pop until the matching open tag (if any); an
                // unmatched close tag is ignored.
                for k in (1..stack.len()).rev() {
                    if let Node::Elem { tag, .. } = &stack[k] {
                        if *tag == name {
                            while stack.len() > k {
                                pop_into_parent(&mut stack);
                            }
                            break;
                        }
                    }
                }
                continue;
            }
            // Opening tag: name + attributes.
            let self_closing = tag_src.ends_with('/');
            let tag_src = tag_src.trim_end_matches('/');
            let mut parts = tag_src.splitn(2, |c: char| c.is_whitespace());
            let name = parts.next().unwrap_or("").to_lowercase();
            if name.is_empty() {
                continue;
            }
            let attr_src = parts.next().unwrap_or("");
            let attrs = parse_attrs(attr_src);
            // Auto-close siblings of the same kind.
            if matches!(name.as_str(), "p" | "li" | "tr" | "td" | "th") {
                if let Some(Node::Elem { tag, .. }) = stack.last() {
                    if *tag == name {
                        pop_into_parent(&mut stack);
                    }
                }
            }
            let node = Node::Elem { tag: name.clone(), attrs, children: Vec::new() };
            if VOID_TAGS.contains(&name.as_str()) || self_closing {
                if let Some(Node::Elem { children, .. }) = stack.last_mut() {
                    children.push(node);
                }
            } else {
                stack.push(node);
            }
        } else {
            // Text run up to the next '<'.
            let end = html[i..].find('<').map(|p| i + p).unwrap_or(n);
            push_text(&mut stack, &html[i..end]);
            i = end;
        }
    }
    while stack.len() > 1 {
        pop_into_parent(&mut stack);
    }
    stack.pop().unwrap_or(Node::Elem { tag: "#root".into(), attrs: vec![], children: vec![] })
}

fn parse_attrs(src: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let re = Regex::new(r#"([a-zA-Z-]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?"#)
        .expect("hardcoded regex");
    for cap in re.captures_iter(src) {
        let name = cap[1].to_lowercase();
        let value = cap
            .get(2)
            .or_else(|| cap.get(3))
            .or_else(|| cap.get(4))
            .map(|m| unescape_entities(m.as_str()))
            .unwrap_or_default();
        out.push((name, value));
    }
    out
}

// ---------------------------------------------------------------------------
// Markdown renderer
// ---------------------------------------------------------------------------

struct RenderCtx<'a> {
    base: &'a str,
}

fn text_content(node: &Node) -> String {
    match node {
        Node::Text(t) => unescape_entities(t),
        Node::Elem { children, .. } => children.iter().map(text_content).collect(),
    }
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn render_inline(node: &Node, ctx: &RenderCtx) -> String {
    match node {
        Node::Text(t) => collapse_ws(&unescape_entities(t)),
        Node::Elem { tag, attrs, children } => {
            if DROP_TAGS.contains(&tag.as_str()) {
                return String::new();
            }
            let inner: String = children.iter().map(|c| render_inline(c, ctx)).collect::<Vec<_>>().join(" ");
            let inner = inner.trim().to_string();
            match tag.as_str() {
                "strong" | "b" => {
                    if inner.is_empty() { inner } else { format!("**{inner}**") }
                }
                "em" | "i" => {
                    if inner.is_empty() { inner } else { format!("*{inner}*") }
                }
                "code" => {
                    let raw = collapse_ws(&text_content(node));
                    if raw.is_empty() { raw } else { format!("`{raw}`") }
                }
                "a" => {
                    let href = attr(attrs, "href").unwrap_or("");
                    match resolve_url(ctx.base, href) {
                        Some(abs) if !inner.is_empty() => format!("[{inner}]({abs})"),
                        _ => inner,
                    }
                }
                "img" => {
                    let src = attr(attrs, "src").unwrap_or("");
                    let alt = attr(attrs, "alt").unwrap_or("");
                    match resolve_url(ctx.base, src) {
                        Some(abs) => format!("![{alt}]({abs})"),
                        None => String::new(),
                    }
                }
                "br" => "\n".to_string(),
                _ => inner,
            }
        }
    }
}

fn render_blocks(children: &[Node], ctx: &RenderCtx, list_depth: usize) -> Vec<String> {
    let mut blocks: Vec<String> = Vec::new();
    let mut inline_buf: Vec<String> = Vec::new();
    let flush = |blocks: &mut Vec<String>, buf: &mut Vec<String>| {
        let joined = collapse_ws(&buf.join(" "));
        if !joined.is_empty() {
            blocks.push(joined);
        }
        buf.clear();
    };
    for child in children {
        match child {
            Node::Text(_) => inline_buf.push(render_inline(child, ctx)),
            Node::Elem { tag, .. } => {
                if DROP_TAGS.contains(&tag.as_str()) {
                    continue;
                }
                match tag.as_str() {
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        flush(&mut blocks, &mut inline_buf);
                        let level = tag[1..].parse::<usize>().unwrap_or(1);
                        let text = render_inline(child, ctx);
                        if !text.is_empty() {
                            blocks.push(format!("{} {}", "#".repeat(level), text));
                        }
                    }
                    "html" | "body" | "p" | "div" | "section" | "article" | "main" | "header"
                    | "footer" | "figure" | "figcaption" | "details" | "summary" => {
                        flush(&mut blocks, &mut inline_buf);
                        blocks.extend(render_blocks(node_children(child), ctx, list_depth));
                    }
                    "pre" => {
                        flush(&mut blocks, &mut inline_buf);
                        let raw = text_content(child);
                        let raw = raw.trim_matches('\n');
                        if !raw.trim().is_empty() {
                            blocks.push(format!("```\n{raw}\n```"));
                        }
                    }
                    "blockquote" => {
                        flush(&mut blocks, &mut inline_buf);
                        let inner = render_blocks(node_children(child), ctx, list_depth).join("\n\n");
                        if !inner.is_empty() {
                            blocks.push(
                                inner
                                    .lines()
                                    .map(|l| if l.is_empty() { ">".to_string() } else { format!("> {l}") })
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                            );
                        }
                    }
                    "ul" | "ol" => {
                        flush(&mut blocks, &mut inline_buf);
                        let list = render_list(child, ctx, list_depth);
                        if !list.is_empty() {
                            blocks.push(list);
                        }
                    }
                    "table" => {
                        flush(&mut blocks, &mut inline_buf);
                        let table = render_table(child, ctx);
                        if !table.is_empty() {
                            blocks.push(table);
                        }
                    }
                    "hr" => {
                        flush(&mut blocks, &mut inline_buf);
                        blocks.push("---".to_string());
                    }
                    _ => inline_buf.push(render_inline(child, ctx)),
                }
            }
        }
    }
    flush(&mut blocks, &mut inline_buf);
    blocks
}

fn node_children(node: &Node) -> &[Node] {
    match node {
        Node::Elem { children, .. } => children,
        Node::Text(_) => &[],
    }
}

fn render_list(list: &Node, ctx: &RenderCtx, depth: usize) -> String {
    let ordered = matches!(list, Node::Elem { tag, .. } if tag == "ol");
    let indent = "  ".repeat(depth);
    let mut lines: Vec<String> = Vec::new();
    let mut idx = 0usize;
    for item in node_children(list) {
        let Node::Elem { tag, children, .. } = item else { continue };
        if tag != "li" {
            continue;
        }
        idx += 1;
        let marker = if ordered { format!("{idx}.") } else { "-".to_string() };
        // Split the item into inline content and nested lists.
        let mut inline_parts: Vec<String> = Vec::new();
        let mut nested: Vec<String> = Vec::new();
        for c in children {
            if matches!(c, Node::Elem { tag, .. } if tag == "ul" || tag == "ol") {
                nested.push(render_list(c, ctx, depth + 1));
            } else {
                inline_parts.push(render_inline(c, ctx));
            }
        }
        let text = collapse_ws(&inline_parts.join(" "));
        lines.push(format!("{indent}{marker} {text}"));
        lines.extend(nested);
    }
    lines.join("\n")
}

fn render_table(table: &Node, ctx: &RenderCtx) -> String {
    fn collect_rows(node: &Node, rows: &mut Vec<Vec<String>>, ctx: &RenderCtx) {
        if let Node::Elem { tag, children, .. } = node {
            if tag == "tr" {
                let mut cells = Vec::new();
                for c in children {
                    if let Node::Elem { tag, .. } = c {
                        if tag == "td" || tag == "th" {
                            cells.push(collapse_ws(&render_inline(c, ctx)).replace('|', "\\|"));
                        }
                    }
                }
                if !cells.is_empty() {
                    rows.push(cells);
                }
                return;
            }
            for c in children {
                collect_rows(c, rows, ctx);
            }
        }
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    collect_rows(table, &mut rows, ctx);
    if rows.is_empty() {
        return String::new();
    }
    let width = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    let mut out: Vec<String> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let mut cells = row.clone();
        cells.resize(width, String::new());
        out.push(format!("| {} |", cells.join(" | ")));
        if i == 0 {
            out.push(format!("|{}|", vec!["---"; width].join("|")));
        }
    }
    out.join("\n")
}

/// Convert an HTML document to Markdown. `only_main` restricts the
/// conversion to the page's main content region when one is marked up.
pub(crate) fn html_to_markdown(html: &str, base_url: &str, only_main: bool) -> String {
    let region: &str = if only_main { main_region(html) } else { html };
    let tree = parse_html(region);
    let ctx = RenderCtx { base: base_url };
    let blocks = render_blocks(node_children(&tree), &ctx, 0);
    let mut md = blocks.join("\n\n");
    // Final tidy: no 3+ consecutive newlines, no trailing spaces.
    while md.contains("\n\n\n") {
        md = md.replace("\n\n\n", "\n\n");
    }
    md.trim().to_string()
}

/// Page metadata: (title, description) from the raw HTML head.
pub(crate) fn page_metadata(html: &str) -> (String, String) {
    let title_re = Regex::new(r"(?is)<title[^>]*>(.*?)</title>").expect("hardcoded regex");
    let title = title_re
        .captures(html)
        .map(|c| collapse_ws(&unescape_entities(&c[1])))
        .unwrap_or_default();
    let desc_re = Regex::new(
        r#"(?is)<meta[^>]*(?:name|property)="(?:description|og:description)"[^>]*content="([^"]*)""#,
    )
    .expect("hardcoded regex");
    let desc = desc_re
        .captures(html)
        .map(|c| collapse_ws(&unescape_entities(&c[1])))
        .unwrap_or_default();
    (title, desc)
}

// ---------------------------------------------------------------------------
// web_scrape tool
// ---------------------------------------------------------------------------

pub struct WebScrape;

#[async_trait]
impl Tool for WebScrape {
    fn name(&self) -> &str {
        "web_scrape"
    }
    fn description(&self) -> &str {
        "Scrape one URL (or a batch via `urls`, max 10) into clean Markdown — headings, links, \
         lists, code blocks and tables preserved — plus optional plain `text` and `links` formats. \
         This is the best way to READ a page's full content (docs, articles, blog posts, changelogs). \
         `only_main_content` (default true) strips nav/menus/footers. Use `web_fetch` only when \
         you need raw text without structure. Pages are fetched as static HTML: content that \
         needs JavaScript rendering or login will come back incomplete — say so if that happens."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("url", "string", "Single URL to scrape"),
                ("urls", "array", "Batch: up to 10 URLs to scrape"),
                ("formats", "array", "Any of: markdown (default), text, links"),
                ("only_main_content", "boolean", "Restrict to the main content region (default true)"),
                ("max_chars", "integer", "Max characters per format (default 30000)"),
                ("timeout", "integer", "Timeout in seconds per URL (default 20)"),
            ],
            &[],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let mut urls: Vec<String> = Vec::new();
        if let Some(u) = args.get("url").and_then(|v| v.as_str()) {
            if !u.trim().is_empty() {
                urls.push(u.to_string());
            }
        }
        if let Some(arr) = args.get("urls").and_then(|v| v.as_array()) {
            for u in arr.iter().filter_map(|v| v.as_str()) {
                urls.push(u.to_string());
            }
        }
        if urls.is_empty() {
            return Err(ToolError::InvalidArgs(
                "web_scrape needs `url` or `urls`".to_string(),
            ));
        }
        urls.truncate(10);
        let formats: Vec<String> = args
            .get("formats")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_else(|| vec!["markdown".to_string()]);
        let only_main = opt_bool(&args, "only_main_content", true);
        let max_chars = opt_u64(&args, "max_chars", 30_000).clamp(500, 200_000) as usize;
        let timeout = opt_u64(&args, "timeout", 20).clamp(3, 60);

        let mut results = Vec::new();
        for url in &urls {
            match scrape_one(url, &formats, only_main, max_chars, timeout).await {
                Ok(mut v) => {
                    v["url"] = Value::String(url.clone());
                    results.push(v);
                }
                Err(e) => {
                    if urls.len() == 1 {
                        return Err(e);
                    }
                    results.push(serde_json::json!({
                        "url": url,
                        "error": e.to_string(),
                    }));
                }
            }
        }
        if results.len() == 1 {
            Ok(results.into_iter().next().unwrap())
        } else {
            Ok(serde_json::json!({ "count": results.len(), "results": results }))
        }
    }
}

async fn scrape_one(
    url: &str,
    formats: &[String],
    only_main: bool,
    max_chars: usize,
    timeout: u64,
) -> Result<Value, ToolError> {
    let fetched = fetch_url("GET", url, &HashMap::new(), None, timeout).await?;
    if !(200..300).contains(&fetched.status) {
        return Err(ToolError::Http(format!(
            "scrape returned status {}",
            fetched.status
        )));
    }
    let is_html = fetched
        .headers
        .get("content-type")
        .map(|ct| ct.contains("html"))
        .unwrap_or(true);
    let (title, description) = if is_html {
        page_metadata(&fetched.body)
    } else {
        (String::new(), String::new())
    };
    let mut out = serde_json::json!({
        "final_url": fetched.final_url,
        "status": fetched.status,
        "title": title,
        "description": description,
    });
    let cap = |s: String| -> (String, bool) {
        if s.chars().count() > max_chars {
            (s.chars().take(max_chars).collect(), true)
        } else {
            (s, false)
        }
    };
    let mut truncated = fetched.truncated;
    if formats.iter().any(|f| f == "markdown") {
        let md = if is_html {
            html_to_markdown(&fetched.body, &fetched.final_url, only_main)
        } else {
            fetched.body.clone()
        };
        let (md, t) = cap(md);
        truncated = truncated || t;
        out["markdown"] = Value::String(md);
    }
    if formats.iter().any(|f| f == "text") {
        let text = if is_html {
            extract_text(&fetched.body).1
        } else {
            fetched.body.clone()
        };
        let (text, t) = cap(text);
        truncated = truncated || t;
        out["text"] = Value::String(text);
    }
    if formats.iter().any(|f| f == "links") {
        let links: Vec<Value> = extract_links(&fetched.body, &fetched.final_url)
            .into_iter()
            .take(200)
            .map(|(u, text)| serde_json::json!({ "url": u, "text": text }))
            .collect();
        out["links"] = Value::Array(links);
    }
    out["truncated"] = Value::Bool(truncated);
    Ok(out)
}

#[cfg(test)]
#[path = "scrape_tests.rs"]
mod tests;
