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
