use super::*;

const PAGE: &str = r#"<!DOCTYPE html>
<html><head><title>Docs Page</title><meta name="description" content="All the docs">
<style>.x{color:red}</style><script>evil()</script></head>
<body>
<nav><ul><li><a href="/home">Home</a></li></ul></nav>
<main>
<h1>Getting Started</h1>
<p>Welcome to <strong>Boom</strong> docs. Read <a href="/guide/intro">the intro</a> first.</p>
<h2>Steps</h2>
<ol><li>Install the app</li><li>Run <code>boom --help</code></li></ol>
<ul><li>Fast</li><li>Free<ul><li>Forever</li></ul></li></ul>
<pre>fn main() {
    println!("hi");
}</pre>
<blockquote><p>Simplicity is a feature.</p></blockquote>
<table><tr><th>Name</th><th>Stars</th></tr><tr><td>alpha</td><td>1,234</td></tr></table>
</main>
<footer>Copyright nobody</footer>
</body></html>"#;

#[test]
fn markdown_keeps_structure() {
    let md = html_to_markdown(PAGE, "https://docs.example.com/start", true);
    assert!(md.contains("# Getting Started"), "md:\n{md}");
    assert!(md.contains("## Steps"));
    assert!(md.contains("**Boom**"));
    // Relative links resolve against the page URL.
    assert!(md.contains("[the intro](https://docs.example.com/guide/intro)"));
    assert!(md.contains("1. Install the app"));
    assert!(md.contains("2. Run `boom --help`"));
    assert!(md.contains("- Fast"));
    assert!(md.contains("  - Forever"), "nested list:\n{md}");
    assert!(md.contains("```\nfn main()"));
    assert!(md.contains("> Simplicity is a feature."));
    assert!(md.contains("| Name | Stars |"));
    assert!(md.contains("|---|---|"));
    assert!(md.contains("| alpha | 1,234 |"));
}

#[test]
fn markdown_drops_boilerplate_and_scripts() {
    let md = html_to_markdown(PAGE, "https://docs.example.com/start", true);
    assert!(!md.contains("evil()"), "script leaked:\n{md}");
    assert!(!md.contains("color:red"), "style leaked:\n{md}");
    // only_main keeps the <main> region: nav + footer are outside it.
    assert!(!md.contains("Copyright nobody"), "footer leaked:\n{md}");
    assert!(!md.contains("[Home]"), "nav leaked:\n{md}");
}

#[test]
fn metadata_extracted() {
    let (title, desc) = page_metadata(PAGE);
    assert_eq!(title, "Docs Page");
    assert_eq!(desc, "All the docs");
}

#[test]
fn resolve_url_cases() {
    let base = "https://ex.com/a/b/page.html";
    assert_eq!(resolve_url(base, "https://other.com/x").as_deref(), Some("https://other.com/x"));
    assert_eq!(resolve_url(base, "//cdn.com/x").as_deref(), Some("https://cdn.com/x"));
    assert_eq!(resolve_url(base, "/root").as_deref(), Some("https://ex.com/root"));
    assert_eq!(resolve_url(base, "sibling").as_deref(), Some("https://ex.com/a/b/sibling"));
    assert_eq!(resolve_url(base, "../up").as_deref(), Some("https://ex.com/a/up"));
    assert_eq!(resolve_url(base, "./dot").as_deref(), Some("https://ex.com/a/b/dot"));
    assert_eq!(resolve_url(base, "#frag"), None);
    assert_eq!(resolve_url(base, "mailto:a@b.c"), None);
    assert_eq!(resolve_url(base, "javascript:void(0)"), None);
}

#[test]
fn links_extracted_absolute_and_deduped() {
    let links = extract_links(
        r#"<a href="/a">Alpha</a> <a href="/a">Again</a> <a href="https://x.dev/">X</a>"#,
        "https://ex.com/docs/",
    );
    assert_eq!(links.len(), 2);
    assert_eq!(links[0], ("https://ex.com/a".to_string(), "Alpha".to_string()));
    assert_eq!(links[1].0, "https://x.dev/");
}

// ---------------------------------------------------------------------------
// Benchmark fixtures: article / listing / JS-shell shapes
// ---------------------------------------------------------------------------

/// A boilerplate-heavy article page: nav, promo aside, ad block and
/// footer wrapped around one real <article>.
const ARTICLE: &str = r#"<!DOCTYPE html>
<html><head><title>The Long Read</title><meta name="description" content="A story"></head>
<body>
<header><nav><a href="/">Home</a> <a href="/topics">Topics</a> <a href="/login">Log in</a></nav></header>
<div class="ad-banner"><p>BUY NOW — limited offer, 50% off everything today only!</p></div>
<article>
<h1>The Quiet Return of the Night Train</h1>
<p>For decades the night train was declared dead, killed by cheap flights and faster
highways. Yet across the continent, sleeper routes are quietly reopening, one by one,
as travellers rediscover the pleasure of falling asleep in one country and waking
up in another, with breakfast served somewhere in between.</p>
<p>Operators say bookings from younger passengers have doubled in three years. The
appeal is partly climate arithmetic — a sleeper berth emits a fraction of the carbon
of the equivalent flight — and partly romance: wood panelling, border stops at dawn,
and dining cars where strangers still talk to each other over soup.</p>
<h2>What changed</h2>
<p>New rolling stock helps. So do through-tickets that no longer require three
separate bookings and a prayer. The remaining obstacle is path capacity: night
trains compete for track slots with freight, and freight usually wins.</p>
</article>
<aside class="related"><h3>Related stories</h3><ul>
<li><a href="/r1">Ten beaches you must see</a></li>
<li><a href="/r2">Celebrity buys a boat</a></li></ul></aside>
<footer><p>Copyright 2026 Example News Group. All rights reserved.</p></footer>
</body></html>"#;

#[test]
fn article_fixture_keeps_story_drops_boilerplate() {
    let md = html_to_markdown(ARTICLE, "https://news.example.com/story", true);
    assert!(md.contains("# The Quiet Return of the Night Train"), "md:\n{md}");
    assert!(md.contains("## What changed"));
    assert!(md.contains("sleeper routes are quietly reopening"));
    assert!(md.contains("dining cars where strangers still talk"));
    // Boilerplate that lives outside <article> stays out.
    assert!(!md.contains("BUY NOW"), "ad leaked:\n{md}");
    assert!(!md.contains("Ten beaches"), "related leaked:\n{md}");
    assert!(!md.contains("Celebrity buys a boat"), "related leaked:\n{md}");
    assert!(!md.contains("All rights reserved"), "footer leaked:\n{md}");
    // A healthy article must NOT trip the wall/shell escalation
    // predicate web_scrape shares with web_fetch.
    assert!(
        !crate::tools::web::fetch_looks_walled(200, ARTICLE, md.chars().count()),
        "article wrongly looks walled (md {} chars)",
        md.chars().count()
    );
}

#[test]
fn nav_and_aside_subtrees_are_dropped() {
    // Chrome that lives inside the content region (the Wikipedia
    // shape) must not survive conversion just because region
    // selection kept it.
    let html = r#"<main><nav><ul><li><a href="/x">Menu item</a></li></ul></nav><h1>Real Title</h1><p>Body text here, long enough to matter.</p><aside><p>Sidebar promo</p></aside></main>"#;
    let md = html_to_markdown(html, "https://ex.com/", true);
    assert!(md.contains("# Real Title"), "md:\n{md}");
    assert!(md.contains("Body text here"));
    assert!(!md.contains("Menu item"), "nav leaked:\n{md}");
    assert!(!md.contains("Sidebar promo"), "aside leaked:\n{md}");
}

/// A listing / product-grid page: repeated cards with a heading, a
/// price line and a product image with alt text.
const LISTING: &str = r#"<!DOCTYPE html>
<html><head><title>Shop — Coffee</title></head>
<body><main>
<h1>Coffee beans</h1>
<div class="grid">
<div class="card"><img src="/img/arabica.png" alt="Bag of Arabica beans">
<h3>Highland Arabica</h3><p class="price">$18.00</p><p>Notes of cocoa and plum.</p></div>
<div class="card"><img src="/img/robusta.png" alt="Bag of Robusta beans">
<h3>Lowland Robusta</h3><p class="price">$12.50</p><p>Bold, dark, unapologetic.</p></div>
<div class="card"><img src="/img/blend.png" alt="Bag of house blend beans">
<h3>House Blend</h3><p class="price">$15.00</p><p>The everyday middle way.</p></div>
</div>
</main></body></html>"#;

#[test]
fn listing_fixture_keeps_cards_prices_and_image_alt() {
    let md = html_to_markdown(LISTING, "https://shop.example.com/coffee", true);
    assert!(md.contains("# Coffee beans"), "md:\n{md}");
    assert!(md.contains("Highland Arabica"));
    assert!(md.contains("$18.00"));
    assert!(md.contains("Lowland Robusta"));
    assert!(md.contains("$12.50"));
    assert!(md.contains("House Blend"));
    assert!(md.contains("![Bag of Arabica beans](https://shop.example.com/img/arabica.png)"), "md:\n{md}");
    assert!(md.contains("Notes of cocoa and plum."));
}

/// A JavaScript-shell page: a mount div and a large script bundle,
/// almost no static text — the classic SPA entry document.
fn shell_fixture() -> String {
    // The shell heuristic needs a large script-heavy body (>20 KB,
    // 3+ script tags) — size the fake bundle to clear it honestly.
    let bundle = "var x='lorem ipsum dolor sit amet, consectetur adipiscing elit';".repeat(320);
    format!(
        r#"<!DOCTYPE html>
<html><head><title>Dashboard</title>
<script src="/static/vendor.js"></script>
<script>{bundle}</script>
<script src="/static/app.js"></script>
</head>
<body><div id="root"></div>
<noscript>You need to enable JavaScript to run this app.</noscript>
</body></html>"#
    )
}

#[test]
fn js_shell_fixture_is_thin_and_trips_escalation() {
    let shell = shell_fixture();
    let md = html_to_markdown(&shell, "https://app.example.com/", true);
    assert!(
        md.chars().count() < 200,
        "shell markdown should be thin, got {} chars:\n{md}",
        md.chars().count()
    );
    // This is exactly the decision web_scrape makes before it
    // escalates to the browser: walled/shell predicate must fire.
    assert!(
        crate::tools::web::fetch_looks_walled(200, &shell, md.chars().count()),
        "shell page must trip the escalation predicate"
    );
    // And the wall-status branch: 401/403 always count as walled.
    assert!(crate::tools::web::fetch_looks_walled(403, "", 0));
}

#[tokio::test]
#[ignore = "online: scrapes a live page"]
async fn scrape_live_example() {
    let out = WebScrape
        .execute(serde_json::json!({ "url": "https://example.com" }))
        .await
        .expect("scrape example.com");
    assert_eq!(out["title"], "Example Domain");
    let md = out["markdown"].as_str().unwrap();
    // The live page today is a single explanatory paragraph (no h1).
    assert!(md.contains("documentation examples"), "markdown:\n{md}");
    assert!(!md.contains("<p>"), "raw html leaked:\n{md}");
}

/// Live-sample evidence run: scrapes a small set of public pages
/// and writes each Markdown output to `$WEB_SCRAPE_SAMPLE_DIR`
/// (plus a `summary.json` with per-page verdicts) for the upgrade
/// report. Run manually:
/// `WEB_SCRAPE_SAMPLE_DIR=<dir> cargo test -p boom-core --lib scrape_live_samples -- --ignored --nocapture`
#[tokio::test]
#[ignore = "online: live sample evidence for the web-scrape report"]
async fn scrape_live_samples() {
    let dir = std::env::var("WEB_SCRAPE_SAMPLE_DIR")
        .unwrap_or_else(|_| "/tmp/web-scrape-samples".to_string());
    std::fs::create_dir_all(&dir).expect("sample dir");
    // (slug, url, phrase the conversion must contain)
    let cases: &[(&str, &str, &str)] = &[
        ("example-com", "https://example.com", "documentation examples"),
        ("wikipedia-sleeper-train", "https://en.wikipedia.org/wiki/Sleeper_train", "sleeper"),
        ("python-docs-json", "https://docs.python.org/3/library/json.html", "JavaScript Object Notation"),
        ("rfc9110", "https://www.rfc-editor.org/rfc/rfc9110.html", "HTTP Semantics"),
    ];
    let mut summary = Vec::new();
    for (slug, url, needle) in cases {
        let started = std::time::Instant::now();
        let out = WebScrape
            .execute(serde_json::json!({ "url": url, "timeout": 30 }))
            .await;
        let elapsed_ms = started.elapsed().as_millis();
        match out {
            Ok(v) => {
                let md = v["markdown"].as_str().unwrap_or_default();
                let found = md.to_lowercase().contains(&needle.to_lowercase());
                std::fs::write(format!("{dir}/{slug}.md"), md).expect("write sample");
                summary.push(serde_json::json!({
                    "slug": slug,
                    "url": url,
                    "ok": true,
                    "title": v["title"],
                    "via": v["via"].as_str().unwrap_or("static"),
                    "challenge": v["challenge"].as_bool().unwrap_or(false),
                    "markdown_chars": md.chars().count(),
                    "needle_found": found,
                    "elapsed_ms": elapsed_ms,
                }));
                assert!(found, "{url}: needle '{needle}' not in markdown ({} chars)", md.chars().count());
            }
            Err(e) => {
                summary.push(serde_json::json!({
                    "slug": slug,
                    "url": url,
                    "ok": false,
                    "error": e.to_string(),
                    "elapsed_ms": elapsed_ms,
                }));
                panic!("{url}: scrape failed: {e}");
            }
        }
    }
    std::fs::write(
        format!("{dir}/summary.json"),
        serde_json::to_string_pretty(&summary).unwrap(),
    )
    .expect("write summary");
}
