use super::*;

// ---------------------------------------------------------------------------
// Scripted fetcher (the MockFetcher twin of extract_tests'
// ScriptedCaller): routes match by URL substring, first hit wins,
// and an unmatched URL answers 404 with an empty JSON object.
// ---------------------------------------------------------------------------

struct MockFetcher {
    routes: Vec<(String, u16, String, String)>, // (needle, status, content-type, body)
}

impl MockFetcher {
    fn new() -> Self {
        Self { routes: Vec::new() }
    }
    fn route(mut self, needle: &str, status: u16, content_type: &str, body: String) -> Self {
        self.routes
            .push((needle.to_string(), status, content_type.to_string(), body));
        self
    }
    fn json_route(self, needle: &str, status: u16, body: &str) -> Self {
        self.route(needle, status, "application/json", body.to_string())
    }
}

#[async_trait]
impl LinkFetcher for MockFetcher {
    async fn get_text(
        &self,
        url: &str,
        _headers: &HashMap<String, String>,
        _timeout: u64,
    ) -> Result<Fetched, ToolError> {
        for (needle, status, content_type, body) in &self.routes {
            if url.contains(needle.as_str()) {
                return Ok(Fetched {
                    final_url: url.to_string(),
                    status: *status,
                    headers: HashMap::from([(
                        "content-type".to_string(),
                        content_type.clone(),
                    )]),
                    body: body.clone(),
                    truncated: false,
                });
            }
        }
        Ok(Fetched {
            final_url: url.to_string(),
            status: 404,
            headers: HashMap::from([(
                "content-type".to_string(),
                "application/json".to_string(),
            )]),
            body: "{}".to_string(),
            truncated: false,
        })
    }
}

fn tool_with(fetcher: MockFetcher) -> LinkInspect {
    LinkInspect::with_parts(
        "https://api.github.test".to_string(),
        Arc::new(fetcher),
    )
}

fn b64(text: &str) -> String {
    // GitHub wraps base64 payloads in newlines; mirror that so the
    // decoder's whitespace handling is exercised too.
    let raw = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    raw.as_bytes()
        .chunks(60)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------------------
// Classification
// ---------------------------------------------------------------------------

#[test]
fn classification_table() {
    let repo = |owner: &str, repo: &str| Classified::GithubRepo {
        owner: owner.to_string(),
        repo: repo.to_string(),
    };
    let cases: Vec<(&str, Classified)> = vec![
        ("https://github.com/rust-lang/rust", repo("rust-lang", "rust")),
        ("https://github.com/rust-lang/rust/", repo("rust-lang", "rust")),
        ("https://github.com/rust-lang/rust.git", repo("rust-lang", "rust")),
        (
            "https://github.com/rust-lang/rust/blob/main/src/lib.rs",
            Classified::GithubFile {
                owner: "rust-lang".to_string(),
                repo: "rust".to_string(),
                git_ref: Some("main".to_string()),
                path: "src/lib.rs".to_string(),
            },
        ),
        (
            "https://github.com/rust-lang/rust/tree/main/src",
            Classified::GithubFile {
                owner: "rust-lang".to_string(),
                repo: "rust".to_string(),
                git_ref: Some("main".to_string()),
                path: "src".to_string(),
            },
        ),
        (
            "https://youtu.be/dQw4w9WgXcQ",
            Classified::YoutubeVideo { video_id: "dQw4w9WgXcQ".to_string() },
        ),
        (
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42",
            Classified::YoutubeVideo { video_id: "dQw4w9WgXcQ".to_string() },
        ),
        (
            "https://youtube.com/shorts/dQw4w9WgXcQ",
            Classified::YoutubeVideo { video_id: "dQw4w9WgXcQ".to_string() },
        ),
        (
            "https://music.youtube.com/watch?v=dQw4w9WgXcQ",
            Classified::YoutubeVideo { video_id: "dQw4w9WgXcQ".to_string() },
        ),
        ("https://example.com/some/page", Classified::WebPage),
        // GitHub paths that are not repo roots or blob/tree are pages.
        ("https://github.com/rust-lang/rust/issues", Classified::WebPage),
        ("https://github.com/rust-lang", Classified::WebPage),
        // A YouTube channel page is a page, not a video.
        ("https://www.youtube.com/@somechannel", Classified::WebPage),
    ];
    for (url, want) in cases {
        assert_eq!(classify(url).unwrap(), want, "url: {url}");
    }
}

#[test]
fn classification_rejects_garbage() {
    for url in [
        "not a url",
        "",
        "ftp://example.com/file",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "//example.com/no-scheme",
    ] {
        let err = classify(url).unwrap_err();
        assert!(
            matches!(err, ToolError::InvalidArgs(_)),
            "url={url} err={err}"
        );
    }
}

#[test]
fn kind_strings() {
    assert_eq!(
        Classified::GithubRepo { owner: "o".into(), repo: "r".into() }.kind(),
        "github_repo"
    );
    assert_eq!(
        Classified::GithubFile {
            owner: "o".into(),
            repo: "r".into(),
            git_ref: None,
            path: String::new(),
        }
        .kind(),
        "github_file"
    );
    assert_eq!(
        Classified::YoutubeVideo { video_id: "x".into() }.kind(),
        "youtube_video"
    );
    assert_eq!(Classified::WebPage.kind(), "web_page");
}

// ---------------------------------------------------------------------------
// github_repo branch
// ---------------------------------------------------------------------------

const REPO_FIXTURE: &str = r#"{
  "full_name": "octocat/Hello-World",
  "description": "My first repository",
  "html_url": "https://github.com/octocat/Hello-World",
  "stargazers_count": 2500,
  "forks_count": 1600,
  "watchers_count": 2500,
  "language": "Rust",
  "license": {"key": "mit", "name": "MIT License", "spdx_id": "MIT"},
  "topics": ["demo", "sample"],
  "created_at": "2011-01-26T19:01:12Z",
  "pushed_at": "2026-11-01T10:00:00Z",
  "default_branch": "main",
  "archived": false,
  "fork": false
}"#;

const LANG_FIXTURE: &str = r#"{"Rust": 9000, "Shell": 500}"#;

const TREE_FIXTURE: &str = r#"{
  "sha": "abc",
  "truncated": false,
  "tree": [
    {"path": "src", "type": "tree"},
    {"path": "README.md", "type": "blob"},
    {"path": "Cargo.toml", "type": "blob"}
  ]
}"#;

fn repo_tool(readme_body: String) -> LinkInspect {
    // Route order matters: the specific suffixes come first, the
    // bare repo route last (it is a substring of the others).
    let fetcher = MockFetcher::new()
        .json_route("/languages", 200, LANG_FIXTURE)
        .json_route("/git/trees/", 200, TREE_FIXTURE)
        .route("/readme", 200, "application/json", readme_body)
        .json_route("/repos/octocat/Hello-World", 200, REPO_FIXTURE);
    tool_with(fetcher)
}

#[tokio::test]
async fn github_repo_collects_full_evidence() {
    let readme = json!({
        "name": "README.md",
        "content": b64("# Hello World\n\nA demo repo."),
        "encoding": "base64",
    })
    .to_string();
    let tool = repo_tool(readme);
    let out = tool
        .execute(json!({"url": "https://github.com/octocat/Hello-World"}))
        .await
        .unwrap();
    assert_eq!(out["ok"], true);
    assert_eq!(out["kind"], "github_repo");
    assert_eq!(out["repo"], "octocat/Hello-World");
    let d = &out["data"];
    assert_eq!(d["full_name"], "octocat/Hello-World");
    assert_eq!(d["description"], "My first repository");
    assert_eq!(d["stars"], 2500);
    assert_eq!(d["forks"], 1600);
    assert_eq!(d["watchers"], 2500);
    assert_eq!(d["primary_language"], "Rust");
    assert_eq!(d["languages"]["Rust"], 9000);
    assert_eq!(d["languages"]["Shell"], 500);
    assert_eq!(d["license"]["spdx_id"], "MIT");
    assert_eq!(d["license"]["name"], "MIT License");
    assert_eq!(d["topics"], json!(["demo", "sample"]));
    assert_eq!(d["created_at"], "2011-01-26T19:01:12Z");
    assert_eq!(d["pushed_at"], "2026-11-01T10:00:00Z");
    assert_eq!(d["latest_activity"]["field"], "pushed_at");
    assert_eq!(d["latest_activity"]["at"], "2026-11-01T10:00:00Z");
    assert_eq!(d["archived"], false);
    assert_eq!(d["fork"], false);
    assert_eq!(d["tree"].as_array().unwrap().len(), 3);
    assert_eq!(d["tree"][0]["path"], "src");
    assert_eq!(d["tree_truncated"], false);
    assert!(d["readme"].as_str().unwrap().contains("A demo repo."));
    assert_eq!(d["readme_truncated"], false);
    assert_eq!(out["missing"], json!([]));
}

#[tokio::test]
async fn github_repo_missing_fields_are_named_not_invented() {
    // No description, no license, no language; README 404s.
    const BARE: &str = r#"{
      "full_name": "octocat/Bare",
      "description": null,
      "html_url": "https://github.com/octocat/Bare",
      "stargazers_count": 0,
      "forks_count": 0,
      "watchers_count": 0,
      "language": null,
      "license": null,
      "topics": [],
      "created_at": "2020-01-01T00:00:00Z",
      "pushed_at": "2020-01-02T00:00:00Z",
      "default_branch": "main",
      "archived": false,
      "fork": true
    }"#;
    let fetcher = MockFetcher::new()
        .json_route("/languages", 200, "{}")
        .json_route("/git/trees/", 200, r#"{"tree": [], "truncated": false}"#)
        .json_route("/repos/octocat/Bare", 200, BARE);
    let tool = tool_with(fetcher);
    let out = tool
        .execute(json!({"url": "https://github.com/octocat/Bare"}))
        .await
        .unwrap();
    let d = &out["data"];
    assert!(d["description"].is_null());
    assert!(d["license"].is_null());
    assert!(d["primary_language"].is_null());
    assert!(d["languages"].is_null());
    assert!(d["readme"].is_null());
    let missing: Vec<&str> = out["missing"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    for field in ["description", "license", "primary_language", "languages", "readme"] {
        assert!(missing.contains(&field), "missing should name {field}: {missing:?}");
    }
    // Present facts still come through exactly.
    assert_eq!(d["stars"], 0);
    assert_eq!(d["fork"], true);
}

#[tokio::test]
async fn github_repo_readme_is_capped_and_flagged() {
    let long = "x".repeat(README_CAP + 500);
    let readme = json!({
        "name": "README.md",
        "content": b64(&long),
        "encoding": "base64",
    })
    .to_string();
    let tool = repo_tool(readme);
    let out = tool
        .execute(json!({"url": "https://github.com/octocat/Hello-World"}))
        .await
        .unwrap();
    let text = out["data"]["readme"].as_str().unwrap();
    assert_eq!(text.chars().count(), README_CAP);
    assert_eq!(out["data"]["readme_truncated"], true);
}

#[tokio::test]
async fn github_repo_404_is_an_honest_not_found() {
    let tool = tool_with(MockFetcher::new());
    let err = tool
        .execute(json!({"url": "https://github.com/octocat/NoSuchRepo"}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::NotFound(_)), "err={err}");
    assert!(err.to_string().contains("octocat/NoSuchRepo"), "err={err}");
    assert!(err.to_string().contains("private"), "err={err}");
}

// ---------------------------------------------------------------------------
// github_file branch
// ---------------------------------------------------------------------------

#[tokio::test]
async fn github_file_collects_text_excerpt() {
    let contents = json!({
        "name": "lib.rs",
        "path": "src/lib.rs",
        "type": "file",
        "size": 42,
        "encoding": "base64",
        "content": b64("pub fn hello() {}\n"),
    })
    .to_string();
    let fetcher = MockFetcher::new()
        .route("/contents/", 200, "application/json", contents)
        .json_route("/repos/octocat/Hello-World", 200, REPO_FIXTURE);
    let tool = tool_with(fetcher);
    let out = tool
        .execute(json!({
            "url": "https://github.com/octocat/Hello-World/blob/main/src/lib.rs"
        }))
        .await
        .unwrap();
    assert_eq!(out["kind"], "github_file");
    assert_eq!(out["path"], "src/lib.rs");
    assert_eq!(out["ref"], "main");
    let d = &out["data"];
    assert_eq!(d["repo"]["full_name"], "octocat/Hello-World");
    assert_eq!(d["entry_type"], "file");
    assert_eq!(d["size"], 42);
    assert_eq!(d["content"], "pub fn hello() {}\n");
    assert_eq!(d["content_truncated"], false);
}

#[tokio::test]
async fn github_file_binary_is_metadata_only() {
    // NUL bytes in the decoded payload: not text, no excerpt.
    let raw: Vec<u8> = vec![0x7f, b'E', b'L', b'F', 0, 1, 2, 0, 9];
    let encoded = base64::engine::general_purpose::STANDARD.encode(&raw);
    let contents = format!(
        r#"{{"name":"app","path":"bin/app","type":"file","size":9,"encoding":"base64","content":"{encoded}"}}"#
    );
    let fetcher = MockFetcher::new()
        .route("/contents/", 200, "application/json", contents)
        .json_route("/repos/octocat/Hello-World", 200, REPO_FIXTURE);
    let tool = tool_with(fetcher);
    let out = tool
        .execute(json!({
            "url": "https://github.com/octocat/Hello-World/blob/main/bin/app"
        }))
        .await
        .unwrap();
    let d = &out["data"];
    assert!(d["content"].is_null());
    assert!(d["content_note"].as_str().unwrap().contains("binary"));
    let missing: Vec<&str> = out["missing"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(missing.contains(&"content"), "missing: {missing:?}");
}

#[tokio::test]
async fn github_file_404_is_an_honest_not_found() {
    // The contents route must come first: the bare repo needle is
    // a substring of the contents URL too.
    let fetcher = MockFetcher::new()
        .json_route("/contents/", 404, r#"{"message":"Not Found"}"#)
        .json_route("/repos/octocat/Hello-World", 200, REPO_FIXTURE);
    let tool = tool_with(fetcher);
    let err = tool
        .execute(json!({
            "url": "https://github.com/octocat/Hello-World/blob/main/nope.rs"
        }))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::NotFound(_)), "err={err}");
    assert!(err.to_string().contains("nope.rs"), "err={err}");
}

// ---------------------------------------------------------------------------
// youtube evidence shaping (from the youtube_video tool's output)
// ---------------------------------------------------------------------------

#[test]
fn youtube_evidence_from_full_tool_output() {
    let tool_out = json!({
        "video_id": "dQw4w9WgXcQ",
        "url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        "title": "A Video",
        "channel": "A Channel",
        "description": "Some description",
        "duration": "3:33",
        "duration_seconds": 213,
        "view_count": 1234567,
        "upload_date": "2026-01-01T00:00:00Z",
        "source": "innertube",
    });
    let mut missing = Vec::new();
    let d = youtube_evidence(&tool_out, &mut missing);
    assert_eq!(d["title"], "A Video");
    assert_eq!(d["channel"], "A Channel");
    assert_eq!(d["duration"], "3:33");
    assert_eq!(d["duration_seconds"], 213);
    assert_eq!(d["view_count"], 1234567);
    assert_eq!(d["description"], "Some description");
    assert_eq!(d["description_truncated"], false);
    assert!(missing.is_empty(), "missing: {missing:?}");
}

#[test]
fn youtube_evidence_oembed_fallback_names_gaps() {
    // The oEmbed shape: no duration, no view count, no description.
    let tool_out = json!({
        "video_id": "dQw4w9WgXcQ",
        "url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        "title": "A Video",
        "channel": "A Channel",
        "source": "oembed",
        "note": "full metadata refused by YouTube: LOGIN_REQUIRED",
    });
    let mut missing = Vec::new();
    let d = youtube_evidence(&tool_out, &mut missing);
    assert!(d["duration"].is_null());
    assert!(d["view_count"].is_null());
    assert!(d["description"].is_null());
    for field in ["duration", "view_count", "description", "upload_date"] {
        assert!(missing.contains(&field.to_string()), "missing should name {field}: {missing:?}");
    }
    assert!(d["note"].as_str().unwrap().contains("LOGIN_REQUIRED"));
}

#[test]
fn youtube_description_is_capped() {
    let tool_out = json!({
        "video_id": "x",
        "title": "t",
        "channel": "c",
        "description": "y".repeat(YOUTUBE_DESC_CAP + 100),
        "duration": "1:00",
        "view_count": 1,
        "upload_date": "2026-01-01",
    });
    let mut missing = Vec::new();
    let d = youtube_evidence(&tool_out, &mut missing);
    assert_eq!(d["description"].as_str().unwrap().chars().count(), YOUTUBE_DESC_CAP);
    assert_eq!(d["description_truncated"], true);
}

// ---------------------------------------------------------------------------
// web_page branch
// ---------------------------------------------------------------------------

const PAGE: &str = r#"<!DOCTYPE html>
<html><head><title>Docs Page</title><meta name="description" content="All the docs"></head>
<body><main>
<h1>Getting Started</h1>
<p>Welcome to the docs. This is the main content of the page, long enough to be real.</p>
</main></body></html>"#;

#[tokio::test]
async fn web_page_collects_title_description_markdown() {
    let fetcher = MockFetcher::new().route(
        "example.com/page",
        200,
        "text/html; charset=utf-8",
        PAGE.to_string(),
    );
    let tool = tool_with(fetcher);
    let out = tool
        .execute(json!({"url": "https://example.com/page"}))
        .await
        .unwrap();
    assert_eq!(out["ok"], true);
    assert_eq!(out["kind"], "web_page");
    let d = &out["data"];
    assert_eq!(d["title"], "Docs Page");
    assert_eq!(d["description"], "All the docs");
    assert!(d["markdown"].as_str().unwrap().contains("# Getting Started"));
    assert_eq!(d["markdown_truncated"], false);
    assert_eq!(d["challenge"], false);
    assert_eq!(out["missing"], json!([]));
}

#[tokio::test]
async fn web_page_wall_is_reported_as_challenge_not_content() {
    let fetcher = MockFetcher::new().route(
        "walled.example.com",
        403,
        "text/html",
        "<html><title>Just a moment...</title></html>".to_string(),
    );
    let tool = tool_with(fetcher);
    let out = tool
        .execute(json!({"url": "https://walled.example.com/article"}))
        .await
        .unwrap();
    assert_eq!(out["ok"], false);
    assert_eq!(out["kind"], "web_page");
    assert_eq!(out["data"]["challenge"], true);
    assert!(out["data"]["markdown"].is_null());
    assert!(out["error"].as_str().unwrap().contains("bot wall"));
}

#[tokio::test]
async fn web_page_markdown_is_capped_and_flagged() {
    let body_text = "word ".repeat(3000);
    let page = format!(
        "<html><head><title>Long</title></head><body><main><p>{body_text}</p></main></body></html>"
    );
    let fetcher = MockFetcher::new().route("example.com/long", 200, "text/html", page);
    let tool = tool_with(fetcher);
    let out = tool
        .execute(json!({"url": "https://example.com/long"}))
        .await
        .unwrap();
    let md = out["data"]["markdown"].as_str().unwrap();
    assert_eq!(md.chars().count(), WEB_MARKDOWN_CAP);
    assert_eq!(out["data"]["markdown_truncated"], true);
    // No meta description on this page: null + named missing.
    assert!(out["data"]["description"].is_null());
    let missing: Vec<&str> = out["missing"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(missing.contains(&"description"), "missing: {missing:?}");
}

// ---------------------------------------------------------------------------
// Package-level discipline
// ---------------------------------------------------------------------------

#[test]
fn total_cap_cuts_the_longest_excerpt() {
    let mut data = json!({
        "readme": "a".repeat(9_000),
        "readme_truncated": false,
        "markdown": "b".repeat(6_000),
        "markdown_truncated": false,
    });
    enforce_total_cap(&mut data);
    let total: usize = ["readme", "markdown"]
        .iter()
        .map(|f| data[f].as_str().unwrap().chars().count())
        .sum();
    assert!(total <= TOTAL_TEXT_CAP, "total={total}");
    assert_eq!(data["readme_truncated"], true);
}

#[tokio::test]
async fn invalid_urls_fail_as_argument_errors() {
    let tool = LinkInspect::new();
    for args in [
        json!({}),
        json!({"url": ""}),
        json!({"url": "not a url"}),
        json!({"url": "ftp://example.com/x"}),
    ] {
        let err = tool.execute(args).await.unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs(_)), "err={err}");
    }
}
