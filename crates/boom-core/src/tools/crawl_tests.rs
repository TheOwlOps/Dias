use super::*;
use std::sync::Arc;

#[test]
fn robots_rules_apply() {
    let body = "\
User-agent: *
Disallow: /private/
Disallow: /tmp

User-agent: googlebot
Disallow: /only-google/

Sitemap: https://ex.com/sitemap.xml
";
    let r = Robots::parse(body);
    assert!(!r.allowed("https://ex.com/private/secret"));
    assert!(!r.allowed("https://ex.com/tmp"));
    assert!(r.allowed("https://ex.com/docs/page"));
    // The googlebot-only rule must not leak into the * group.
    assert!(r.allowed("https://ex.com/only-google/x"));
    assert_eq!(r.sitemaps, vec!["https://ex.com/sitemap.xml".to_string()]);
}

#[test]
fn sitemap_parsing() {
    let (locs, is_index) = parse_sitemap(
        "<urlset><url><loc>https://ex.com/a</loc></url><url><loc>https://ex.com/b</loc></url></urlset>",
    );
    assert!(!is_index);
    assert_eq!(locs, vec!["https://ex.com/a", "https://ex.com/b"]);
    let (locs, is_index) = parse_sitemap(
        "<sitemapindex><sitemap><loc>https://ex.com/s1.xml</loc></sitemap></sitemapindex>",
    );
    assert!(is_index);
    assert_eq!(locs, vec!["https://ex.com/s1.xml"]);
}

fn page(title: &str, body_html: &str) -> String {
    format!(
        "<html><head><title>{title}</title></head><body><main><h1>{title}</h1>{body_html}</main></body></html>"
    )
}

fn fake_site() -> Arc<HashMap<String, (u16, String, String)>> {
    let mut m: HashMap<String, (u16, String, String)> = HashMap::new();
    let html = |body: String| (200u16, "text/html".to_string(), body);
    m.insert(
        "https://ex.com/robots.txt".to_string(),
        (200, "text/plain".into(), "User-agent: *\nDisallow: /private/\n".into()),
    );
    m.insert(
        "https://ex.com/".to_string(),
        html(page(
            "Home",
            r#"<p>start</p><a href="/a">A</a> <a href="/b">B</a> <a href="/private/x">Secret</a> <a href="/logo.png">img</a> <a href="https://other.com/z">Ext</a>"#,
        )),
    );
    m.insert(
        "https://ex.com/a".to_string(),
        html(page("A", r#"<p>page a</p><a href="/a/deep">Deep</a>"#)),
    );
    m.insert("https://ex.com/b".to_string(), html(page("B", "<p>page b</p>")));
    m.insert(
        "https://ex.com/a/deep".to_string(),
        html(page("Deep", "<p>deep page</p>")),
    );
    m.insert(
        "https://ex.com/private/x".to_string(),
        html(page("Secret", "<p>hidden</p>")),
    );
    Arc::new(m)
}

#[tokio::test]
async fn crawl_walks_same_host_and_respects_robots() {
    let site = fake_site();
    let outcome = crawl_site("https://ex.com/", 2, 20, 6_000, 5, |u, _t| {
        let site = site.clone();
        async move {
            match site.get(&u) {
                Some((status, ct, body)) => Ok(Fetched {
                    final_url: u.clone(),
                    status: *status,
                    headers: HashMap::from([("content-type".to_string(), ct.clone())]),
                    body: body.clone(),
                    truncated: false,
                }),
                None => Ok(Fetched {
                    final_url: u.clone(),
                    status: 404,
                    headers: HashMap::new(),
                    body: String::new(),
                    truncated: false,
                }),
            }
        }
    })
    .await;
    let urls: Vec<&str> = outcome
        .pages
        .iter()
        .map(|p| p["url"].as_str().unwrap())
        .collect();
    assert_eq!(urls.len(), 4, "pages: {urls:?}");
    assert!(urls.contains(&"https://ex.com/"));
    assert!(urls.contains(&"https://ex.com/a"));
    assert!(urls.contains(&"https://ex.com/b"));
    assert!(urls.contains(&"https://ex.com/a/deep"));
    // The robots-disallowed page was skipped, not fetched as content.
    assert_eq!(outcome.skipped_robots, 1);
    assert!(!urls.iter().any(|u| u.contains("private")));
    // Pages carry real Markdown.
    let home = &outcome.pages[0];
    assert_eq!(home["title"], "Home");
    assert!(home["markdown"].as_str().unwrap().contains("# Home"));
}

#[tokio::test]
async fn crawl_respects_limit_and_depth() {
    let site = fake_site();
    let fetch = |u: String, _t: u64| {
        let site = site.clone();
        async move {
            match site.get(&u) {
                Some((status, ct, body)) => Ok(Fetched {
                    final_url: u.clone(),
                    status: *status,
                    headers: HashMap::from([("content-type".to_string(), ct.clone())]),
                    body: body.clone(),
                    truncated: false,
                }),
                None => Ok(Fetched {
                    final_url: u.clone(),
                    status: 404,
                    headers: HashMap::new(),
                    body: String::new(),
                    truncated: false,
                }),
            }
        }
    };
    let outcome = crawl_site("https://ex.com/", 0, 20, 6_000, 5, fetch).await;
    // Depth 0: only the seed page, no link following.
    assert_eq!(outcome.pages.len(), 1);
}

#[tokio::test]
#[ignore = "online: maps and crawls live sites"]
async fn map_and_crawl_live() {
    // gohugo.io serves a real urlset sitemap with hundreds of URLs.
    let map = WebMap
        .execute(serde_json::json!({ "url": "https://gohugo.io", "limit": 20 }))
        .await
        .expect("map gohugo.io");
    assert_eq!(map["count"], 20, "map: {map}");
    assert!(map["links"][0]["url"]
        .as_str()
        .unwrap()
        .starts_with("https://gohugo.io"));
    let crawl = WebCrawl
        .execute(serde_json::json!({ "url": "https://example.com", "limit": 5 }))
        .await
        .expect("crawl example.com");
    assert_eq!(crawl["count"], 1, "crawl: {crawl}");
    assert!(crawl["pages"][0]["markdown"]
        .as_str()
        .unwrap()
        .contains("documentation examples"));
}
