//! GitHub discovery tools that need no account or API key.
//!
//! `github_trending` reads the real https://github.com/trending page
//! (GitHub offers no trending API) and returns structured rows —
//! repo, description, language, total stars and stars gained in the
//! period. This is the reliable way to answer "hottest repos today";
//! a general web search cannot reproduce the ranking or the counts.

use std::collections::HashMap;
use std::sync::LazyLock;

use async_trait::async_trait;
use regex::Regex;
use serde_json::Value;

use super::http::fetch_url;
use super::{opt_str, opt_u64, schema_of, Tool, ToolError};

const BROWSER_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36";

static BLOCK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<article class="Box-row">(.*?)</article>"#).expect("hardcoded regex")
});
static REPO_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<h2[^>]*>.*?<a[^>]*href="([^"]+)""#).expect("hardcoded regex")
});
static DESC_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<p class="col-9[^"]*"[^>]*>(.*?)</p>"#).expect("hardcoded regex")
});
static LANG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"itemprop="programmingLanguage"[^>]*>([^<]+)<"#).expect("hardcoded regex")
});
static TOTAL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)/stargazers[^>]*>.*?</svg>\s*([\d,]+)"#).expect("hardcoded regex")
});
static PERIOD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"([\d,]+) stars (today|this week|this month)"#).expect("hardcoded regex")
});
static TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<[^>]+>").expect("hardcoded regex"));

fn parse_count(s: &str) -> u64 {
    s.replace(',', "").trim().parse().unwrap_or(0)
}

/// Parse trending rows out of the github.com/trending HTML.
fn parse_trending(body: &str, max: usize) -> Vec<Value> {
    let clean = |raw: &str| -> String {
        let no_tags = TAG_RE.replace_all(raw, " ");
        let unescaped = no_tags
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#39;", "'");
        unescaped.split_whitespace().collect::<Vec<_>>().join(" ")
    };

    let mut rows = Vec::new();
    for block in BLOCK_RE.captures_iter(body) {
        if rows.len() >= max {
            break;
        }
        let inner = &block[1];
        let Some(rcap) = REPO_RE.captures(inner) else { continue };
        let path = rcap[1].trim().trim_start_matches('/');
        if path.matches('/').count() != 1 {
            continue; // not an owner/repo link
        }
        let description = DESC_RE
            .captures(inner)
            .map(|c| clean(&c[1]))
            .unwrap_or_default();
        let language = LANG_RE
            .captures(inner)
            .map(|c| c[1].trim().to_string())
            .unwrap_or_default();
        let stars_total = TOTAL_RE
            .captures(inner)
            .map(|c| parse_count(&c[1]))
            .unwrap_or(0);
        let (stars_in_period, period) = PERIOD_RE
            .captures(inner)
            .map(|c| (parse_count(&c[1]), c[2].to_string()))
            .unwrap_or((0, String::new()));
        rows.push(serde_json::json!({
            "repo": path,
            "url": format!("https://github.com/{path}"),
            "description": description,
            "language": language,
            "stars_total": stars_total,
            "stars_in_period": stars_in_period,
            "period": period,
        }));
    }
    rows
}

pub struct GithubTrending;

#[async_trait]
impl Tool for GithubTrending {
    fn name(&self) -> &str {
        "github_trending"
    }
    fn description(&self) -> &str {
        "The REAL GitHub Trending list, read from github.com/trending: ranked repos with \
         descriptions, language, total stars and stars gained in the period. \
         Use for 'hottest/trending GitHub repos today/this week/this month' questions — \
         do NOT approximate this from general web_search results or memory. \
         `since`: daily (default), weekly or monthly. `language`: optional GitHub \
         language slug (e.g. rust, python, typescript) to filter the trending page."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("since", "string", "daily | weekly | monthly (default daily)"),
                ("language", "string", "Optional language slug, e.g. 'rust'"),
                ("max_results", "integer", "Max repos to return (default 15)"),
                ("timeout", "integer", "Timeout in seconds (default 20)"),
            ],
            &[],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let since = match opt_str(&args, "since", "daily") {
            "weekly" | "monthly" => opt_str(&args, "since", "daily"),
            _ => "daily",
        };
        let language = {
            let raw = opt_str(&args, "language", "").trim().to_lowercase();
            if raw.is_empty() { None } else { Some(raw) }
        };
        let max_results = opt_u64(&args, "max_results", 15).clamp(1, 25) as usize;
        let timeout = opt_u64(&args, "timeout", 20).clamp(3, 60);

        let mut url = "https://github.com/trending".to_string();
        if let Some(lang) = &language {
            url.push('/');
            url.push_str(lang);
        }
        url.push_str(&format!("?since={since}"));

        let headers = HashMap::from([("User-Agent".to_string(), BROWSER_UA.to_string())]);
        let fetched = fetch_url("GET", &url, &headers, None, timeout).await?;
        if !(200..300).contains(&fetched.status) {
            return Err(ToolError::Http(format!(
                "github trending returned status {}",
                fetched.status
            )));
        }
        let repos = parse_trending(&fetched.body, max_results);
        if repos.is_empty() {
            return Err(ToolError::Http(
                "could not parse any repos from the trending page (layout may have changed)"
                    .to_string(),
            ));
        }
        Ok(serde_json::json!({
            "since": since,
            "language": language,
            "count": repos.len(),
            "repos": repos,
        }))
    }
}

#[cfg(test)]
#[path = "github_tests.rs"]
mod tests;
