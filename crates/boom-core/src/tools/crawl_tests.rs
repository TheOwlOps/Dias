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
        .execute(serde_json::json!({ "url": "https://example.com", "limit": 5, "inline": true, "delay_ms": 0 }))
        .await
        .expect("crawl example.com");
    assert_eq!(crawl["count"], 1, "crawl: {crawl}");
    assert!(crawl["pages"][0]["markdown"]
        .as_str()
        .unwrap()
        .contains("documentation examples"));
}

// ---------------------------------------------------------------------------
// Sitemap seeding, pacing, thin flags, file naming
// ---------------------------------------------------------------------------

fn fake_fetch(
    site: Arc<HashMap<String, (u16, String, String)>>,
) -> impl Fn(String, u64) -> std::future::Ready<Result<Fetched, ToolError>> {
    move |u: String, _t: u64| {
        let res = match site.get(&u) {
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
        };
        std::future::ready(res)
    }
}

fn sitemap_site() -> Arc<HashMap<String, (u16, String, String)>> {
    let mut m: HashMap<String, (u16, String, String)> = HashMap::new();
    let html = |body: String| (200u16, "text/html".to_string(), body);
    m.insert(
        "https://ex.com/robots.txt".to_string(),
        (200, "text/plain".into(), "User-agent: *\n".into()),
    );
    m.insert(
        "https://ex.com/sitemap.xml".to_string(),
        (
            200,
            "application/xml".into(),
            "<urlset><url><loc>https://ex.com/orphan</loc></url></urlset>".into(),
        ),
    );
    m.insert(
        "https://ex.com/".to_string(),
        html(page("Home", "<p>start page with a fair amount of text so it is not thin at all, really.</p>")),
    );
    m.insert(
        "https://ex.com/orphan".to_string(),
        html(page("Orphan", "<p>only reachable via the sitemap, no page links here.</p>")),
    );
    Arc::new(m)
}

#[tokio::test]
async fn sitemap_seeding_reaches_unlinked_pages() {
    let site = sitemap_site();
    let outcome = crawl_site_with_options(
        "https://ex.com/",
        1,
        20,
        6_000,
        5,
        CrawlOptions { delay_ms: 0, seed_from_sitemap: true },
        fake_fetch(site.clone()),
    )
    .await;
    let urls: Vec<&str> = outcome.pages.iter().map(|p| p["url"].as_str().unwrap()).collect();
    assert!(urls.contains(&"https://ex.com/orphan"), "pages: {urls:?}");

    // And with seeding off, the orphan stays unfound (control).
    let outcome = crawl_site_with_options(
        "https://ex.com/",
        1,
        20,
        6_000,
        5,
        CrawlOptions { delay_ms: 0, seed_from_sitemap: false },
        fake_fetch(site),
    )
    .await;
    let urls: Vec<&str> = outcome.pages.iter().map(|p| p["url"].as_str().unwrap()).collect();
    assert!(!urls.contains(&"https://ex.com/orphan"), "pages: {urls:?}");
}

#[tokio::test]
async fn delay_paces_page_fetches() {
    let site = fake_site();
    let started = std::time::Instant::now();
    let outcome = crawl_site_with_options(
        "https://ex.com/",
        1,
        20,
        6_000,
        5,
        CrawlOptions { delay_ms: 150, seed_from_sitemap: false },
        fake_fetch(site),
    )
    .await;
    // Depth 1 from home: /(no pace) + /a + /b = 3 page fetches,
    // 2 paced gaps of 150ms. Sleeps never undershoot materially;
    // assert a conservative floor.
    assert_eq!(outcome.pages.len(), 3, "pages: {:?}", outcome.pages);
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(200),
        "elapsed: {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn thin_pages_are_flagged() {
    let mut m: HashMap<String, (u16, String, String)> = HashMap::new();
    let html = |body: String| (200u16, "text/html".to_string(), body);
    m.insert(
        "https://ex.com/robots.txt".to_string(),
        (200, "text/plain".into(), "User-agent: *\n".into()),
    );
    m.insert(
        "https://ex.com/".to_string(),
        html(page("Home", "<p>start</p><a href=\"/shell\">Shell</a>")),
    );
    // A JS-shell style page: almost no static text.
    m.insert(
        "https://ex.com/shell".to_string(),
        html("<html><body><div id=\"root\"></div></body></html>".to_string()),
    );
    let outcome = crawl_site(
        "https://ex.com/",
        1,
        20,
        6_000,
        5,
        fake_fetch(Arc::new(m)),
    )
    .await;
    let shell = outcome
        .pages
        .iter()
        .find(|p| p["url"].as_str().unwrap().ends_with("/shell"))
        .expect("shell page crawled");
    assert_eq!(shell["thin"], serde_json::json!(true), "shell: {shell}");
}

#[test]
fn slugify_and_page_file_names() {
    assert_eq!(slugify("docs.example.com:8443"), "docs-example-com-8443");
    assert_eq!(slugify(""), "index");
    assert_eq!(slugify("///"), "index");
    let mut used = HashSet::new();
    assert_eq!(page_file_name("https://ex.com/", &mut used), "index.md");
    assert_eq!(page_file_name("https://ex.com/docs/guide/", &mut used), "docs-guide.md");
    // Query strings don't leak into the name; collisions dedupe.
    assert_eq!(page_file_name("https://ex.com/docs/guide?x=1", &mut used), "docs-guide-2.md");
    assert_eq!(page_file_name("https://ex.com/a b/c_d", &mut used), "a-b-c_d.md");
}

// ---------------------------------------------------------------------------
// Background crawls (Scrape v2): routing, job store, boot
// reconciliation, cancel, and one end-to-end background run
// ---------------------------------------------------------------------------

#[test]
fn crawl_plan_routing_matrix() {
    // The historical defaults stay synchronous and unchanged.
    assert_eq!(
        plan_crawl(None, 20, 2),
        CrawlPlan { background: false, limit: 20, max_depth: 2 }
    );
    // An explicit synchronous request clamps to the sync bounds.
    assert_eq!(
        plan_crawl(Some(false), 500, 5),
        CrawlPlan { background: false, limit: 50, max_depth: 3 }
    );
    // Requests past the sync bounds auto-background at full size.
    assert_eq!(
        plan_crawl(None, 51, 2),
        CrawlPlan { background: true, limit: 51, max_depth: 2 }
    );
    assert_eq!(
        plan_crawl(None, 20, 4),
        CrawlPlan { background: true, limit: 20, max_depth: 4 }
    );
    // Explicit background clamps to the background bounds.
    assert_eq!(
        plan_crawl(Some(true), 20, 2),
        CrawlPlan { background: true, limit: 20, max_depth: 2 }
    );
    assert_eq!(
        plan_crawl(Some(true), 9999, 9),
        CrawlPlan { background: true, limit: 500, max_depth: 5 }
    );
}

#[test]
fn crawl_job_store_lifecycle() {
    let store = CrawlJobStore::new();
    let (id, counter, _rx) = store.insert("https://ex.com/", "crawls/ex-1");
    counter.fetch_add(7, std::sync::atomic::Ordering::SeqCst);
    let job = store.get(&id).unwrap();
    assert_eq!(job.status, CrawlJobStatus::Running);
    assert_eq!(job.pages_fetched, 7, "live progress folds into reads");
    store.finish(&id, CrawlJobStatus::Done, Some("{}".to_string()), None);
    let job = store.get(&id).unwrap();
    assert_eq!(job.status, CrawlJobStatus::Done);
    assert_eq!(job.pages_fetched, 7, "progress survives the finish");
    assert!(job.finished_at.is_some());
    assert!(store.get("crawljob_nope").is_none());
    assert!(!store.cancel(&id), "a terminal job cannot be cancelled");
}

#[tokio::test]
async fn crawl_job_cancel_signal_fires() {
    let store = CrawlJobStore::new();
    let (id, _counter, rx) = store.insert("https://ex.com/", "crawls/ex-1");
    assert!(store.cancel(&id));
    assert!(rx.await.is_ok(), "the crawl task's cancel receiver fired");
    assert!(!store.cancel(&id), "the cancel sender is consumed by the first cancel");
}

#[test]
fn crawl_job_store_boot_marks_running_interrupted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crawl-jobs.json");
    let records = serde_json::json!([{
        "id": "crawljob_deadbeef",
        "seed_url": "https://ex.com/",
        "output_dir": "crawls/ex-1",
        "status": "running",
        "created_at": 100,
        "updated_at": 100,
        "finished_at": null,
        "pages_fetched": 3,
        "result": null,
        "error": null
    }]);
    std::fs::write(&path, records.to_string()).unwrap();
    let store = CrawlJobStore::load_from(path.clone());
    let job = store.get("crawljob_deadbeef").unwrap();
    assert_eq!(job.status, CrawlJobStatus::Interrupted);
    assert!(job.error.unwrap().contains("NOT resumed"));
    // The file itself now tells the truth, so the next boot agrees.
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(on_disk[0]["status"], "interrupted");
}

#[tokio::test]
async fn background_crawl_job_runs_to_completion() {
    // The seed is a loopback URL: the SSRF guard refuses every
    // fetch, so the crawl deterministically finishes with zero
    // pages and an honest error list — no network needed.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let out = crate::tools::fs::with_fs_jail(root.clone(), async {
        WebCrawl
            .execute(serde_json::json!({
                "url": "http://127.0.0.1:9/",
                "background": true,
                "delay_ms": 0,
                "timeout": 3,
                "sitemap": false
            }))
            .await
    })
    .await
    .expect("background spawn returns at once");
    assert_eq!(out["background"], true);
    assert_eq!(out["status"], "running");
    let job_id = out["job_id"].as_str().unwrap().to_string();
    let output_dir = out["output_dir"].as_str().unwrap().to_string();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let job = loop {
        let job = crawl_job_snapshot(&job_id).expect("job is registered");
        if job.status.is_terminal() {
            break job;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "background crawl did not finish in time"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    assert_eq!(job.status, CrawlJobStatus::Done, "error: {:?}", job.error);
    let result: serde_json::Value =
        serde_json::from_str(job.result.as_deref().unwrap()).unwrap();
    assert_eq!(result["count"], 0, "loopback fetches are SSRF-refused: {result}");
    assert!(
        !result["errors"].as_array().unwrap().is_empty(),
        "the refusal is recorded honestly: {result}"
    );
    // The manifest landed in the CALLING context's jail root, even
    // though the crawl itself ran in a detached task.
    let index = root.join(&output_dir).join("index.json");
    assert!(index.exists(), "index.json at {}", index.display());

    // The poll tools see the same finished job.
    let status = WebCrawlStatus
        .execute(serde_json::json!({ "job_id": job_id }))
        .await
        .unwrap();
    assert_eq!(status["status"], "done");
    let res = WebCrawlResult
        .execute(serde_json::json!({ "job_id": job_id }))
        .await
        .unwrap();
    assert_eq!(res["result"]["count"], 0);
}
