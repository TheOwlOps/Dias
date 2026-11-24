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

// ---------------------------------------------------------------------------
// PDF path (Scrape v2): detection + bytes → result shaping
// ---------------------------------------------------------------------------

/// Build a tiny valid PDF in memory with lopdf: one page per entry
/// of `pages`, each holding its lines as Tj text in Courier.
fn sample_pdf_bytes(pages: &[&[&str]]) -> Vec<u8> {
    use lopdf::content::{Content, Operation};
    use lopdf::{dictionary, Document, Object, Stream};

    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Courier",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let mut kids = Vec::new();
    for lines in pages {
        let mut ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 14.into()]),
            Operation::new("Td", vec![40.into(), 800.into()]),
        ];
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                ops.push(Operation::new("Td", vec![0.into(), (-20).into()]));
            }
            ops.push(Operation::new("Tj", vec![Object::string_literal(*line)]));
        }
        ops.push(Operation::new("ET", vec![]));
        let content = Content { operations: ops };
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
        });
        kids.push(page_id.into());
    }
    let pages_dict = dictionary! {
        "Type" => "Pages",
        "Kids" => kids,
        "Count" => pages.len() as i64,
        "Resources" => resources_id,
        "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut buf = Vec::new();
    doc.save_to(&mut buf).unwrap();
    buf
}

#[test]
fn pdf_url_detection() {
    assert!(url_path_looks_pdf("https://x.example/paper.pdf"));
    assert!(url_path_looks_pdf("https://x.example/PAPER.PDF"));
    assert!(url_path_looks_pdf("https://x.example/a.pdf?dl=1#page=2"));
    assert!(!url_path_looks_pdf("https://x.example/a.pdfx"));
    assert!(!url_path_looks_pdf("https://x.example/pdf"));
    assert!(!url_path_looks_pdf("https://x.example/a.html?next=b.pdf"));
}

#[test]
fn pdf_result_carries_text_and_metadata() {
    let bytes = sample_pdf_bytes(&[
        &["Annual report page one", "Revenue grew steadily"],
        &["Second page of the report"],
    ]);
    let formats = vec!["markdown".to_string(), "text".to_string()];
    let v = pdf_bytes_result(&bytes, "https://x.example/report.pdf", 200, &formats, 30_000).unwrap();
    assert_eq!(v["via"], "pdf");
    assert_eq!(v["status"], 200);
    assert_eq!(v["pages"], 2);
    assert_eq!(v["pdf_bytes"], bytes.len());
    assert_eq!(v["truncated"], false);
    let md = v["markdown"].as_str().unwrap();
    assert!(md.contains("Annual report page one"), "md: {md}");
    assert!(md.contains("Second page of the report"), "md: {md}");
    assert_eq!(v["text"], v["markdown"]);
}

#[test]
fn pdf_result_truncation_is_reported() {
    let bytes = sample_pdf_bytes(&[&["A fairly long line of PDF text for truncation"]]);
    let formats = vec!["markdown".to_string()];
    let v = pdf_bytes_result(&bytes, "https://x.example/r.pdf", 200, &formats, 10).unwrap();
    assert_eq!(v["truncated"], true);
    assert_eq!(v["markdown"].as_str().unwrap().chars().count(), 10);
    assert!(v["text_chars"].as_u64().unwrap() > 10);
}

#[test]
fn pdf_result_rejects_non_pdf_bytes() {
    let formats = vec!["markdown".to_string()];
    let err = pdf_bytes_result(b"this is not a pdf at all", "https://x.example/r.pdf", 200, &formats, 30_000)
        .unwrap_err();
    assert!(err.to_string().contains("PDF"), "err: {err}");
}

// ---------------------------------------------------------------------------
// html / screenshot formats + summarize option (Wave-2 item D)
// ---------------------------------------------------------------------------

#[test]
fn schema_advertises_new_formats_and_summarize() {
    let s = WebScrape.schema();
    let formats_desc = s["properties"]["formats"]["description"].as_str().unwrap();
    assert!(formats_desc.contains("html"), "formats desc: {formats_desc}");
    assert!(formats_desc.contains("screenshot"), "formats desc: {formats_desc}");
    assert_eq!(s["properties"]["summarize"]["type"], "boolean");
}

/// A model caller that always answers the same text — the
/// summarize path's `ScriptedCaller`, mirroring extract_tests.
struct FixedCaller {
    answer: String,
}

#[async_trait]
impl crate::tools::extract::ExtractionCaller for FixedCaller {
    async fn complete(&self, _system: &str, _user: &str) -> Result<String, ToolError> {
        Ok(self.answer.clone())
    }
    fn model_label(&self) -> String {
        "fixed/test-model".to_string()
    }
}

#[tokio::test]
async fn summarize_attaches_summary_with_provenance() {
    let mut result = serde_json::json!({
        "final_url": "https://ex.com/a",
        "markdown": "# Title\n\nA long enough body of page content to summarize.",
    });
    let caller = FixedCaller { answer: "A short summary.".to_string() };
    apply_summarize_with(&mut result, &caller).await.unwrap();
    assert_eq!(result["summary"], "A short summary.");
    assert_eq!(result["summary_model"], "fixed/test-model");
    assert_eq!(result["summary_input_truncated"], false);
}

#[tokio::test]
async fn summarize_challenge_is_an_honest_error() {
    let mut result = serde_json::json!({ "challenge": true, "text": "wall" });
    let caller = FixedCaller { answer: "nope".to_string() };
    let err = apply_summarize_with(&mut result, &caller).await.unwrap_err();
    assert!(err.to_string().contains("human check"), "err: {err}");
    assert!(result.get("summary").is_none());
}

#[tokio::test]
async fn summarize_without_content_is_an_honest_error() {
    let mut result = serde_json::json!({ "final_url": "https://ex.com", "links": [] });
    let caller = FixedCaller { answer: "nope".to_string() };
    let err = apply_summarize_with(&mut result, &caller).await.unwrap_err();
    assert!(err.to_string().contains("markdown"), "err: {err}");
}

#[tokio::test]
async fn summarize_empty_answer_is_an_honest_error() {
    let mut result = serde_json::json!({
        "final_url": "https://ex.com/a",
        "text": "Some real page content.",
    });
    let caller = FixedCaller { answer: "   ".to_string() };
    let err = apply_summarize_with(&mut result, &caller).await.unwrap_err();
    assert!(err.to_string().contains("empty summary"), "err: {err}");
    assert!(result.get("summary").is_none());
}

#[tokio::test]
async fn screenshot_challenge_is_an_honest_error() {
    // The challenge refusal fires before any browser call, so
    // this runs without a sidecar.
    let mut result = serde_json::json!({ "challenge": true, "text": "wall" });
    let err = apply_screenshot(&mut result, "https://ex.com/").await.unwrap_err();
    assert!(err.to_string().contains("human check"), "err: {err}");
    assert!(result.get("screenshot").is_none());
}

#[test]
fn screenshot_file_name_cases() {
    assert_eq!(
        screenshot_file_name("https://Docs.Example.com:8443/a/b?x=1", 42, "png"),
        "docs.example.com-42.png"
    );
    assert_eq!(screenshot_file_name("https://ex.com/", 7, "png"), "ex.com-7.png");
    assert_eq!(screenshot_file_name("not a url", 7, "png"), "not-a-url-7.png");
    assert_eq!(screenshot_file_name("", 7, "png"), "page-7.png");
    assert_eq!(screenshot_file_name("https://ex.com/", 7, "jpg"), "ex.com-7.jpg");
}

/// A minimal JPEG header: SOI + a SOF0 segment carrying 800×600.
fn tiny_jpeg() -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&[0xFF, 0xD8]); // SOI
    v.extend_from_slice(&[0xFF, 0xC0]); // SOF0
    v.extend_from_slice(&17u16.to_be_bytes()); // segment length
    v.push(8); // precision
    v.extend_from_slice(&600u16.to_be_bytes()); // height
    v.extend_from_slice(&800u16.to_be_bytes()); // width
    v.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]); // components
    v
}

#[test]
fn jpeg_dimensions_cases() {
    assert_eq!(jpeg_dimensions(&tiny_jpeg()), Some((800, 600)));
    assert_eq!(jpeg_dimensions(b"this is not a jpeg at all"), None);
    assert_eq!(jpeg_dimensions(&tiny_jpeg()[..6]), None);
    assert_eq!(screenshot_image_format(&tiny_jpeg()), Some("jpeg"));
    assert_eq!(screenshot_image_format(&tiny_png()), Some("png"));
    assert_eq!(screenshot_image_format(b"nope"), None);
}

/// A minimal PNG header: signature + an IHDR carrying 800×600.
fn tiny_png() -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    v.extend_from_slice(&13u32.to_be_bytes());
    v.extend_from_slice(b"IHDR");
    v.extend_from_slice(&800u32.to_be_bytes());
    v.extend_from_slice(&600u32.to_be_bytes());
    v.extend_from_slice(&[8, 6, 0, 0, 0]);
    v.extend_from_slice(&[0, 0, 0, 0]); // CRC placeholder — never checked
    v
}

#[test]
fn png_dimensions_cases() {
    assert_eq!(png_dimensions(&tiny_png()), Some((800, 600)));
    assert_eq!(png_dimensions(b"this is not a png at all"), None);
    assert_eq!(png_dimensions(&tiny_png()[..10]), None);
    let mut zeroed = tiny_png();
    zeroed[16..20].copy_from_slice(&0u32.to_be_bytes());
    assert_eq!(png_dimensions(&zeroed), None);
}

#[test]
fn write_screenshot_image_saves_png_and_shapes_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("screenshots").join("ex.com-1.png");
    let png = tiny_png();
    let meta = write_screenshot_image(&png, &target).unwrap();
    assert_eq!(meta["bytes"], png.len());
    assert_eq!(meta["width"], 800);
    assert_eq!(meta["height"], 600);
    assert_eq!(meta["format"], "png");
    assert_eq!(meta["full_page"], true);
    assert_eq!(meta["path"], target.display().to_string());
    assert_eq!(std::fs::read(&target).unwrap(), png);
}

#[test]
fn write_screenshot_image_saves_jpeg_and_shapes_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("screenshots").join("ex.com-1.jpg");
    let jpeg = tiny_jpeg();
    let meta = write_screenshot_image(&jpeg, &target).unwrap();
    assert_eq!(meta["bytes"], jpeg.len());
    assert_eq!(meta["width"], 800);
    assert_eq!(meta["height"], 600);
    assert_eq!(meta["format"], "jpeg");
    assert_eq!(meta["full_page"], true);
    assert_eq!(std::fs::read(&target).unwrap(), jpeg);
}

#[test]
fn decode_screenshot_base64_rejects_oversized_payload_before_decoding() {
    // An encoded payload longer than the encoded form of the cap
    // itself (+ padding slack) is refused on length alone — the
    // point is that the oversized image bytes are never
    // materialised. 'A' is valid base64 alphabet, so only the
    // length check can be what refuses this string.
    let oversized = "A".repeat(MAX_SCREENSHOT_BYTES.div_ceil(3) * 4 + 1024);
    let err = decode_screenshot_base64(&oversized).unwrap_err();
    assert!(
        err.to_string().contains("before decoding"),
        "err should name the pre-decode refusal, got: {err}"
    );
    // A payload at exactly the cap's encoded size still decodes
    // (the decoded-size check downstream remains the final layer).
    let at_cap = "A".repeat(MAX_SCREENSHOT_BYTES.div_ceil(3) * 4);
    let decoded = decode_screenshot_base64(&at_cap).unwrap();
    assert_eq!(decoded.len(), MAX_SCREENSHOT_BYTES.div_ceil(3) * 3);
    // Ordinary payloads round-trip, and invalid base64 still errors.
    use base64::Engine;
    let small = base64::engine::general_purpose::STANDARD.encode(b"boom");
    assert_eq!(decode_screenshot_base64(&small).unwrap(), b"boom");
    assert!(decode_screenshot_base64("!!!not-base64!!!").is_err());
}

#[test]
fn write_screenshot_image_rejects_non_image_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("screenshots").join("bad.png");
    let err = write_screenshot_image(b"<html>not an image</html>", &target).unwrap_err();
    assert!(err.to_string().contains("not a valid"), "err: {err}");
    assert!(!target.exists(), "a rejected payload must not become a file");
}

#[test]
fn pdf_result_no_text_layer_is_an_honest_error() {
    // A page with a content stream but no text-showing operations:
    // the scanned-PDF case. Must error saying there is no text
    // layer — never return an empty "successful" page.
    let bytes = sample_pdf_bytes(&[&[]]);
    let formats = vec!["markdown".to_string()];
    let err = pdf_bytes_result(&bytes, "https://x.example/scan.pdf", 200, &formats, 30_000)
        .unwrap_err();
    assert!(err.to_string().contains("no extractable text"), "err: {err}");
}

#[test]
fn schema_advertises_extract() {
    let s = WebScrape.schema();
    assert_eq!(s["properties"]["extract"]["type"], "object");
    let desc = s["properties"]["extract"]["description"].as_str().unwrap();
    assert!(desc.contains("relocates"), "extract desc: {desc}");
    let tool_desc = WebScrape.description();
    assert!(tool_desc.contains("SELECTOR EXTRACTION"), "tool desc should document extract");
}

/// The extract spec is validated before any network happens: a
/// malformed selector against an unroutable URL must fail as an
/// argument error naming the field, not as a fetch error.
#[tokio::test]
async fn extract_spec_is_validated_before_any_fetch() {
    let err = WebScrape
        .execute(serde_json::json!({
            "url": "http://127.0.0.1:1/never",
            "extract": {"price": "div >> span"},
        }))
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("extract field 'price'"), "error: {msg}");
    // A valid spec passes validation and fails later, at the
    // fetch — proving the check above is the spec gate, not the
    // network.
    let err2 = WebScrape
        .execute(serde_json::json!({
            "url": "http://127.0.0.1:1/never",
            "extract": {"price": "span.price"},
        }))
        .await
        .unwrap_err();
    assert!(
        !err2.to_string().contains("extract field"),
        "valid spec should reach the fetch: {err2}"
    );
}

#[test]
fn extract_note_only_when_requested() {
    let spec = crate::tools::adaptive::parse_extract_arg(&serde_json::json!({"a": "span"})).unwrap();
    let mut with = serde_json::json!({});
    note_extract_unavailable(&mut with, Some(&spec), "the page is a PDF");
    assert!(with["extract_note"].as_str().unwrap().contains("PDF"));
    let mut without = serde_json::json!({});
    note_extract_unavailable(&mut without, None, "the page is a PDF");
    assert!(without.get("extract_note").is_none());
}
