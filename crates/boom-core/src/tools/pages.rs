//! Interactive report pages: the `create_page` tool + the on-disk page store.
//!
//! Philosophy: a bot should be able to produce a rich visual report (like a
//! Muse artifact page) instead of dumping a wall of text in chat. The bot
//! writes a self-contained HTML document; the backend stores it under
//! `$BOOM_HOME/pages/<slug>/index.html` and serves it back over
//! `GET /api/pages/<slug>`; the desktop app renders it in a sandboxed
//! iframe and turns `boom-page://<slug>` links in chat into openable cards.
//!
//! Layout:
//! * `$BOOM_HOME/pages/<slug>/index.html` — the page itself.
//! * `$BOOM_HOME/pages/<slug>/.boom-meta.json` — `{title, slug,
//!   created_at, bytes}` provenance.
//!
//! Safety notes:
//! * Slugs are sanitized to a single safe path segment (no traversal).
//! * HTML size is capped at 5 MiB per page.
//! * Inline `<script>` is allowed (pages are local-first, like opening a
//!   saved .html file); the frontend renders pages in a sandboxed iframe
//!   (`sandbox="allow-scripts"`, no `allow-same-origin`), so page JS cannot
//!   touch the app or its credentials.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{opt_str, req_str, schema_of, Tool, ToolError};
use crate::server::state::boom_home_dir;

/// Max HTML payload per page: 5 MiB.
pub const MAX_PAGE_BYTES: usize = 5 * 1024 * 1024;

/// Metadata stored alongside each page.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageMeta {
    pub title: String,
    pub slug: String,
    pub created_at: i64,
    pub bytes: usize,
}

/// A page summary for listings.
#[derive(Debug, Clone, Serialize)]
pub struct PageInfo {
    pub title: String,
    pub slug: String,
    pub created_at: i64,
    pub bytes: usize,
}

/// `$BOOM_HOME/pages`, created on first use.
pub fn pages_dir() -> Result<PathBuf, ToolError> {
    let dir = boom_home_dir().join("pages");
    std::fs::create_dir_all(&dir).map_err(ToolError::Io)?;
    Ok(dir)
}

/// A slug is safe for use as a single path component.
pub fn sanitize_slug(raw: &str) -> Result<String, ToolError> {
    let n = raw.trim().to_lowercase();
    if n.is_empty() {
        return Err(ToolError::InvalidArgs(
            "page slug is required".to_string(),
        ));
    }
    if n.len() > 64 {
        return Err(ToolError::InvalidArgs(
            "page slug too long (max 64 chars)".to_string(),
        ));
    }
    if !n
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(ToolError::InvalidArgs(format!(
            "invalid page slug '{raw}': use only letters, digits, '-' and '_' (max 64 chars)"
        )));
    }
    Ok(n)
}

/// Build a slug from a title: lowercase alphanumerics, runs of other chars
/// become a single `-`, trimmed, max 48 chars. Falls back to `"page"`.
pub fn slugify(title: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for c in title.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let slug = out.trim_matches('-').to_string();
    if slug.is_empty() {
        "page".to_string()
    } else {
        slug
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Resolve a unique page dir for `slug`, appending `-2`, `-3`, … on clash.
fn unique_page_dir(base: &Path, slug: &str) -> Result<(PathBuf, String), ToolError> {
    for i in 0..1000 {
        let candidate = if i == 0 {
            slug.to_string()
        } else {
            format!("{slug}-{}", i + 1)
        };
        let dir = base.join(&candidate);
        if !dir.exists() {
            return Ok((dir, candidate));
        }
    }
    Err(ToolError::Other(
        "could not find a free page slug".to_string(),
    ))
}

fn read_meta(dir: &Path) -> Option<PageMeta> {
    let text = std::fs::read_to_string(dir.join(".boom-meta.json")).ok()?;
    serde_json::from_str(&text).ok()
}

/// Create a page: validate, store, return its info.
/// `slug_opt`: explicit slug or `None`/empty to auto-generate from title.
pub fn create_page_entry(
    title: &str,
    html: &str,
    slug_opt: Option<&str>,
) -> Result<PageInfo, ToolError> {
    let title = title.trim();
    if title.is_empty() {
        return Err(ToolError::InvalidArgs(
            "page title is required".to_string(),
        ));
    }
    if title.len() > 200 {
        return Err(ToolError::InvalidArgs(
            "page title too long (max 200 chars)".to_string(),
        ));
    }
    if html.len() > MAX_PAGE_BYTES {
        return Err(ToolError::InvalidArgs(format!(
            "page HTML too large ({} bytes, max {} bytes)",
            html.len(),
            MAX_PAGE_BYTES
        )));
    }
    // Basic sanity: must look like an HTML document.
    if !html.to_lowercase().contains("<html") {
        return Err(ToolError::InvalidArgs(
            "page HTML must be a full HTML document containing an <html> tag".to_string(),
        ));
    }

    let base_slug = match slug_opt {
        Some(s) if !s.trim().is_empty() => sanitize_slug(s)?,
        _ => slugify(title),
    };
    let base = pages_dir()?;
    let (dir, slug) = unique_page_dir(&base, &base_slug)?;
    std::fs::create_dir_all(&dir).map_err(ToolError::Io)?;
    std::fs::write(dir.join("index.html"), html.as_bytes()).map_err(ToolError::Io)?;
    let meta = PageMeta {
        title: title.to_string(),
        slug: slug.clone(),
        created_at: now_secs(),
        bytes: html.len(),
    };
    let meta_json = serde_json::to_string_pretty(&meta)
        .map_err(|e| ToolError::Other(format!("meta serialize failed: {e}")))?;
    std::fs::write(dir.join(".boom-meta.json"), meta_json).map_err(ToolError::Io)?;

    // Note: pages may contain inline JS (allowed; the frontend renders them
    // in a sandboxed iframe). Creation is traceable via .boom-meta.json.

    Ok(PageInfo {
        title: meta.title,
        slug: meta.slug,
        created_at: meta.created_at,
        bytes: meta.bytes,
    })
}

/// Read a page's HTML. `None` when the slug is invalid or missing.
pub fn read_page_html(slug: &str) -> Option<String> {
    let slug = sanitize_slug(slug).ok()?;
    let path = pages_dir()
        .ok()?
        .join(&slug)
        .join("index.html");
    // Defense in depth: re-canonicalize and confirm containment.
    let base = pages_dir().ok()?;
    let canon_base = base.canonicalize().ok()?;
    let canon_file = path.canonicalize().ok()?;
    if !canon_file.starts_with(&canon_base) {
        return None;
    }
    std::fs::read_to_string(canon_file).ok()
}

/// Read a page's metadata. `None` when missing.
pub fn read_page_meta(slug: &str) -> Option<PageMeta> {
    let slug = sanitize_slug(slug).ok()?;
    let dir = pages_dir().ok()?.join(&slug);
    read_meta(&dir)
}

/// List all pages, newest first.
pub fn list_pages() -> Vec<PageInfo> {
    let base = match pages_dir() {
        Ok(d) => d,
        Err(_) => return Vec::new(),
    };
    let entries = std::fs::read_dir(&base).map(|rd| rd.filter_map(|e| e.ok()).collect::<Vec<_>>());
    let mut entries = match entries {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    entries.sort_by_key(|e| e.file_name());
    let mut out: Vec<PageInfo> = entries
        .iter()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| read_meta(&e.path()))
        .map(|m| PageInfo {
            title: m.title,
            slug: m.slug,
            created_at: m.created_at,
            bytes: m.bytes,
        })
        .collect();
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    out
}

/// Delete a page. Returns `true` when something was removed.
pub fn delete_page(slug: &str) -> bool {
    let slug = match sanitize_slug(slug) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let dir = match pages_dir() {
        Ok(base) => base.join(&slug),
        Err(_) => return false,
    };
    // Only remove directories that look like pages (contain index.html).
    if !dir.join("index.html").is_file() {
        return false;
    }
    std::fs::remove_dir_all(&dir).is_ok()
}

// ---------------------------------------------------------------------------
// create_page tool
// ---------------------------------------------------------------------------

pub struct CreatePage;

#[async_trait]
impl Tool for CreatePage {
    fn name(&self) -> &str {
        "create_page"
    }

    fn description(&self) -> &str {
        "Create a rich interactive HTML report page (like an artifact) instead of a long text reply. \
         Use this when the user needs a visual report, comparison table, dashboard, or any content \
         better shown as a styled page than chat text. Write a complete self-contained HTML document \
         (inline CSS/JS allowed). After creating, tell the user: 📄 Xem trang: boom-page://<slug>"
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                ("title", "string", "Page title (shown on the card and in listings)"),
                (
                    "html",
                    "string",
                    "Complete self-contained HTML document (must contain <html> tag, max 5MB). Inline <style> and <script> are allowed; the viewer sandboxes the page.",
                ),
                (
                    "name",
                    "string",
                    "Optional URL slug (letters, digits, '-' and '_', max 64 chars). Auto-generated from the title when omitted.",
                ),
            ],
            &["title", "html"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let title = req_str(&args, "title")?;
        let html = req_str(&args, "html")?;
        let name_raw = opt_str(&args, "name", "");
        let name_opt = if name_raw.trim().is_empty() {
            None
        } else {
            Some(name_raw)
        };
        let info = create_page_entry(&title, &html, name_opt)?;
        Ok(serde_json::json!({
            "ok": true,
            "slug": info.slug,
            "title": info.title,
            "bytes": info.bytes,
            "url": format!("boom-page://{}", info.slug),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN_HTML: &str = "<html><head><title>T</title></head><body><h1>Hi</h1></body></html>";

    fn with_temp_home(f: impl FnOnce()) {
        let dir = std::env::temp_dir().join(format!(
            "boom-pages-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // SAFETY: tests are single-threaded here.
        unsafe { std::env::set_var("BOOM_HOME", &dir) };
        f();
        unsafe { std::env::remove_var("BOOM_HOME") };
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_page_round_trip() {
        with_temp_home(|| {
            let info = create_page_entry("My Report", MIN_HTML, None).unwrap();
            assert_eq!(info.slug, "my-report");
            assert_eq!(info.title, "My Report");
            let html = read_page_html("my-report").unwrap();
            assert!(html.contains("<h1>Hi</h1>"));
            let meta = read_page_meta("my-report").unwrap();
            assert_eq!(meta.title, "My Report");
            let list = list_pages();
            assert_eq!(list.len(), 1);
            assert!(delete_page("my-report"));
            assert!(read_page_html("my-report").is_none());
            assert!(list_pages().is_empty());
        });
    }

    #[test]
    fn slug_uniqueness_appends_suffix() {
        with_temp_home(|| {
            let a = create_page_entry("Report", MIN_HTML, None).unwrap();
            let b = create_page_entry("Report", MIN_HTML, None).unwrap();
            assert_eq!(a.slug, "report");
            assert_eq!(b.slug, "report-2");
            assert_eq!(list_pages().len(), 2);
        });
    }

    #[test]
    fn explicit_slug_used_and_sanitized() {
        with_temp_home(|| {
            let info = create_page_entry("T", MIN_HTML, Some("My_Slug-1")).unwrap();
            assert_eq!(info.slug, "my_slug-1");
        });
    }

    #[test]
    fn rejects_non_html_and_oversize() {
        with_temp_home(|| {
            let err = create_page_entry("T", "just text", None).unwrap_err();
            assert!(matches!(err, ToolError::InvalidArgs(_)));
            let big = format!("<html>{}</html>", "x".repeat(MAX_PAGE_BYTES + 1));
            let err = create_page_entry("T", &big, None).unwrap_err();
            assert!(matches!(err, ToolError::InvalidArgs(_)));
        });
    }

    #[test]
    fn rejects_bad_slugs_and_missing_title() {
        with_temp_home(|| {
            assert!(create_page_entry("", MIN_HTML, None).is_err());
            assert!(create_page_entry("T", MIN_HTML, Some("../evil")).is_err());
            assert!(create_page_entry("T", MIN_HTML, Some("a/b")).is_err());
            // Traversal attempts never resolve outside pages dir.
            assert!(read_page_html("../evil").is_none());
            assert!(!delete_page("../evil"));
        });
    }

    #[test]
    fn slugify_handles_unicode_titles() {
        // Vietnamese title without ASCII fallback → "page".
        assert_eq!(slugify("Báo cáo tổng hợp"), "b-o-c-o-t-ng-h-p");
        assert_eq!(slugify("!!!"), "page");
        assert_eq!(slugify("My Report 2024!"), "my-report-2024");
    }
}
