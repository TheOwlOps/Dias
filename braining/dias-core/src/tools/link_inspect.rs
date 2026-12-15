//! `link_inspect` — collect a structured evidence package for ONE
//! URL. The tool only gathers facts; it never analyses or ranks
//! what it found (that judgement is the model's job, guided by the
//! bundled link-analysis skill).
//!
//! Classification is by URL shape:
//! * `github.com/<owner>/<repo>` → `github_repo` — public GitHub
//!   API metadata, language breakdown, top-level tree, README.
//! * `github.com/<owner>/<repo>/blob|tree/<ref>/<path>` →
//!   `github_file` — light repo metadata plus the file's own
//!   metadata and a capped text excerpt.
//! * YouTube watch / youtu.be / shorts / music URLs →
//!   `youtube_video` — shaped from the existing `youtube_video`
//!   tool's output (same keyless machinery, no second route).
//! * Any other http(s) URL → `web_page` — title, meta description
//!   and main-content Markdown from the scrape machinery
//!   ([`super::scrape::page_metadata`] /
//!   [`super::scrape::html_to_markdown`]).
//!
//! Every fetch rides the shared SSRF-protected fetcher in
//! [`super::http`]. Walls are reported as walls (`challenge: true`),
//! never bypassed and never dressed up as content. Fields that
//! could not be collected are `null` and named in the result's
//! `missing` list — nothing is invented. Every excerpt is capped
//! and carries a `truncated` flag when it was cut.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine as _;
use serde_json::{json, Value};

use super::http::{fetch_url, Fetched};
use super::{opt_u64, req_str, schema_of, Tool, ToolError};

/// Per-field excerpt caps (characters) and the package's total
/// text budget. The total is enforced after the per-field caps by
/// cutting the longest excerpt further (see `enforce_total_cap`).
const README_CAP: usize = 6_000;
const FILE_CONTENT_CAP: usize = 6_000;
const WEB_MARKDOWN_CAP: usize = 6_000;
const YOUTUBE_DESC_CAP: usize = 2_000;
const SHORT_DESC_CAP: usize = 1_000;
const TOTAL_TEXT_CAP: usize = 12_000;
const TREE_CAP: usize = 100;
const GITHUB_API_BASE: &str = "https://api.github.com";

// ---------------------------------------------------------------------------
// Fetch seam (the ExtractionCaller pattern from extract.rs: the
// network half sits behind a trait so the shaping logic is
// testable offline with a scripted fetcher)
// ---------------------------------------------------------------------------

#[async_trait]
pub(crate) trait LinkFetcher: Send + Sync {
    async fn get_text(
        &self,
        url: &str,
        headers: &HashMap<String, String>,
        timeout: u64,
    ) -> Result<Fetched, ToolError>;
}

/// Production fetcher: the shared SSRF/shield-checked fetcher.
struct SharedFetcher;

#[async_trait]
impl LinkFetcher for SharedFetcher {
    async fn get_text(
        &self,
        url: &str,
        headers: &HashMap<String, String>,
        timeout: u64,
    ) -> Result<Fetched, ToolError> {
        fetch_url("GET", url, headers, None, timeout).await
    }
}

// ---------------------------------------------------------------------------
// Classification (pure)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Classified {
    GithubRepo {
        owner: String,
        repo: String,
    },
    GithubFile {
        owner: String,
        repo: String,
        git_ref: Option<String>,
        path: String,
    },
    YoutubeVideo {
        video_id: String,
    },
    WebPage,
}

impl Classified {
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Classified::GithubRepo { .. } => "github_repo",
            Classified::GithubFile { .. } => "github_file",
            Classified::YoutubeVideo { .. } => "youtube_video",
            Classified::WebPage => "web_page",
        }
    }
}

/// Classify one URL by shape. Invalid or non-http(s) input is an
/// honest argument error — there is no kind to report it under.
pub(crate) fn classify(url: &str) -> Result<Classified, ToolError> {
    let trimmed = url.trim();
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|_| ToolError::InvalidArgs(format!("'{url}' is not a valid URL")))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(ToolError::InvalidArgs(format!(
                "only http(s) URLs can be inspected, not '{other}'"
            )))
        }
    }
    let host = parsed.host_str().unwrap_or_default().to_lowercase();

    if host == "github.com" || host == "www.github.com" {
        let segs: Vec<&str> = parsed
            .path()
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        if segs.len() == 2 {
            let repo = segs[1].strip_suffix(".git").unwrap_or(segs[1]).to_string();
            if !repo.is_empty() {
                return Ok(Classified::GithubRepo {
                    owner: segs[0].to_string(),
                    repo,
                });
            }
        }
        if segs.len() >= 3 && (segs[2] == "blob" || segs[2] == "tree") {
            let repo = segs[1].strip_suffix(".git").unwrap_or(segs[1]).to_string();
            return Ok(Classified::GithubFile {
                owner: segs[0].to_string(),
                repo,
                git_ref: segs.get(3).map(|s| s.to_string()),
                path: segs[4..].join("/"),
            });
        }
        // Any other github.com path (issues, pulls, profiles, …)
        // is an ordinary web page to this tool.
        return Ok(Classified::WebPage);
    }

    if matches!(
        host.as_str(),
        "youtube.com"
            | "www.youtube.com"
            | "m.youtube.com"
            | "music.youtube.com"
            | "youtu.be"
            | "www.youtu.be"
    ) {
        if let Some(id) = super::youtube::parse_video_id(trimmed) {
            return Ok(Classified::YoutubeVideo { video_id: id });
        }
        return Ok(Classified::WebPage);
    }

    Ok(Classified::WebPage)
}

// ---------------------------------------------------------------------------
// Small shaping helpers (pure)
// ---------------------------------------------------------------------------

/// Cut `s` to `max` characters; the bool reports whether it cut.
fn truncate_chars(s: &str, max: usize) -> (String, bool) {
    if s.chars().count() > max {
        (s.chars().take(max).collect(), true)
    } else {
        (s.to_string(), false)
    }
}

fn push_missing(missing: &mut Vec<String>, field: &str) {
    if !missing.iter().any(|m| m == field) {
        missing.push(field.to_string());
    }
}

/// A JSON string field as an optional value: empty → `None`.
fn str_or_none(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn u64_or_none(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

/// Percent-encode one URL path segment (unreserved set passes) —
/// the same discipline as the GitHub importer in bot_skills.rs.
fn encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn encode_path(path: &str) -> String {
    path.split('/').map(encode_segment).collect::<Vec<_>>().join("/")
}

/// Decode a GitHub contents/readme base64 payload (the API wraps
/// it in newlines). `None` when the payload is not valid base64.
fn decode_b64(content: &str) -> Option<Vec<u8>> {
    let clean: String = content.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD.decode(clean).ok()
}

/// Text excerpts live under these `data` keys; each has a sibling
/// `<key>_truncated` flag the total-cap pass keeps honest.
const TEXT_FIELDS: &[(&str, &str)] = &[
    ("readme", "readme_truncated"),
    ("content", "content_truncated"),
    ("markdown", "markdown_truncated"),
    ("description", "description_truncated"),
];

/// Enforce the package's total text budget: while the excerpts in
/// `data` together exceed [`TOTAL_TEXT_CAP`] characters, cut the
/// longest one by the overflow and flag it truncated.
fn enforce_total_cap(data: &mut Value) {
    loop {
        let mut total = 0usize;
        let mut longest: Option<(&str, &str, usize)> = None;
        for (field, flag) in TEXT_FIELDS {
            if let Some(s) = data.get(*field).and_then(Value::as_str) {
                let n = s.chars().count();
                total += n;
                if longest.map(|(_, _, m)| n > m).unwrap_or(true) && n > 0 {
                    longest = Some((field, flag, n));
                }
            }
        }
        if total <= TOTAL_TEXT_CAP {
            return;
        }
        let Some((field, flag, len)) = longest else {
            return;
        };
        let overflow = total - TOTAL_TEXT_CAP;
        let keep = len.saturating_sub(overflow);
        let cut: String = data[field]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(keep)
            .collect();
        data[field] = Value::String(cut);
        data[flag] = Value::Bool(true);
    }
}

fn envelope(url: &str, kind: &str, mut data: Value, missing: Vec<String>) -> Value {
    enforce_total_cap(&mut data);
    json!({
        "ok": true,
        "url": url,
        "kind": kind,
        "data": data,
        "missing": missing,
    })
}

// ---------------------------------------------------------------------------
// The tool
// ---------------------------------------------------------------------------

pub struct LinkInspect {
    github_api_base: String,
    fetcher: Arc<dyn LinkFetcher>,
}

impl LinkInspect {
    pub fn new() -> Self {
        Self {
            github_api_base: GITHUB_API_BASE.to_string(),
            fetcher: Arc::new(SharedFetcher),
        }
    }

    /// Test constructor: a scripted fetcher plus an API base —
    /// the seam the offline branch tests drive.
    #[cfg(test)]
    pub(crate) fn with_parts(github_api_base: String, fetcher: Arc<dyn LinkFetcher>) -> Self {
        Self {
            github_api_base,
            fetcher,
        }
    }

    fn github_headers() -> HashMap<String, String> {
        HashMap::from([
            ("Accept".to_string(), "application/vnd.github+json".to_string()),
            ("X-GitHub-Api-Version".to_string(), "2022-11-28".to_string()),
            (
                "User-Agent".to_string(),
                "dias-core-tools/0.1 (+https://github.com/TheOwlOps/Dias)".to_string(),
            ),
        ])
    }

    /// One GitHub API GET as (status, JSON body). A non-JSON body
    /// degrades to `Null` — the status still carries the meaning.
    async fn gh_get(&self, url: &str, timeout: u64) -> Result<(u16, Value), ToolError> {
        let fetched = self
            .fetcher
            .get_text(url, &Self::github_headers(), timeout)
            .await?;
        let body = serde_json::from_str::<Value>(&fetched.body).unwrap_or(Value::Null);
        Ok((fetched.status, body))
    }

    fn repo_api_url(&self, owner: &str, repo: &str) -> String {
        format!(
            "{}/repos/{}/{}",
            self.github_api_base.trim_end_matches('/'),
            encode_segment(owner),
            encode_segment(repo)
        )
    }

    /// Fetch the repo object or fail honestly: 404 means the repo
    /// is private or does not exist — GitHub does not distinguish,
    /// and neither do we.
    async fn fetch_repo(
        &self,
        owner: &str,
        repo: &str,
        timeout: u64,
    ) -> Result<Value, ToolError> {
        let (status, body) = self.gh_get(&self.repo_api_url(owner, repo), timeout).await?;
        if status == 404 {
            return Err(ToolError::NotFound(format!(
                "GitHub repository {owner}/{repo} was not found — it may be private or may not exist"
            )));
        }
        if !(200..300).contains(&status) {
            let detail = body
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("no detail from GitHub");
            return Err(ToolError::Http(format!(
                "GitHub API returned status {status} for {owner}/{repo}: {detail}"
            )));
        }
        Ok(body)
    }

    // -- github_repo ---------------------------------------------------

    async fn inspect_github_repo(
        &self,
        url: &str,
        owner: &str,
        repo: &str,
        timeout: u64,
    ) -> Result<Value, ToolError> {
        let repo_json = self.fetch_repo(owner, repo, timeout).await?;
        let mut missing: Vec<String> = Vec::new();
        let mut data = repo_metadata(&repo_json, &mut missing);

        // Language breakdown (bytes per language, largest first).
        let lang_url = format!("{}/languages", self.repo_api_url(owner, repo));
        match self.gh_get(&lang_url, timeout).await {
            Ok((status, body)) if (200..300).contains(&status) && body.is_object() => {
                let mut pairs: Vec<(String, u64)> = body
                    .as_object()
                    .map(|m| {
                        m.iter()
                            .filter_map(|(k, v)| v.as_u64().map(|n| (k.clone(), n)))
                            .collect()
                    })
                    .unwrap_or_default();
                pairs.sort_by(|a, b| b.1.cmp(&a.1));
                if pairs.is_empty() {
                    data["languages"] = Value::Null;
                    push_missing(&mut missing, "languages");
                } else {
                    data["languages"] = Value::Object(
                        pairs
                            .into_iter()
                            .take(20)
                            .map(|(k, n)| (k, Value::from(n)))
                            .collect(),
                    );
                }
            }
            _ => {
                data["languages"] = Value::Null;
                push_missing(&mut missing, "languages");
            }
        }

        // Top-level tree of the default branch (one level, capped).
        let default_branch = str_or_none(&repo_json, "default_branch");
        match default_branch.as_deref() {
            Some(branch) => {
                let tree_url = format!(
                    "{}/git/trees/{}",
                    self.repo_api_url(owner, repo),
                    encode_segment(branch)
                );
                match self.gh_get(&tree_url, timeout).await {
                    Ok((status, body)) if (200..300).contains(&status) => {
                        let entries = body.get("tree").and_then(Value::as_array);
                        match entries {
                            Some(entries) => {
                                let cut = entries.len() > TREE_CAP;
                                data["tree"] = Value::Array(
                                    entries
                                        .iter()
                                        .take(TREE_CAP)
                                        .map(|e| {
                                            json!({
                                                "path": e.get("path").cloned().unwrap_or(Value::Null),
                                                "type": e.get("type").cloned().unwrap_or(Value::Null),
                                            })
                                        })
                                        .collect(),
                                );
                                data["tree_truncated"] = Value::Bool(
                                    cut || body
                                        .get("truncated")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false),
                                );
                            }
                            None => {
                                data["tree"] = Value::Null;
                                push_missing(&mut missing, "tree");
                            }
                        }
                    }
                    _ => {
                        data["tree"] = Value::Null;
                        push_missing(&mut missing, "tree");
                    }
                }
            }
            None => {
                data["tree"] = Value::Null;
                push_missing(&mut missing, "tree");
            }
        }

        // README excerpt (the readme endpoint answers 404 when the
        // repo has none — a missing field, not a failure).
        let readme_url = format!("{}/readme", self.repo_api_url(owner, repo));
        match self.gh_get(&readme_url, timeout).await {
            Ok((status, body)) if (200..300).contains(&status) => {
                let text = body
                    .get("content")
                    .and_then(Value::as_str)
                    .and_then(decode_b64)
                    .and_then(|bytes| String::from_utf8(bytes).ok());
                match text {
                    Some(text) => {
                        let (excerpt, cut) = truncate_chars(&text, README_CAP);
                        data["readme"] = Value::String(excerpt);
                        data["readme_truncated"] = Value::Bool(cut);
                    }
                    None => {
                        data["readme"] = Value::Null;
                        push_missing(&mut missing, "readme");
                    }
                }
            }
            _ => {
                data["readme"] = Value::Null;
                push_missing(&mut missing, "readme");
            }
        }

        let mut out = envelope(url, "github_repo", data, missing);
        out["repo"] = json!(format!("{owner}/{repo}"));
        Ok(out)
    }

    // -- github_file ---------------------------------------------------

    async fn inspect_github_file(
        &self,
        url: &str,
        owner: &str,
        repo: &str,
        git_ref: Option<&str>,
        path: &str,
        timeout: u64,
    ) -> Result<Value, ToolError> {
        let repo_json = self.fetch_repo(owner, repo, timeout).await?;
        let mut missing: Vec<String> = Vec::new();
        let mut repo_missing: Vec<String> = Vec::new();
        let repo_light = repo_metadata(&repo_json, &mut repo_missing);
        // The light block only carries the headline fields; keep
        // the missing bookkeeping to the file's own fields plus
        // whatever the repo block itself could not supply.
        for f in repo_missing {
            push_missing(&mut missing, &f);
        }

        let mut data = json!({
            "repo": repo_light,
            "path": if path.is_empty() { Value::Null } else { json!(path) },
            "ref": git_ref.map(|r| json!(r)).unwrap_or(Value::Null),
        });
        if git_ref.is_none() {
            push_missing(&mut missing, "ref");
        }

        if path.is_empty() {
            // A /tree/<ref> URL with no path: list that ref's root.
            let branch = git_ref
                .map(str::to_string)
                .or_else(|| str_or_none(&repo_json, "default_branch"));
            match branch.as_deref() {
                Some(branch) => {
                    let tree_url = format!(
                        "{}/git/trees/{}",
                        self.repo_api_url(owner, repo),
                        encode_segment(branch)
                    );
                    match self.gh_get(&tree_url, timeout).await {
                        Ok((status, body)) if (200..300).contains(&status) => {
                            let entries = body
                                .get("tree")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            let cut = entries.len() > TREE_CAP;
                            data["entry_type"] = json!("dir");
                            data["entries"] = Value::Array(
                                entries
                                    .iter()
                                    .take(TREE_CAP)
                                    .map(|e| {
                                        json!({
                                            "path": e.get("path").cloned().unwrap_or(Value::Null),
                                            "type": e.get("type").cloned().unwrap_or(Value::Null),
                                        })
                                    })
                                    .collect(),
                            );
                            data["entries_truncated"] = Value::Bool(cut);
                        }
                        _ => {
                            data["entry_type"] = Value::Null;
                            push_missing(&mut missing, "entries");
                        }
                    }
                }
                None => {
                    data["entry_type"] = Value::Null;
                    push_missing(&mut missing, "entries");
                }
            }
            let mut out = envelope(url, "github_file", data, missing);
            out["repo"] = json!(format!("{owner}/{repo}"));
            out["path"] = Value::Null;
            out["ref"] = git_ref.map(|r| json!(r)).unwrap_or(Value::Null);
            return Ok(out);
        }

        let mut contents_url = format!(
            "{}/contents/{}",
            self.repo_api_url(owner, repo),
            encode_path(path)
        );
        if let Some(r) = git_ref {
            contents_url.push_str(&format!("?ref={}", encode_segment(r)));
        }
        let (status, body) = self.gh_get(&contents_url, timeout).await?;
        if status == 404 {
            return Err(ToolError::NotFound(format!(
                "GitHub path '{path}' was not found in {owner}/{repo} at ref {}",
                git_ref.unwrap_or("(default branch)")
            )));
        }
        if !(200..300).contains(&status) {
            let detail = body
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("no detail from GitHub");
            return Err(ToolError::Http(format!(
                "GitHub API returned status {status} for '{path}' in {owner}/{repo}: {detail}"
            )));
        }

        let entry_type = str_or_none(&body, "type").unwrap_or_default();
        data["entry_type"] = json!(entry_type);
        data["size"] = body.get("size").cloned().unwrap_or(Value::Null);
        data["encoding"] = body.get("encoding").cloned().unwrap_or(Value::Null);

        if entry_type == "dir" {
            let entries = body.as_array().cloned().unwrap_or_default();
            let cut = entries.len() > TREE_CAP;
            data["entries"] = Value::Array(
                entries
                    .iter()
                    .take(TREE_CAP)
                    .map(|e| {
                        json!({
                            "name": e.get("name").cloned().unwrap_or(Value::Null),
                            "path": e.get("path").cloned().unwrap_or(Value::Null),
                            "type": e.get("type").cloned().unwrap_or(Value::Null),
                            "size": e.get("size").cloned().unwrap_or(Value::Null),
                        })
                    })
                    .collect(),
            );
            data["entries_truncated"] = Value::Bool(cut);
        } else if entry_type == "file" {
            let decoded = body
                .get("content")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .and_then(decode_b64);
            match decoded {
                Some(bytes) => match String::from_utf8(bytes) {
                    Ok(text) if !text.contains('\0') => {
                        let (excerpt, cut) = truncate_chars(&text, FILE_CONTENT_CAP);
                        data["content"] = Value::String(excerpt);
                        data["content_truncated"] = Value::Bool(cut);
                    }
                    _ => {
                        // Binary or non-UTF-8: metadata only, said plainly.
                        data["content"] = Value::Null;
                        data["content_truncated"] = Value::Bool(false);
                        data["content_note"] = json!(
                            "file content is binary or not valid UTF-8 text, so no excerpt was collected"
                        );
                        push_missing(&mut missing, "content");
                    }
                },
                None => {
                    // The contents API withholds `content` for
                    // files over ~1 MB — metadata only, said plainly.
                    data["content"] = Value::Null;
                    data["content_truncated"] = Value::Bool(false);
                    data["content_note"] = json!(
                        "the GitHub API returned no content payload for this file (files over about 1 MB are metadata-only there), so no excerpt was collected"
                    );
                    push_missing(&mut missing, "content");
                }
            }
        } else {
            push_missing(&mut missing, "content");
        }

        let mut out = envelope(url, "github_file", data, missing);
        out["repo"] = json!(format!("{owner}/{repo}"));
        out["path"] = json!(path);
        out["ref"] = git_ref.map(|r| json!(r)).unwrap_or(Value::Null);
        Ok(out)
    }

    // -- youtube_video ---------------------------------------------------

    async fn inspect_youtube(
        &self,
        url: &str,
        video_id: &str,
        timeout: u64,
    ) -> Result<Value, ToolError> {
        // Reuse the existing keyless machinery wholesale: the
        // `youtube_video` tool already handles the player route
        // and its oEmbed fallback, and reports refusals honestly.
        let tool_out = super::youtube::YoutubeVideo
            .execute(json!({"video": video_id, "timeout": timeout}))
            .await
            .map_err(|e| {
                ToolError::Other(format!(
                    "YouTube metadata unavailable for video {video_id}: {e}"
                ))
            })?;
        let mut missing: Vec<String> = Vec::new();
        let data = youtube_evidence(&tool_out, &mut missing);
        let mut out = envelope(url, "youtube_video", data, missing);
        out["video_id"] = json!(video_id);
        Ok(out)
    }

    // -- web_page --------------------------------------------------------

    async fn inspect_web_page(&self, url: &str, timeout: u64) -> Result<Value, ToolError> {
        let fetched = self
            .fetcher
            .get_text(url, &HashMap::new(), timeout)
            .await?;
        let status = fetched.status;

        // A refusal is a wall: report it the way web_scrape does
        // (challenge flag + an honest sentence), never as content.
        if status == 401 || status == 403 {
            let out = json!({
                "ok": false,
                "url": url,
                "kind": "web_page",
                "error": format!(
                    "the site refused the plain fetch with status {status} (possible bot wall); no page content was collected"
                ),
                "data": {
                    "status": status,
                    "final_url": fetched.final_url,
                    "challenge": true,
                    "title": Value::Null,
                    "description": Value::Null,
                    "markdown": Value::Null,
                },
                "missing": ["title", "description", "content"],
            });
            return Ok(out);
        }
        if !(200..300).contains(&status) {
            return Err(ToolError::Http(format!(
                "fetch returned status {status} for {url}"
            )));
        }

        let is_html = fetched
            .headers
            .get("content-type")
            .map(|ct| ct.contains("html"))
            .unwrap_or(true);
        let (title, description) = if is_html {
            super::scrape::page_metadata(&fetched.body)
        } else {
            (String::new(), String::new())
        };
        let markdown_full = if is_html {
            super::scrape::html_to_markdown(&fetched.body, &fetched.final_url, true)
        } else {
            fetched.body.clone()
        };

        // A 2xx wall / JavaScript shell: the static conversion is
        // not the page. Report the challenge shape instead of
        // presenting shell text as content (no browser escalation
        // here — this tool is the cheap evidence pass, and the
        // wall is itself the honest finding).
        if is_html && super::web::fetch_looks_walled(status, &fetched.body, markdown_full.chars().count()) {
            return Ok(json!({
                "ok": false,
                "url": url,
                "kind": "web_page",
                "error": "the page looks like a bot wall or JavaScript shell, so the static fetch could not read its content; no page content was collected",
                "data": {
                    "status": status,
                    "final_url": fetched.final_url,
                    "challenge": true,
                    "title": if title.is_empty() { Value::Null } else { json!(title) },
                    "description": Value::Null,
                    "markdown": Value::Null,
                },
                "missing": ["description", "content"],
            }));
        }

        let mut missing: Vec<String> = Vec::new();
        let mut data = json!({
            "status": status,
            "final_url": fetched.final_url,
            "challenge": false,
        });
        if title.is_empty() {
            data["title"] = Value::Null;
            push_missing(&mut missing, "title");
        } else {
            data["title"] = json!(title);
        }
        if description.is_empty() {
            data["description"] = Value::Null;
            push_missing(&mut missing, "description");
        } else {
            let (desc, cut) = truncate_chars(&description, SHORT_DESC_CAP);
            data["description"] = Value::String(desc);
            data["description_truncated"] = Value::Bool(cut);
        }
        if markdown_full.trim().is_empty() {
            data["markdown"] = Value::Null;
            push_missing(&mut missing, "content");
        } else {
            let (md, cut) = truncate_chars(&markdown_full, WEB_MARKDOWN_CAP);
            data["markdown"] = Value::String(md);
            data["markdown_truncated"] = Value::Bool(cut || fetched.truncated);
        }
        Ok(envelope(url, "web_page", data, missing))
    }
}

impl Default for LinkInspect {
    fn default() -> Self {
        Self::new()
    }
}

/// The repo metadata block shared by the repo and file branches.
/// Unavailable fields stay `null` and are named in `missing`.
fn repo_metadata(repo: &Value, missing: &mut Vec<String>) -> Value {
    let mut data = json!({});
    match str_or_none(repo, "full_name") {
        Some(v) => data["full_name"] = json!(v),
        None => {
            data["full_name"] = Value::Null;
            push_missing(missing, "full_name");
        }
    }
    match str_or_none(repo, "description") {
        Some(v) => {
            let (desc, cut) = truncate_chars(&v, SHORT_DESC_CAP);
            data["description"] = Value::String(desc);
            data["description_truncated"] = Value::Bool(cut);
        }
        None => {
            data["description"] = Value::Null;
            push_missing(missing, "description");
        }
    }
    data["html_url"] = repo.get("html_url").cloned().unwrap_or(Value::Null);
    for (field, key) in [
        ("stars", "stargazers_count"),
        ("forks", "forks_count"),
        ("watchers", "watchers_count"),
    ] {
        match u64_or_none(repo, key) {
            Some(n) => data[field] = json!(n),
            None => {
                data[field] = Value::Null;
                push_missing(missing, field);
            }
        }
    }
    match str_or_none(repo, "language") {
        Some(v) => data["primary_language"] = json!(v),
        None => {
            data["primary_language"] = Value::Null;
            push_missing(missing, "primary_language");
        }
    }
    // License: an absent block or NOASSERTION means GitHub could
    // not identify one — reported as missing, never guessed.
    let license = repo.get("license").filter(|l| !l.is_null());
    let spdx = license
        .and_then(|l| l.get("spdx_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && *s != "NOASSERTION");
    match (license, spdx) {
        (Some(l), Some(spdx)) => {
            data["license"] = json!({
                "spdx_id": spdx,
                "name": l.get("name").cloned().unwrap_or(Value::Null),
            });
        }
        _ => {
            data["license"] = Value::Null;
            push_missing(missing, "license");
        }
    }
    data["topics"] = repo.get("topics").cloned().unwrap_or(json!([]));
    for field in ["created_at", "pushed_at", "default_branch"] {
        match str_or_none(repo, field) {
            Some(v) => data[field] = json!(v),
            None => {
                data[field] = Value::Null;
                push_missing(missing, field);
            }
        }
    }
    // The cheapest honest "latest activity" signal is the repo
    // object's own pushed_at — named explicitly so nobody reads
    // it as a commit timestamp.
    data["latest_activity"] = match str_or_none(repo, "pushed_at") {
        Some(at) => json!({"field": "pushed_at", "at": at}),
        None => Value::Null,
    };
    data["archived"] = repo.get("archived").cloned().unwrap_or(Value::Null);
    data["fork"] = repo.get("fork").cloned().unwrap_or(Value::Null);
    data
}

/// Shape one `youtube_video` tool result into link_inspect
/// evidence: description capped tighter here, absent fields
/// named in `missing` (the oEmbed fallback carries no duration
/// or view count, and that gap must stay visible).
pub(crate) fn youtube_evidence(tool_out: &Value, missing: &mut Vec<String>) -> Value {
    let mut data = json!({
        "video_id": tool_out.get("video_id").cloned().unwrap_or(Value::Null),
        "url": tool_out.get("url").cloned().unwrap_or(Value::Null),
        "source": tool_out.get("source").cloned().unwrap_or(Value::Null),
    });
    for field in ["title", "channel"] {
        match str_or_none(tool_out, field) {
            Some(v) => data[field] = json!(v),
            None => {
                data[field] = Value::Null;
                push_missing(missing, field);
            }
        }
    }
    match str_or_none(tool_out, "description") {
        Some(v) => {
            let (desc, cut) = truncate_chars(&v, YOUTUBE_DESC_CAP);
            data["description"] = Value::String(desc);
            data["description_truncated"] = Value::Bool(cut);
        }
        None => {
            data["description"] = Value::Null;
            push_missing(missing, "description");
        }
    }
    match str_or_none(tool_out, "duration") {
        Some(v) => data["duration"] = json!(v),
        None => {
            data["duration"] = Value::Null;
            push_missing(missing, "duration");
        }
    }
    data["duration_seconds"] = tool_out
        .get("duration_seconds")
        .cloned()
        .unwrap_or(Value::Null);
    match u64_or_none(tool_out, "view_count") {
        Some(n) => data["view_count"] = json!(n),
        None => {
            data["view_count"] = Value::Null;
            push_missing(missing, "view_count");
        }
    }
    match str_or_none(tool_out, "upload_date") {
        Some(v) => data["upload_date"] = json!(v),
        None => {
            data["upload_date"] = Value::Null;
            push_missing(missing, "upload_date");
        }
    }
    if let Some(note) = str_or_none(tool_out, "note") {
        data["note"] = json!(note);
    }
    data
}

#[async_trait]
impl Tool for LinkInspect {
    fn name(&self) -> &str {
        "link_inspect"
    }
    fn description(&self) -> &str {
        "Collect a structured EVIDENCE package for one URL — facts only, no analysis. \
         The link is classified by shape: a GitHub repo URL returns public GitHub API \
         metadata (description, stars, forks, language breakdown, license, topics, \
         created/pushed dates, archived/fork flags), the top-level file tree and a \
         capped README excerpt; a GitHub blob/tree URL returns light repo metadata \
         plus the file's metadata and a capped text excerpt (binary or oversized \
         files are metadata-only, said plainly); a YouTube video URL returns title, \
         channel, duration, view count and a capped description from Dias's keyless \
         YouTube machinery; any other page returns its title, meta description and \
         main-content Markdown (capped). Fields that could not be collected are null \
         and named in `missing`; every cut excerpt is flagged `truncated`. A private \
         or nonexistent repo is an honest not-found error, and a bot-walled page is \
         reported with `challenge: true` — never bypassed, never presented as content. \
         Use this FIRST whenever the user shares a link and wants it understood or \
         evaluated: inspect, then analyse the evidence (the link-analysis skill \
         describes how). `url` is required."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("url", "string", "The URL to inspect (http/https)"),
                ("timeout", "integer", "Timeout in seconds per request (default 20)"),
            ],
            &["url"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let url = req_str(&args, "url")?;
        if url.trim().is_empty() {
            return Err(ToolError::InvalidArgs("url must not be empty".to_string()));
        }
        let timeout = opt_u64(&args, "timeout", 20).clamp(3, 60);
        match classify(&url)? {
            Classified::GithubRepo { owner, repo } => {
                self.inspect_github_repo(&url, &owner, &repo, timeout).await
            }
            Classified::GithubFile {
                owner,
                repo,
                git_ref,
                path,
            } => {
                self.inspect_github_file(&url, &owner, &repo, git_ref.as_deref(), &path, timeout)
                    .await
            }
            Classified::YoutubeVideo { video_id } => {
                self.inspect_youtube(&url, &video_id, timeout).await
            }
            Classified::WebPage => self.inspect_web_page(&url, timeout).await,
        }
    }
}

#[cfg(test)]
#[path = "link_inspect_tests.rs"]
mod tests;
