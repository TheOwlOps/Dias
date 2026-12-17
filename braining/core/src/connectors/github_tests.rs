use super::*;

// -- fixtures ------------------------------------------------------------

const REPOS_FIXTURE: &str = r#"[
  {"id":1,"full_name":"octocat/Hello-World","description":"My first repo",
   "private":false,"html_url":"https://github.com/octocat/Hello-World",
   "updated_at":"2026-10-01T12:00:00Z"},
  {"id":2,"full_name":"octocat/Spoon-Knife","description":null,
   "private":true,"html_url":"https://github.com/octocat/Spoon-Knife",
   "updated_at":"2026-09-15T08:30:00Z"}
]"#;

const ISSUES_FIXTURE: &str = r#"[
  {"id":10,"number":42,"title":"Bug: crash on startup","state":"open",
   "html_url":"https://github.com/octocat/Hello-World/issues/42",
   "user":{"login":"octocat"},
   "labels":[{"name":"bug"},{"name":"urgent"}]},
  {"id":11,"number":43,"title":"Docs typo","state":"open",
   "html_url":"https://github.com/octocat/Hello-World/issues/43",
   "user":{"login":"hubot"},"labels":[]}
]"#;

const SEARCH_REPOS_FIXTURE: &str = r#"{
  "total_count": 2, "incomplete_results": false,
  "items": [
    {"full_name":"rust-lang/rust","description":"Empowering everyone to build reliable software",
     "html_url":"https://github.com/rust-lang/rust","stargazers_count":100000,"language":"Rust"}
  ]
}"#;

const SEARCH_ISSUES_FIXTURE: &str = r#"{
  "total_count": 1, "incomplete_results": false,
  "items": [
    {"number":7,"title":"Fix it","state":"open",
     "html_url":"https://github.com/o/r/issues/7",
     "repository_url":"https://api.github.com/repos/o/r"}
  ]
}"#;

const SEARCH_CODE_FIXTURE: &str = r#"{
  "total_count": 1, "incomplete_results": false,
  "items": [
    {"name":"lib.rs","path":"src/lib.rs",
     "html_url":"https://github.com/o/r/blob/main/src/lib.rs",
     "repository":{"full_name":"o/r"}}
  ]
}"#;

// -- DIAS_HOME sandbox ---------------------------------------------------
// Tests that touch the token file serialize on a process-global lock and
// point DIAS_HOME at a fresh temp dir, restoring the env var afterwards.

struct TestHome {
    _lock: tokio::sync::MutexGuard<'static, ()>,
    _dir: tempfile::TempDir,
    old: Option<String>,
}

impl TestHome {
    async fn new() -> Self {
        let lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let old = std::env::var("DIAS_HOME").ok();
        std::env::set_var("DIAS_HOME", dir.path());
        Self {
            _lock: lock,
            _dir: dir,
            old,
        }
    }
}

impl Drop for TestHome {
    fn drop(&mut self) {
        match self.old.take() {
            Some(v) => std::env::set_var("DIAS_HOME", v),
            None => std::env::remove_var("DIAS_HOME"),
        }
    }
}

// -- mock HTTP server (stands in for api.github.com) ---------------------
// Same shape as server::channels' mock: raw TCP, canned response with
// custom headers, captures the full raw request for header assertions.

async fn mock_server(
    status: u16,
    extra_headers: &[(&str, &str)],
    body: &'static str,
    count: usize,
) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock server");
    let addr = listener.local_addr().expect("local addr");
    let headers: Vec<(String, String)> = extra_headers
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let handle = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut requests = Vec::new();
        for _ in 0..count {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut req: Vec<u8> = Vec::new();
            let mut buf = vec![0u8; 8192];
            let header_end = loop {
                let n = sock.read(&mut buf).await.expect("read");
                if n == 0 {
                    break None;
                }
                req.extend_from_slice(&buf[..n]);
                if let Some(pos) = req
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map(|p| p + 4)
                {
                    break Some(pos);
                }
            };
            if let Some(end) = header_end {
                let head = String::from_utf8_lossy(&req[..end]).into_owned();
                let content_len = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while req.len() < end + content_len {
                    let n = sock.read(&mut buf).await.expect("read body");
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..n]);
                }
            }
            requests.push(String::from_utf8_lossy(&req).into_owned());
            let reason = match status {
                200 => "OK",
                401 => "Unauthorized",
                403 => "Forbidden",
                404 => "Not Found",
                _ => "Error",
            };
            let mut resp = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n"
            );
            for (k, v) in &headers {
                resp.push_str(&format!("{k}: {v}\r\n"));
            }
            resp.push_str(&format!(
                "Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ));
            sock.write_all(resp.as_bytes()).await.expect("write");
        }
        requests
    });
    (format!("http://{addr}"), handle)
}

// -- contract ------------------------------------------------------------

#[test]
fn connector_identity() {
    let c = GitHubConnector::new();
    assert_eq!(c.id(), "github");
    assert_eq!(c.name(), "GitHub");
    assert_eq!(c.auth_kind(), "api_key");
    assert!(!c.description().is_empty());
}

#[test]
fn connect_url_gives_pat_instructions() {
    let c = GitHubConnector::new();
    let err = c.connect_url().unwrap_err();
    assert!(err.contains("personal access token"), "got: {err}");
    assert!(err.contains("github.com/settings/tokens"), "got: {err}");
    assert!(err.contains("repo"), "got: {err}");
    assert!(err.contains("read:user"), "got: {err}");
}

// -- schemas -------------------------------------------------------------

#[test]
fn schemas_are_valid() {
    let mut reg = ToolRegistry::default();
    GitHubConnector::new().register_tools(&mut reg);
    for name in ["github_repos", "github_issues", "github_search"] {
        let tool = reg.get(name).unwrap_or_else(|| panic!("tool '{name}' missing"));
        assert!(!tool.description().is_empty(), "empty description for {name}");
        let schema = tool.schema();
        let obj = schema
            .as_object()
            .unwrap_or_else(|| panic!("schema of {name} is not an object"));
        assert_eq!(obj.get("type").and_then(|t| t.as_str()), Some("object"));
        let props = obj
            .get("properties")
            .and_then(|p| p.as_object())
            .unwrap_or_else(|| panic!("schema of {name} lacks properties"));
        assert!(!props.is_empty(), "schema of {name} has no properties");
        for req in obj
            .get("required")
            .and_then(|r| r.as_array())
            .cloned()
            .unwrap_or_default()
        {
            let key = req.as_str().expect("required entry not a string");
            assert!(
                props.contains_key(key),
                "required arg '{key}' of {name} missing from properties"
            );
        }
    }
    // Toolset grouping.
    let in_set = reg.tools_in_toolset("github");
    assert_eq!(in_set.len(), 3, "toolset 'github': {in_set:?}");
}

// -- token helpers -------------------------------------------------------

#[tokio::test]
async fn token_helpers_roundtrip() {
    let _home = TestHome::new().await;
    assert!(load_token("github").is_none());
    save_token("github", "ghp_TEST").unwrap();
    assert_eq!(load_token("github").as_deref(), Some("ghp_TEST"));
    save_extra("github", "login", "octocat").unwrap();
    assert_eq!(load_extra("github", "login").as_deref(), Some("octocat"));
    // Token survives the extra write.
    assert_eq!(load_token("github").as_deref(), Some("ghp_TEST"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(token_path("github"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "token file mode = {mode:o}");
    }

    delete_token("github").unwrap();
    assert!(load_token("github").is_none());
    delete_token("github").unwrap(); // idempotent
}

// -- exchange (mock) -----------------------------------------------------

const USER_FIXTURE: &str = r#"{"login":"octocat","id":1,"type":"User"}"#;

#[tokio::test]
async fn exchange_code_ok_stores_token_and_login() {
    let _home = TestHome::new().await;
    let (base, handle) = mock_server(200, &[], USER_FIXTURE, 1).await;
    let mut c = GitHubConnector::with_api_base(&base);
    assert!(!c.is_connected());
    c.exchange_code("ghp_VALIDTOKEN123").await.unwrap();
    assert!(c.is_connected());
    assert_eq!(load_token("github").as_deref(), Some("ghp_VALIDTOKEN123"));
    assert_eq!(load_extra("github", "login").as_deref(), Some("octocat"));

    // Request carried the standard GitHub headers…
    let requests = handle.await.unwrap();
    let raw = &requests[0];
    assert!(raw.contains("GET /user "), "request line: {raw}");
    assert!(
        raw.to_lowercase()
            .contains("accept: application/vnd.github+json"),
        "accept header: {raw}"
    );
    assert!(
        raw.to_lowercase().contains("x-github-api-version: 2022-11-28"),
        "api version header: {raw}"
    );
    assert!(
        raw.to_lowercase().contains("authorization: bearer ghp_validtoken123"),
        "auth header: {raw}"
    );

    // …and Debug never leaks the token.
    let dbg = format!("{:?}", c);
    assert!(!dbg.contains("ghp_VALIDTOKEN123"), "token leaked: {dbg}");
    assert!(dbg.contains("<redacted>"), "got: {dbg}");
}

#[tokio::test]
async fn exchange_code_rejects_bad_token() {
    let _home = TestHome::new().await;
    let (base, _handle) =
        mock_server(401, &[], r#"{"message":"Bad credentials"}"#, 1).await;
    let mut c = GitHubConnector::with_api_base(&base);
    let err = c.exchange_code("ghp_WRONG").await.unwrap_err();
    assert!(err.contains("401"), "got: {err}");
    assert!(err.contains("NOT saved"), "got: {err}");
    assert!(!err.contains("ghp_WRONG"), "token leaked in error: {err}");
    assert!(!c.is_connected());
    assert!(load_token("github").is_none());
}

#[tokio::test]
async fn exchange_code_empty_pat_is_rejected_without_network() {
    let _home = TestHome::new().await;
    let mut c = GitHubConnector::new();
    let err = c.exchange_code("   ").await.unwrap_err();
    assert!(err.contains("empty"), "got: {err}");
}

#[tokio::test]
async fn disconnect_clears_token() {
    let _home = TestHome::new().await;
    let (base, _handle) = mock_server(200, &[], USER_FIXTURE, 1).await;
    let mut c = GitHubConnector::with_api_base(&base);
    c.exchange_code("ghp_X").await.unwrap();
    assert!(c.is_connected());
    c.disconnect().unwrap();
    assert!(!c.is_connected());
    assert!(load_token("github").is_none());
    c.disconnect().unwrap(); // idempotent
}

// -- honest degradation --------------------------------------------------

#[tokio::test]
async fn not_connected_is_honest() {
    let _home = TestHome::new().await;
    let tool = ReposTool::new("http://127.0.0.1:9".to_string());
    let err = tool
        .execute(serde_json::json!({}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not connected"), "got: {err}");
}

// -- repos tool (mock) ---------------------------------------------------

async fn connected_tool_home(pat: &str) -> TestHome {
    let home = TestHome::new().await;
    save_token("github", pat).unwrap();
    home
}

#[tokio::test]
async fn repos_lists_and_maps_fields() {
    let _home = connected_tool_home("ghp_T").await;
    let (base, handle) = mock_server(200, &[], REPOS_FIXTURE, 1).await;
    let tool = ReposTool::new(base);
    let out = tool.execute(serde_json::json!({})).await.unwrap();
    assert_eq!(out["count"], 2);
    let r0 = &out["repos"][0];
    assert_eq!(r0["full_name"], "octocat/Hello-World");
    assert_eq!(r0["description"], "My first repo");
    assert_eq!(r0["private"], false);
    assert_eq!(r0["html_url"], "https://github.com/octocat/Hello-World");
    assert_eq!(r0["updated_at"], "2026-10-01T12:00:00Z");
    // Null description stays null; private flag maps.
    assert!(out["repos"][1]["description"].is_null());
    assert_eq!(out["repos"][1]["private"], true);
    let raw = &handle.await.unwrap()[0];
    assert!(raw.contains("GET /user/repos?"), "request: {raw}");
    assert!(raw.contains("visibility=all"), "request: {raw}");
}

#[tokio::test]
async fn repos_clamps_per_page_to_100() {
    let _home = connected_tool_home("ghp_T").await;
    let (base, handle) = mock_server(200, &[], "[]", 1).await;
    let tool = ReposTool::new(base);
    tool.execute(serde_json::json!({"per_page": 500}))
        .await
        .unwrap();
    let raw = &handle.await.unwrap()[0];
    assert!(raw.contains("per_page=100"), "request: {raw}");
    assert!(!raw.contains("per_page=500"), "request: {raw}");
}

#[tokio::test]
async fn repos_rejects_bad_args() {
    let _home = connected_tool_home("ghp_T").await;
    let tool = ReposTool::new("http://127.0.0.1:9".to_string());
    for args in [
        serde_json::json!({"visibility": "everyone"}),
        serde_json::json!({"sort": "stars"}),
    ] {
        let err = tool.execute(args).await.unwrap_err();
        assert!(
            matches!(err, ToolError::InvalidArgs(_)),
            "expected InvalidArgs, got: {err}"
        );
    }
}

// -- issues tool (mock) --------------------------------------------------

#[tokio::test]
async fn issues_lists_and_maps_fields() {
    let _home = connected_tool_home("ghp_T").await;
    let (base, handle) = mock_server(200, &[], ISSUES_FIXTURE, 1).await;
    let tool = IssuesTool::new(base);
    let out = tool
        .execute(serde_json::json!({"owner": "octocat", "repo": "Hello-World"}))
        .await
        .unwrap();
    assert_eq!(out["repository"], "octocat/Hello-World");
    assert_eq!(out["count"], 2);
    let i0 = &out["issues"][0];
    assert_eq!(i0["number"], 42);
    assert_eq!(i0["title"], "Bug: crash on startup");
    assert_eq!(i0["state"], "open");
    assert_eq!(i0["user_login"], "octocat");
    assert_eq!(i0["labels"], serde_json::json!(["bug", "urgent"]));
    assert_eq!(out["issues"][1]["labels"], serde_json::json!([]));
    let raw = &handle.await.unwrap()[0];
    assert!(
        raw.contains("GET /repos/octocat/Hello-World/issues?"),
        "request: {raw}"
    );
}

#[tokio::test]
async fn issues_rejects_bad_args() {
    let _home = connected_tool_home("ghp_T").await;
    let tool = IssuesTool::new("http://127.0.0.1:9".to_string());
    // Missing required args.
    let err = tool
        .execute(serde_json::json!({"owner": "octocat"}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");
    // Bad state.
    let err = tool
        .execute(serde_json::json!({"owner": "o", "repo": "r", "state": "bogus"}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");
    // Path injection rejected.
    let err = tool
        .execute(serde_json::json!({"owner": "../etc", "repo": "r"}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");
}

// -- search tool (mock) --------------------------------------------------

#[tokio::test]
async fn search_repositories_summarizes() {
    let _home = connected_tool_home("ghp_T").await;
    let (base, handle) = mock_server(200, &[], SEARCH_REPOS_FIXTURE, 1).await;
    let tool = SearchTool::new(base);
    let out = tool
        .execute(serde_json::json!({"query": "language:rust stars:>50000"}))
        .await
        .unwrap();
    assert_eq!(out["kind"], "repositories");
    assert_eq!(out["total_count"], 2);
    let item = &out["items"][0];
    assert_eq!(item["full_name"], "rust-lang/rust");
    assert_eq!(item["stargazers_count"], 100000);
    assert_eq!(item["language"], "Rust");
    let raw = &handle.await.unwrap()[0];
    assert!(raw.contains("GET /search/repositories?"), "request: {raw}");
    assert!(raw.contains("q=language%3Arust"), "request: {raw}");
}

#[tokio::test]
async fn search_issues_extracts_repo() {
    let _home = connected_tool_home("ghp_T").await;
    let (base, _handle) = mock_server(200, &[], SEARCH_ISSUES_FIXTURE, 1).await;
    let tool = SearchTool::new(base);
    let out = tool
        .execute(serde_json::json!({"query": "crash", "kind": "issues"}))
        .await
        .unwrap();
    let item = &out["items"][0];
    assert_eq!(item["number"], 7);
    assert_eq!(item["repository"], "o/r");
}

#[tokio::test]
async fn search_code_summarizes() {
    let _home = connected_tool_home("ghp_T").await;
    let (base, _handle) = mock_server(200, &[], SEARCH_CODE_FIXTURE, 1).await;
    let tool = SearchTool::new(base);
    let out = tool
        .execute(serde_json::json!({"query": "fn main", "kind": "code"}))
        .await
        .unwrap();
    let item = &out["items"][0];
    assert_eq!(item["name"], "lib.rs");
    assert_eq!(item["path"], "src/lib.rs");
    assert_eq!(item["repository"], "o/r");
}

#[tokio::test]
async fn search_clamps_per_page_to_50() {
    let _home = connected_tool_home("ghp_T").await;
    let (base, handle) = mock_server(200, &[], SEARCH_REPOS_FIXTURE, 1).await;
    let tool = SearchTool::new(base);
    tool.execute(serde_json::json!({"query": "x", "per_page": 99}))
        .await
        .unwrap();
    let raw = &handle.await.unwrap()[0];
    assert!(raw.contains("per_page=50"), "request: {raw}");
}

#[tokio::test]
async fn search_rejects_bad_args() {
    let _home = connected_tool_home("ghp_T").await;
    let tool = SearchTool::new("http://127.0.0.1:9".to_string());
    let err = tool
        .execute(serde_json::json!({"kind": "repositories"}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");
    let err = tool
        .execute(serde_json::json!({"query": "x", "kind": "commits"}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidArgs(_)), "got: {err}");
}

// -- rate limits & status mapping (mock) ---------------------------------

#[tokio::test]
async fn rate_limit_exhausted_gives_clear_message() {
    let _home = connected_tool_home("ghp_T").await;
    let (base, _handle) = mock_server(
        403,
        &[("x-ratelimit-remaining", "0")],
        r#"{"message":"API rate limit exceeded for user."}"#,
        1,
    )
    .await;
    let tool = ReposTool::new(base);
    let err = tool.execute(serde_json::json!({})).await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("GitHub rate limit exceeded"), "got: {msg}");
    assert!(!msg.contains("ghp_T"), "token leaked: {msg}");
}

#[tokio::test]
async fn forbidden_without_rate_limit_is_not_a_rate_limit_error() {
    let _home = connected_tool_home("ghp_T").await;
    let (base, _handle) = mock_server(
        403,
        &[("x-ratelimit-remaining", "59")],
        r#"{"message":"Resource not accessible by integration"}"#,
        1,
    )
    .await;
    let tool = ReposTool::new(base);
    let err = tool.execute(serde_json::json!({})).await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("refused"), "got: {msg}");
    assert!(!msg.contains("rate limit exceeded"), "got: {msg}");
}

#[tokio::test]
async fn not_found_maps_cleanly() {
    let _home = connected_tool_home("ghp_T").await;
    let (base, _handle) =
        mock_server(404, &[], r#"{"message":"Not Found"}"#, 1).await;
    let tool = IssuesTool::new(base);
    let err = tool
        .execute(serde_json::json!({"owner": "o", "repo": "nope"}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::NotFound(_)), "got: {err}");
}

// -- pure parse units ----------------------------------------------------

#[test]
fn fixtures_parse_to_expected_summaries() {
    let repos: Value = serde_json::from_str(REPOS_FIXTURE).unwrap();
    let s = summarize_repo(&repos[0]);
    assert_eq!(s["full_name"], "octocat/Hello-World");
    assert_eq!(s["private"], false);

    let issues: Value = serde_json::from_str(ISSUES_FIXTURE).unwrap();
    let s = summarize_issue(&issues[0]);
    assert_eq!(s["user_login"], "octocat");
    assert_eq!(s["labels"], serde_json::json!(["bug", "urgent"]));

    let sr: Value = serde_json::from_str(SEARCH_REPOS_FIXTURE).unwrap();
    let s = summarize_search_item("repositories", &sr["items"][0]);
    assert_eq!(s["stargazers_count"], 100000);

    let si: Value = serde_json::from_str(SEARCH_ISSUES_FIXTURE).unwrap();
    let s = summarize_search_item("issues", &si["items"][0]);
    assert_eq!(s["repository"], "o/r");

    let sc: Value = serde_json::from_str(SEARCH_CODE_FIXTURE).unwrap();
    let s = summarize_search_item("code", &sc["items"][0]);
    assert_eq!(s["repository"], "o/r");

    assert_eq!(repo_from_api_url("https://api.github.com/repos/a/b"), "a/b");
    assert_eq!(repo_from_api_url("garbage"), "");
}

#[test]
fn validation_units() {
    assert_eq!(
        validate_enum("Open", &["open", "closed", "all"], "state").unwrap(),
        "open"
    );
    assert!(validate_enum("x", &["open"], "state").is_err());
    assert_eq!(validate_name("octocat", "owner").unwrap(), "octocat");
    assert_eq!(validate_name("my-repo.js", "repo").unwrap(), "my-repo.js");
    assert!(validate_name("", "owner").is_err());
    assert!(validate_name("../x", "owner").is_err());
    assert!(validate_name("a/b", "repo").is_err());
}

#[test]
fn check_status_units() {
    let ok = GhResponse {
        status: 200,
        rate_remaining: Some(60),
        body: Value::Null,
    };
    assert!(check_status(&ok).is_ok());

    let rl = GhResponse {
        status: 403,
        rate_remaining: Some(0),
        body: serde_json::json!({"message": "API rate limit exceeded"}),
    };
    let msg = check_status(&rl).unwrap_err().to_string();
    assert!(msg.contains("GitHub rate limit exceeded"), "got: {msg}");

    // 403 with a rate-limit message but no header also counts.
    let rl2 = GhResponse {
        status: 403,
        rate_remaining: None,
        body: serde_json::json!({"message": "rate limit exceeded"}),
    };
    assert!(check_status(&rl2)
        .unwrap_err()
        .to_string()
        .contains("GitHub rate limit exceeded"));

    let denied = GhResponse {
        status: 403,
        rate_remaining: Some(10),
        body: serde_json::json!({"message": "nope"}),
    };
    assert!(check_status(&denied)
        .unwrap_err()
        .to_string()
        .contains("refused"));

    let unauth = GhResponse {
        status: 401,
        rate_remaining: None,
        body: Value::Null,
    };
    assert!(check_status(&unauth)
        .unwrap_err()
        .to_string()
        .contains("401"));
}