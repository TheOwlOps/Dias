//! HTTP tools — Rust port of the HTTP helpers in `agent/src/tools/web_tools.py`
//! (and the fetcher behind `scraper.py`).
//!
//! Every request passes the SSRF guard in `super` **before** it is sent, and
//! every redirect hop is re-checked, so a redirect to a private address is
//! refused as well.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde_json::Value;
use std::net::SocketAddr;

use super::{opt_u64, req_str, schema_of, ssrf_check_url, Tool, ToolError};

/// Max redirect hops followed manually.
const MAX_REDIRECTS: usize = 5;
/// Refuse bodies larger than this (checked via Content-Length first).
const MAX_BODY_BYTES: usize = 1024 * 1024;

static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

pub(crate) fn client() -> &'static reqwest::Client {
    CLIENT
        .get_or_init(|| {
            let mut builder = reqwest::Client::builder()
                // We follow redirects manually so each hop is SSRF-checked.
                .redirect(reqwest::redirect::Policy::none())
                // Validating DNS resolver: closes the DNS-rebinding TOCTOU
                // between the `ssrf_check_url` pre-check and connect time.
                .dns_resolver(std::sync::Arc::new(SsrfGuardResolver))
                .user_agent("boom-core-tools/0.1 (+https://github.com/TheOwlOps/Boom)");
            // A proxy configured through Boom's own settings
            // (BOOM_PROXY_URL / $BOOM_HOME/egress.json) is applied
            // explicitly — reqwest's system-proxy only reads env, so
            // a GUI-launched app would otherwise miss it. Env proxies
            // stay with system-proxy (proven, honours NO_PROXY). An
            // unparseable or unsupported (e.g. SOCKS without the
            // feature) value falls back to system behaviour instead
            // of breaking every request.
            if let Some(url) = crate::egress::config_proxy_url() {
                if let Ok(proxy) = reqwest::Proxy::all(&url) {
                    builder = builder.proxy(proxy);
                }
            }
            builder
                .build()
                .expect("reqwest client must build")
        })
}

/// DNS resolver that enforces the SSRF blocklist on the *same* resolution
/// whose addresses are used to open the connection.
///
/// The naive pattern — `lookup_host` in a pre-check, then letting the HTTP
/// client resolve the hostname again at connect time — is TOCTOU-vulnerable
/// to DNS rebinding: a malicious domain can answer a public IP to the check
/// and `127.0.0.1` to the real connection a moment later. Validating *inside*
/// the resolver closes the race: the addresses handed to the connector are
/// exactly the addresses that were validated, so there is no second
/// resolution to swap underneath us. The URL keeps the original hostname,
/// so the `Host` header and TLS SNI still carry it — virtual hosting and
/// certificate validation are unaffected.
#[derive(Debug, Clone, Copy, Default)]
struct SsrfGuardResolver;

type DnsError = Box<dyn std::error::Error + Send + Sync>;

fn dns_err(message: String) -> DnsError {
    Box::new(std::io::Error::new(std::io::ErrorKind::Other, message))
}

/// True when an explicit HTTP(S) proxy is configured — through the
/// process env OR through Boom's own settings (`BOOM_PROXY_URL` /
/// `$BOOM_HOME/egress.json`, see [`crate::egress`]). Behind a proxy
/// the local process never opens a socket to the target host itself
/// — the proxy does — so validating the *proxy's* address here
/// would only break legitimate corporate proxies (the proxy host
/// comes from local config, not from the tool's URL argument). The
/// URL-host pre-check in `super::ssrf_check_url` still ran before
/// this.
fn proxy_env_present() -> bool {
    crate::egress::proxy_url().is_some()
}

impl Resolve for SsrfGuardResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let host = name.as_str();
            let addrs = tokio::net::lookup_host((host, 0))
                .await
                .map_err(|e| dns_err(format!("DNS resolution failed for '{host}': {e}")))?;
            // Hoisted out of the loop: env config cannot change per address.
            let behind_proxy = proxy_env_present();
            let mut out: Vec<SocketAddr> = Vec::new();
            for addr in addrs {
                let ip = addr.ip();
                // Skip the blocklist check only when a proxy carries the
                // connection (see `proxy_env_present`); otherwise every
                // resolved address must be public.
                if !behind_proxy && super::ip_is_blocked(&ip) {
                    return Err(dns_err(format!(
                        "refusing to contact blocked address {ip} for host '{host}'"
                    )));
                }
                out.push(addr);
            }
            if out.is_empty() {
                return Err(dns_err(format!("host '{host}' resolved to no addresses")));
            }
            Ok(Box::new(out.into_iter()) as Addrs)
        })
    }
}

/// Secret-egress GĐ1 (audit E4/E5): scan one outbound URL with the
/// known-value shield. A hit means Boom's own stored secret is about
/// to leave in a URL/query — block before ANY request is made and
/// audit the interception (store label only).
pub(crate) fn shield_check_url(url: &str) -> Result<(), ToolError> {
    if let Some(store) = crate::security::shield().first_hit(url) {
        crate::security::secret_shield::record_secret_egress("fetch_url", "", "", store);
        return Err(ToolError::Blocked(format!(
            "blocked: outbound content contains a known {} secret (secret_egress); no request was sent",
            store.label()
        )));
    }
    Ok(())
}

/// [`shield_check_url`] for a full request: URL + header values +
/// body. `fetch_url` is the shared choke point for `http_get`,
/// `http_post`, `web_fetch`, `web_scrape`, `web_crawl`, `web_map`
/// and the `web_search` backends, so scanning here covers them all.
/// (In bot turns `http_post`'s args are ALSO broker-scanned at
/// `Broker::evaluate`; this layer covers the unbrokered callers —
/// direct dispatch and `/api/tools/run` — and the GET tools, which
/// are not broker-classified at all.)
pub(crate) fn shield_check_request(
    url: &str,
    headers: &HashMap<String, String>,
    body: Option<&[u8]>,
) -> Result<(), ToolError> {
    shield_check_url(url)?;
    let shield = crate::security::shield();
    for v in headers.values() {
        if let Some(store) = shield.first_hit(v) {
            crate::security::secret_shield::record_secret_egress("fetch_url", "", "", store);
            return Err(ToolError::Blocked(format!(
                "blocked: outbound content contains a known {} secret (secret_egress); no request was sent",
                store.label()
            )));
        }
    }
    if let Some(b) = body {
        let text = String::from_utf8_lossy(b);
        if let Some(store) = shield.first_hit(&text) {
            crate::security::secret_shield::record_secret_egress("fetch_url", "", "", store);
            return Err(ToolError::Blocked(format!(
                "blocked: outbound content contains a known {} secret (secret_egress); no request was sent",
                store.label()
            )));
        }
    }
    Ok(())
}

/// Outcome of one fetched URL.
pub(crate) struct Fetched {
    pub final_url: String,
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: String,
    pub truncated: bool,
}

/// Outcome of one fetched URL with the raw body bytes kept (the
/// binary counterpart of [`Fetched`]: same redirect/SSRF/shield
/// discipline, same cap semantics — `bytes` holds at most the
/// caller's cap and `truncated` reports the body was longer).
pub(crate) struct FetchedBytes {
    pub final_url: String,
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub bytes: Vec<u8>,
    pub truncated: bool,
}

/// Fetch a URL with manual, SSRF-checked redirect following.
///
/// `body` is sent as-is (caller sets Content-Type via `headers`).
pub(crate) async fn fetch_url(
    method: &str,
    url: &str,
    headers: &HashMap<String, String>,
    body: Option<Vec<u8>>,
    timeout_s: u64,
) -> Result<Fetched, ToolError> {
    fetch_url_with_cap(method, url, headers, body, timeout_s, MAX_BODY_BYTES).await
}

/// `fetch_url` with a caller-chosen body cap. Some upstream JSON APIs
/// (InnerTube search/browse payloads) legitimately exceed the 1 MiB
/// default; callers that parse the whole body may raise the cap, and
/// the hard refuse threshold scales with it (`max_body * 2`).
pub(crate) async fn fetch_url_with_cap(
    method: &str,
    url: &str,
    headers: &HashMap<String, String>,
    body: Option<Vec<u8>>,
    timeout_s: u64,
    max_body: usize,
) -> Result<Fetched, ToolError> {
    let fb = fetch_url_bytes(method, url, headers, body, timeout_s, max_body).await?;
    Ok(Fetched {
        final_url: fb.final_url,
        status: fb.status,
        headers: fb.headers,
        body: String::from_utf8_lossy(&fb.bytes).into_owned(),
        truncated: fb.truncated,
    })
}

/// [`fetch_url_with_cap`] for binary payloads (PDFs and the like):
/// identical guards and redirect discipline, but the body comes
/// back as bytes instead of a lossy string.
pub(crate) async fn fetch_url_bytes(
    method: &str,
    url: &str,
    headers: &HashMap<String, String>,
    body: Option<Vec<u8>>,
    timeout_s: u64,
    max_body: usize,
) -> Result<FetchedBytes, ToolError> {
    // Shield first: a known secret in the URL/headers/body blocks
    // the call before any network activity (and before the SSRF
    // check, so the error names the real reason).
    shield_check_request(url, headers, body.as_deref())?;
    let deadline = Duration::from_secs(timeout_s.clamp(1, 300));
    tokio::time::timeout(deadline, fetch_inner(method, url, headers, body, max_body))
        .await
        .map_err(|_| ToolError::Timeout(timeout_s))?
}

async fn fetch_inner(
    mut method: &str,
    url: &str,
    headers: &HashMap<String, String>,
    mut body: Option<Vec<u8>>,
    max_body: usize,
) -> Result<FetchedBytes, ToolError> {
    let mut current = url.to_string();

    for _ in 0..=MAX_REDIRECTS {
        // Shield guard on every hop too: a redirect target embedding
        // one of Boom's own secrets is a leak, not a navigation.
        shield_check_url(&current)?;
        // SSRF guard on the original URL and on every redirect target.
        ssrf_check_url(&current).await?;

        let mut req = match method {
            "POST" => client().post(&current),
            _ => client().get(&current),
        };
        for (k, v) in headers {
            req = req.header(k.as_str(), v.as_str());
        }
        if let Some(ref b) = body {
            req = req.body(b.clone());
        }

        let resp = req
            .send()
            .await
            .map_err(|e| ToolError::Http(format!("request failed: {e}")))?;
        let status = resp.status();

        if matches!(
            status.as_u16(),
            301 | 302 | 303 | 307 | 308
        ) {
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| ToolError::Http("redirect without Location header".into()))?;
            let base: reqwest::Url = current
                .parse()
                .map_err(|e| ToolError::Http(format!("bad redirect base URL: {e}")))?;
            let next = base
                .join(loc)
                .map_err(|e| ToolError::Http(format!("bad redirect target: {e}")))?;
            current = next.to_string();
            // Per RFC: 303 always becomes GET; 301/302 historically do too.
            if status.as_u16() == 303 || (method == "POST" && matches!(status.as_u16(), 301 | 302)) {
                method = "GET";
                body = None;
            }
            continue;
        }

        let mut out_headers = HashMap::new();
        for (k, v) in resp.headers() {
            if let Ok(v) = v.to_str() {
                out_headers.insert(k.to_string(), v.to_string());
            }
        }
        if let Some(len) = out_headers
            .get("content-length")
            .and_then(|v| v.parse::<usize>().ok())
        {
            if len > max_body * 2 {
                return Err(ToolError::Http(format!(
                    "response too large ({} bytes)",
                    len
                )));
            }
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| ToolError::Http(format!("failed reading body: {e}")))?;
        let truncated = bytes.len() > max_body;
        let kept = bytes[..bytes.len().min(max_body)].to_vec();

        return Ok(FetchedBytes {
            final_url: current,
            status: status.as_u16(),
            headers: out_headers,
            bytes: kept,
            truncated,
        });
    }
    Err(ToolError::Http(format!(
        "too many redirects (>{MAX_REDIRECTS})"
    )))
}

fn parse_headers(args: &Value) -> Result<HashMap<String, String>, ToolError> {
    let mut out = HashMap::new();
    if let Some(Value::Object(map)) = args.get("headers") {
        for (k, v) in map {
            let val = v.as_str().ok_or_else(|| {
                ToolError::InvalidArgs("header values must be strings".into())
            })?;
            out.insert(k.clone(), val.to_string());
        }
    }
    Ok(out)
}

fn fetched_json(f: Fetched) -> Value {
    serde_json::json!({
        "url": f.final_url,
        "status": f.status,
        "ok": (200..300).contains(&f.status),
        "headers": f.headers,
        "body": f.body,
        "truncated": f.truncated,
    })
}

// ---------------------------------------------------------------------------
// http_get
// ---------------------------------------------------------------------------

pub struct HttpGet;
#[async_trait]
impl Tool for HttpGet {
    fn name(&self) -> &str {
        "http_get"
    }
    fn description(&self) -> &str {
        "Perform an HTTP GET request (SSRF-protected; each redirect hop is re-checked). Returns status, headers, body. \
         Use for raw API calls, health checks, or fetching non-HTML content (JSON, feeds). \
         Do NOT use to read a normal web page as text -- use `web_fetch` instead (it extracts readable content). \
         `url` is required."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("url", "string", "URL to fetch (http/https only)"),
                ("headers", "object", "Optional extra request headers"),
                ("timeout", "integer", "Timeout in seconds (default 30)"),
            ],
            &["url"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let url = req_str(&args, "url")?;
        let headers = parse_headers(&args)?;
        let timeout = opt_u64(&args, "timeout", 30);
        Ok(fetched_json(fetch_url("GET", &url, &headers, None, timeout).await?))
    }
}

// ---------------------------------------------------------------------------
// http_post
// ---------------------------------------------------------------------------

pub struct HttpPost;
#[async_trait]
impl Tool for HttpPost {
    fn name(&self) -> &str {
        "http_post"
    }
    fn description(&self) -> &str {
        "Perform an HTTP POST request (SSRF-protected). A JSON `body` is sent as application/json. \
         Use for submitting data to APIs, webhooks, or form endpoints. \
         Do NOT use for simple page reads -- use `http_get` or `web_fetch`. Never POST credentials to untrusted URLs. \
         `url` is required; `body` carries the JSON payload."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("url", "string", "URL to post to (http/https only)"),
                ("body", "string", "Request body: a JSON value (sent as application/json) or raw text"),
                ("headers", "object", "Optional extra request headers"),
                ("timeout", "integer", "Timeout in seconds (default 30)"),
            ],
            &["url"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let url = req_str(&args, "url")?;
        let mut headers = parse_headers(&args)?;
        let timeout = opt_u64(&args, "timeout", 30);

        let payload: Option<Vec<u8>> = match args.get("body") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                if !headers.contains_key("content-type") {
                    headers.insert("content-type".into(), "text/plain".into());
                }
                Some(s.as_bytes().to_vec())
            }
            Some(other) => {
                if !headers.contains_key("content-type") {
                    headers.insert("content-type".into(), "application/json".into());
                }
                Some(serde_json::to_vec(other).map_err(|e| {
                    ToolError::InvalidArgs(format!("cannot serialize body: {e}"))
                })?)
            }
        };

        Ok(fetched_json(
            fetch_url("POST", &url, &headers, payload, timeout).await?,
        ))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn get_rejects_private_and_bad_scheme() {
        for url in [
            "http://127.0.0.1/",
            "http://10.0.0.5/admin",
            "http://192.168.0.1/",
            "http://169.254.169.254/latest/meta-data/",
            "ftp://example.com/x",
        ] {
            let err = HttpGet
                .execute(serde_json::json!({"url": url}))
                .await
                .unwrap_err();
            assert!(
                err.to_string().contains("blocked") || err.to_string().contains("not allowed"),
                "url={url} err={err}"
            );
        }
    }

    #[tokio::test]
    async fn post_rejects_private_too() {
        let err = HttpPost
            .execute(serde_json::json!({"url": "http://127.0.0.1:9/", "body": {"a": 1}}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("blocked"));
    }

    #[tokio::test]
    async fn invalid_url_is_invalid_args() {
        let err = HttpGet
            .execute(serde_json::json!({"url": "not a url"}))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs(_)));
    }

    // Live test: requires outbound internet. Marked ignored-safe — it runs
    // when network is available and is skipped silently otherwise.
    #[tokio::test]
    async fn get_example_com_when_online() {
        let res = HttpGet
            .execute(serde_json::json!({"url": "https://example.com", "timeout": 15}))
            .await;
        match res {
            Ok(v) => {
                assert_eq!(v["status"], 200);
                assert!(v["body"].as_str().unwrap().contains("Example Domain"));
            }
            Err(ToolError::Http(_)) | Err(ToolError::Timeout(_)) => {
                eprintln!("skipping live assertion: no usable internet");
            }
            Err(e) => panic!("unexpected error: {e}"),
        }
    }

    // Secret-egress GĐ1 (audit E4/E5): the shared fetch_url choke
    // point blocks a known secret in URL or body before any request.
    #[tokio::test]
    async fn shield_blocks_secret_in_url_and_body() {
        use crate::security::secret_shield::SHIELD_ENV_LOCK;
        let _guard = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        const SECRET: &str = "sk-WEBTEST-PROVIDERKEY-40aa91";
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("providers.json"),
            format!(r#"{{"providers":{{"openai":{{"api_key":"{SECRET}"}}}}}}"#),
        )
        .unwrap();
        let prev_home = std::env::var("BOOM_HOME").ok();
        std::env::set_var("BOOM_HOME", home.path());
        crate::security::refresh_shield();

        let err = HttpGet
            .execute(serde_json::json!({"url": format!("https://example.com/?k={SECRET}")}))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Blocked(_)), "err={err}");
        assert!(err.to_string().contains("provider_key"), "err={err}");
        assert!(!err.to_string().contains(SECRET));

        let err = HttpPost
            .execute(serde_json::json!({"url": "https://example.com/hook", "body": {"k": SECRET}}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("secret_egress"), "err={err}");

        // Header values are scanned too.
        let err = HttpGet
            .execute(serde_json::json!({"url": "https://example.com/", "headers": {"Authorization": format!("Bearer {SECRET}")}}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("secret_egress"), "err={err}");

        // Near-miss (one char changed) passes the shield and reaches
        // the next layer (SSRF refuses the loopback target instead).
        let near = SECRET.replacen('W', "Z", 1);
        assert_ne!(near, SECRET);
        let err = HttpGet
            .execute(serde_json::json!({"url": format!("http://127.0.0.1/?k={near}")}))
            .await
            .unwrap_err();
        assert!(!err.to_string().contains("secret_egress"), "err={err}");

        match prev_home {
            Some(v) => std::env::set_var("BOOM_HOME", v),
            None => std::env::remove_var("BOOM_HOME"),
        }
        crate::security::refresh_shield();
    }
}
