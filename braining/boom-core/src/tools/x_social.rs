//! Native X (Twitter) public intelligence & posting tools (`x_search`,
//! `x_timeline`, `x_trends`, `x_post`) driven through the calling bot's
//! own persistent Chromium browser profile — zero X API keys needed.
//!
//! Mirrors `x_dm.rs` safety invariants:
//! - Per-bot isolation: `bot_id` is resolved strictly from turn context
//!   (`browser::resolve_bot_id(&Value::Null)`).
//! - Signed-out profiles report `not_logged_in: true` and identity checks
//!   report `challenge: true` honestly instead of inventing posts.
//! - `x_post` requires both `visit` and `submit` browser permissions and
//!   verifies publication on screen (`confirmed: true/false`).

use std::sync::LazyLock;
use std::time::Duration;

use async_trait::async_trait;
use regex::Regex;
use serde_json::{json, Value};

use super::browser::{check_permission, manager, resolve_bot_id};
use super::web::{unescape_entities, url_encode};
use super::{opt_str, opt_u64, req_str, Tool, ToolError};

const MAX_POSTS: usize = 30;
const MAX_POST_CHARS: usize = 4_000;

fn snap_str(snap: &Value, key: &str) -> String {
    snap.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn looks_logged_out(url: &str, text: &str, html: &str) -> bool {
    let u = url.to_lowercase();
    let t = text.to_lowercase();
    let h = html.to_lowercase();
    u.contains("/i/flow/login")
        || u.contains("/login")
        || t.contains("sign in to x")
        || t.contains("log in to x")
        || (t.contains("sign in") && t.contains("create account"))
        || h.contains("/i/flow/login")
        || (h.contains("sign in to x") && !h.contains("data-testid=\"tweet\""))
        || (h.contains("happening now") && h.contains("join today"))
}

fn looks_challenged(url: &str, text: &str) -> bool {
    let u = url.to_lowercase();
    let t = text.to_lowercase();
    u.contains("/account/access")
        || t.contains("confirm your identity")
        || t.contains("authenticate your account")
        || t.contains("are you a robot")
}

/// Sanitize an X handle (`@elonmusk` -> `elonmusk`). Rejects path traversal
/// or unexpected characters so URLs stay strictly on `https://x.com/<handle>`.
pub(crate) fn sanitize_x_handle(raw: &str) -> Result<String, ToolError> {
    let trimmed = raw.trim().trim_start_matches('@');
    if trimmed.is_empty()
        || trimmed.len() > 30
        || !trimmed.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(ToolError::InvalidArgs(format!(
            "invalid X handle '{raw}' (use letters, digits, and underscore only)"
        )));
    }
    Ok(trimmed.to_string())
}

/// Validate a status URL belongs to x.com or twitter.com before replying.
pub(crate) fn validate_x_status_url(raw: &str) -> Result<String, ToolError> {
    let u = raw.trim();
    let lower = u.to_lowercase();
    let ok_host = lower.starts_with("https://x.com/") || lower.starts_with("https://twitter.com/");
    if !ok_host || !lower.contains("/status/") {
        return Err(ToolError::InvalidArgs(format!(
            "invalid X post URL '{raw}' (expected https://x.com/<user>/status/<id>)"
        )));
    }
    Ok(u.to_string())
}

fn strip_html_tags(raw: &str) -> String {
    static TAG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<[^>]+>").unwrap());
    let plain = unescape_entities(&TAG_RE.replace_all(raw, " "));
    plain.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parse structured posts from rendered X DOM HTML (`<article ... data-testid="tweet" ...>`).
pub(crate) fn parse_x_posts_from_html(html: &str, limit: usize) -> Vec<Value> {
    static ARTICLE_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<article\b[^>]*>(.*?)</article>").unwrap());
    static TEXT_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)data-testid=["']tweetText["'][^>]*>(.*?)</div>"#).unwrap()
    });
    static STATUS_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)href=["'](/[A-Za-z0-9_]+/status/[0-9]+)["']"#).unwrap()
    });
    static TIME_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<time\b[^>]*datetime=["']([^"']+)["']"#).unwrap()
    });
    static USER_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)data-testid=["']User-Name["'][^>]*>(.*?)</div>\s*</div>"#).unwrap()
    });

    let mut posts = Vec::new();
    for cap in ARTICLE_RE.captures_iter(html) {
        if posts.len() >= limit {
            break;
        }
        let body = &cap[1];
        let text = TEXT_RE
            .captures(body)
            .map(|c| strip_html_tags(&c[1]))
            .unwrap_or_else(|| strip_html_tags(body).chars().take(400).collect());
        if text.is_empty() {
            continue;
        }
        let status_path = STATUS_RE.captures(body).map(|c| c[1].to_string());
        let handle = status_path
            .as_deref()
            .and_then(|p| p.trim_start_matches('/').split('/').next())
            .map(|h| format!("@{h}"));
        let url = status_path.map(|p| format!("https://x.com{p}"));
        let timestamp = TIME_RE.captures(body).map(|c| c[1].to_string());
        let author = USER_RE
            .captures(body)
            .map(|c| strip_html_tags(&c[1]))
            .filter(|s| !s.is_empty());

        posts.push(json!({
            "handle": handle,
            "author": author,
            "text": text,
            "timestamp": timestamp,
            "url": url,
        }));
    }
    posts
}

/// Parse trending items from X Explore HTML (`data-testid="trend"`).
pub(crate) fn parse_x_trends_from_html(html: &str, limit: usize) -> Vec<Value> {
    static TREND_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)data-testid=["']trend["'][^>]*>(.*?)</div\s*>\s*</div\s*>"#).unwrap()
    });
    let mut trends = Vec::new();
    for cap in TREND_RE.captures_iter(html) {
        if trends.len() >= limit {
            break;
        }
        let clean = strip_html_tags(&cap[1]);
        if !clean.is_empty() {
            trends.push(json!({ "rank": trends.len() + 1, "label": clean }));
        }
    }
    trends
}

async fn open_and_capture_x(url: &str, scroll_steps: usize) -> Result<(Value, String), ToolError> {
    check_permission("visit")?;
    let bot_id = resolve_bot_id(&Value::Null)?;
    let mut fresh_snap = manager()
        .call("open", json!({ "bot_id": bot_id, "url": url }))
        .await?;
    let mut html = String::new();
    for attempt in 0..3 {
        tokio::time::sleep(Duration::from_millis(if attempt == 0 { 2200 } else { 1200 })).await;
        if let Ok(s) = manager().call("snapshot", json!({ "bot_id": bot_id })).await {
            fresh_snap = s;
        }
        if let Ok(dom) = manager().call("page_html", json!({ "bot_id": bot_id })).await {
            html = dom["html"].as_str().unwrap_or_default().to_string();
        }
        let cur_url = snap_str(&fresh_snap, "url");
        let text = snap_str(&fresh_snap, "text");
        if looks_logged_out(&cur_url, &text, &html)
            || looks_challenged(&cur_url, &text)
            || html.contains("data-testid=\"tweet\"")
            || html.contains("data-testid=\"trend\"")
            || text.len() > 120
        {
            break;
        }
    }
    let cur_url = snap_str(&fresh_snap, "url");
    let text = snap_str(&fresh_snap, "text");
    if !looks_logged_out(&cur_url, &text, &html) && !looks_challenged(&cur_url, &text) {
        for _ in 0..scroll_steps {
            let _ = manager()
                .call(
                    "scroll",
                    json!({ "bot_id": bot_id, "direction": "down", "amount": 900 }),
                )
                .await;
            tokio::time::sleep(Duration::from_millis(700)).await;
        }
        if scroll_steps > 0 {
            if let Ok(s) = manager().call("snapshot", json!({ "bot_id": bot_id })).await {
                fresh_snap = s;
            }
            if let Ok(dom) = manager().call("page_html", json!({ "bot_id": bot_id })).await {
                html = dom["html"].as_str().unwrap_or_default().to_string();
            }
        }
    }
    Ok((fresh_snap, html))
}

// ---------------------------------------------------------------------------
// 1. x_search
// ---------------------------------------------------------------------------

pub struct XSearch;

#[async_trait]
impl Tool for XSearch {
    fn name(&self) -> &str {
        "x_search"
    }

    fn description(&self) -> &str {
        "Search public posts on X (Twitter) through the bot's persistent browser profile (no X API \
         key required). Supports `tab`: `top` | `latest` | `people` | `media`, returning parsed \
         posts (handle, author, text, timestamp, url). Reports `not_logged_in` or `challenge` \
         honestly if the bot's browser session requires owner sign-in."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "X search query (supports operators like from:user, #tag, min_faves:100)." },
                "tab": {
                    "type": "string",
                    "enum": ["top", "latest", "people", "media"],
                    "description": "Result tab (default 'top')."
                },
                "limit": { "type": "integer", "description": "Max posts to return (default 15, max 30)." }
            },
            "required": ["query"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let query = req_str(&args, "query")?;
        let tab = opt_str(&args, "tab", "top").trim().to_lowercase();
        let limit = opt_u64(&args, "limit", 15).clamp(1, MAX_POSTS as u64) as usize;
        let f_param = match tab.as_str() {
            "latest" => "&f=live",
            "people" => "&f=user",
            "media" => "&f=media",
            _ => "",
        };
        let url = format!(
            "https://x.com/search?q={}&src=typed_query{f_param}",
            url_encode(&query)
        );
        let scroll_steps = if limit > 10 { 2 } else { 1 };
        let (snap, html) = open_and_capture_x(&url, scroll_steps).await?;
        let cur_url = snap_str(&snap, "url");
        let text = snap_str(&snap, "text");
        if looks_logged_out(&cur_url, &text, &html) {
            return Ok(json!({
                "status": "not_logged_in",
                "url": cur_url,
                "note": "Sign in to X once in this bot's live browser view to enable X search."
            }));
        }
        if looks_challenged(&cur_url, &text) {
            return Ok(json!({
                "status": "challenge",
                "url": cur_url,
                "note": "X presented an identity check; clear it in the bot's live browser view."
            }));
        }
        let posts = parse_x_posts_from_html(&html, limit);
        Ok(json!({
            "query": query,
            "tab": tab,
            "url": cur_url,
            "count": posts.len(),
            "posts": posts,
            "fallback_excerpt": if posts.is_empty() {
                Value::String(text.chars().take(3000).collect())
            } else {
                Value::Null
            }
        }))
    }
}

// ---------------------------------------------------------------------------
// 2. x_timeline
// ---------------------------------------------------------------------------

pub struct XTimeline;

#[async_trait]
impl Tool for XTimeline {
    fn name(&self) -> &str {
        "x_timeline"
    }

    fn description(&self) -> &str {
        "Read the bot's X home timeline (omit `handle`) or a specific user's public X profile \
         timeline (`handle`, e.g. 'elonmusk' or '@xai') through the bot's browser profile."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "handle": { "type": "string", "description": "Optional X username (omit for Home timeline)." },
                "limit": { "type": "integer", "description": "Max posts to return (default 15, max 30)." }
            },
            "required": [],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let handle = args
            .get("handle")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let limit = opt_u64(&args, "limit", 15).clamp(1, MAX_POSTS as u64) as usize;
        let url = match handle {
            Some(h) => format!("https://x.com/{}", sanitize_x_handle(h)?),
            None => "https://x.com/home".to_string(),
        };
        let scroll_steps = if limit > 10 { 2 } else { 1 };
        let (snap, html) = open_and_capture_x(&url, scroll_steps).await?;
        let cur_url = snap_str(&snap, "url");
        let text = snap_str(&snap, "text");
        if looks_logged_out(&cur_url, &text, &html) {
            return Ok(json!({
                "status": "not_logged_in",
                "url": cur_url,
                "note": "Sign in to X once in this bot's live browser view to read this timeline."
            }));
        }
        if looks_challenged(&cur_url, &text) {
            return Ok(json!({
                "status": "challenge",
                "url": cur_url,
                "note": "X presented an identity check; clear it in the bot's live browser view."
            }));
        }
        let posts = parse_x_posts_from_html(&html, limit);
        Ok(json!({
            "handle": handle,
            "url": cur_url,
            "count": posts.len(),
            "posts": posts,
            "fallback_excerpt": if posts.is_empty() {
                Value::String(text.chars().take(3000).collect())
            } else {
                Value::Null
            }
        }))
    }
}

// ---------------------------------------------------------------------------
// 3. x_trends
// ---------------------------------------------------------------------------

pub struct XTrends;

#[async_trait]
impl Tool for XTrends {
    fn name(&self) -> &str {
        "x_trends"
    }

    fn description(&self) -> &str {
        "Read current trending topics from X Explore (https://x.com/explore/tabs/trending) using \
         the bot's own browser profile."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "limit": { "type": "integer", "description": "Max trends to return (default 20, max 30)." }
            },
            "required": [],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let limit = opt_u64(&args, "limit", 20).clamp(1, MAX_POSTS as u64) as usize;
        let (snap, html) = open_and_capture_x("https://x.com/explore/tabs/trending", 1).await?;
        let cur_url = snap_str(&snap, "url");
        let text = snap_str(&snap, "text");
        if looks_logged_out(&cur_url, &text, &html) {
            return Ok(json!({
                "status": "not_logged_in",
                "url": cur_url,
                "note": "Sign in to X once in this bot's live browser view to read X trends."
            }));
        }
        let trends = parse_x_trends_from_html(&html, limit);
        Ok(json!({
            "url": cur_url,
            "count": trends.len(),
            "trends": trends,
            "fallback_excerpt": if trends.is_empty() {
                Value::String(text.chars().take(3000).collect())
            } else {
                Value::Null
            }
        }))
    }
}

// ---------------------------------------------------------------------------
// 4. x_post
// ---------------------------------------------------------------------------

pub struct XPost;

fn find_element_ref(snap: &Value, needles: &[&str], role_hint: Option<&str>) -> Option<String> {
    let elements = snap.get("elements").and_then(Value::as_array)?;
    for el in elements {
        let role = el.get("role").and_then(Value::as_str).unwrap_or("").to_lowercase();
        if let Some(want_role) = role_hint {
            if !role.contains(want_role) {
                continue;
            }
        }
        let mut label = String::new();
        for k in ["label", "text", "name", "placeholder", "aria_label", "ariaLabel"] {
            if let Some(s) = el.get(k).and_then(Value::as_str) {
                label.push(' ');
                label.push_str(s);
            }
        }
        let lower = label.to_lowercase();
        if needles.iter().any(|n| lower.contains(n)) {
            if let Some(r) = el.get("ref").and_then(Value::as_str) {
                return Some(r.to_string());
            }
        }
    }
    None
}

#[async_trait]
impl Tool for XPost {
    fn name(&self) -> &str {
        "x_post"
    }

    fn description(&self) -> &str {
        "Publish a new post on X (or reply to an existing post via `reply_to_url`) through the \
         bot's own logged-in browser profile. Gated by browser `visit` + `submit` permissions. \
         Reports `confirmed: true` only when the post composer clears and the text is observed."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "text": { "type": "string", "description": "Post text to publish (max 4000 chars)." },
                "reply_to_url": { "type": "string", "description": "Optional X post URL (https://x.com/<user>/status/<id>) to reply to." }
            },
            "required": ["text"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        check_permission("visit")?;
        check_permission("submit")?;
        let post_text = req_str(&args, "text")?;
        let post_text = post_text.trim();
        if post_text.is_empty() || post_text.chars().count() > MAX_POST_CHARS {
            return Err(ToolError::InvalidArgs(format!(
                "post text must be 1..={MAX_POST_CHARS} characters"
            )));
        }
        let target_url = match args
            .get("reply_to_url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(u) => validate_x_status_url(u)?,
            None => "https://x.com/compose/post".to_string(),
        };

        let bot_id = resolve_bot_id(&Value::Null)?;
        let snap = manager()
            .call("open", json!({ "bot_id": bot_id, "url": target_url }))
            .await?;
        tokio::time::sleep(Duration::from_millis(1800)).await;
        let snap = manager()
            .call("snapshot", json!({ "bot_id": bot_id }))
            .await
            .unwrap_or(snap);
        let cur_url = snap_str(&snap, "url");
        let page_text = snap_str(&snap, "text");
        if looks_logged_out(&cur_url, &page_text, "") {
            return Ok(json!({
                "status": "not_logged_in",
                "confirmed": false,
                "note": "Sign in to X in this bot's live browser view before posting."
            }));
        }
        if looks_challenged(&cur_url, &page_text) {
            return Ok(json!({
                "status": "challenge",
                "confirmed": false,
                "note": "X presented an identity check; clear it in the bot's live browser view."
            }));
        }

        let box_ref = find_element_ref(
            &snap,
            &["post text", "what is happening", "post your reply", "reply"],
            Some("textbox"),
        )
        .or_else(|| find_element_ref(&snap, &["post text", "what is happening", "reply"], None))
        .ok_or_else(|| {
            ToolError::Other(
                "could not locate X post composer textbox in browser snapshot; inspect with browser_snapshot".into(),
            )
        })?;

        let after_type = manager()
            .call(
                "type",
                json!({
                    "bot_id": bot_id,
                    "ref": box_ref,
                    "text": post_text,
                    "submit": false,
                }),
            )
            .await?;

        let btn_ref = find_element_ref(&after_type, &["post", "reply"], Some("button"))
            .ok_or_else(|| {
                ToolError::Other(
                    "typed post text, but could not locate the Post/Reply button".into(),
                )
            })?;

        manager()
            .call("click", json!({ "bot_id": bot_id, "ref": btn_ref }))
            .await?;
        tokio::time::sleep(Duration::from_millis(2000)).await;
        let verify = manager()
            .call("snapshot", json!({ "bot_id": bot_id }))
            .await
            .unwrap_or_else(|_| json!({}));
        let after_url = snap_str(&verify, "url");
        let after_text = snap_str(&verify, "text");
        let probe: String = post_text.chars().take(40).collect();
        let confirmed = !after_url.contains("/compose/post")
            && (after_text.contains(&probe) || after_text.to_lowercase().contains("your post was sent"));

        Ok(json!({
            "confirmed": confirmed,
            "url": after_url,
            "chars": post_text.chars().count(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handle_and_status_url_validation() {
        assert_eq!(sanitize_x_handle("@xai_bot").unwrap(), "xai_bot");
        assert!(sanitize_x_handle("../admin").is_err());
        assert!(sanitize_x_handle("bad handle").is_err());
        assert!(validate_x_status_url("https://x.com/xai/status/1234567890").is_ok());
        assert!(validate_x_status_url("https://evil.com/xai/status/123").is_err());
        assert!(validate_x_status_url("https://x.com/home").is_err());
    }

    #[test]
    fn parses_posts_and_trends_from_rendered_x_html() {
        let html = r#"
        <article data-testid="tweet">
          <div data-testid="User-Name"><span>xAI</span><span>@xai</span></div></div>
          <a href="/xai/status/999001"><time datetime="2026-12-06T10:00:00.000Z">1h</time></a>
          <div data-testid="tweetText"><span>Grok 4 &amp; native computer use live!</span></div>
        </article>
        <div data-testid="trend"><div>Technology · Trending</div><div>#BoomAI</div></div></div>
        "#;
        let posts = parse_x_posts_from_html(html, 10);
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0]["handle"], "@xai");
        assert_eq!(posts[0]["url"], "https://x.com/xai/status/999001");
        assert_eq!(posts[0]["text"], "Grok 4 & native computer use live!");
        assert_eq!(posts[0]["timestamp"], "2026-12-06T10:00:00.000Z");

        let trends = parse_x_trends_from_html(html, 10);
        assert_eq!(trends.len(), 1);
        assert!(trends[0]["label"].as_str().unwrap().contains("#BoomAI"));
    }

    #[tokio::test]
    #[ignore = "live Chromium sidecar + x.com verification"]
    async fn live_browser_x_social_and_page_html_smoke() {
        // 1. Verify our new sidecar `page_html` RPC + pre-scrape action via real Chromium on example.com
        let dom = crate::tools::browser::render_in_browser_with_actions(
            "https://example.com",
            &[json!({ "type": "wait", "milliseconds": 200 })],
            false,
        )
        .await
        .expect("render_in_browser_with_actions on example.com");
        let html = dom["html"].as_str().unwrap_or("");
        assert!(html.contains("Example Domain"), "rendered html missing Example Domain");
        assert_eq!(dom["actions_run"], 1);
        println!("[live browser page_html] example.com html_bytes={} actions_run=1 OK", html.len());

        // 2. Verify live x_trends & x_search against real x.com (either real posts/trends OR honest not_logged_in/challenge)
        let trends = XTrends.execute(json!({ "limit": 5 })).await.expect("live x_trends");
        println!("[live x_trends] response={}", trends);
        assert!(
            trends.get("status").is_some() || trends.get("trends").is_some(),
            "unexpected x_trends payload: {trends}"
        );

        let search = XSearch
            .execute(json!({ "query": "xai", "tab": "top", "limit": 5 }))
            .await
            .expect("live x_search");
        println!("[live x_search] response={}", search);
        assert!(
            search.get("status").is_some() || search.get("posts").is_some(),
            "unexpected x_search payload: {search}"
        );
        // Close the bot's browser context cleanly so Chromium exits promptly.
        let _ = manager().call("close", json!({ "bot_id": "default" })).await;
    }
}
