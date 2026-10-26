//! Egress proxy support — Boom's own way out through a proxy.
//!
//! Why this module exists: Boom runs in places where direct internet
//! is blocked or filtered (corporate LANs, sandboxed VMs, countries
//! with walled search engines) and the ONLY route out is an HTTP(S)
//! proxy. Before this module, proxy support was accidental:
//! `reqwest`'s system-proxy feature picked up env vars for some
//! tools, the browser sidecar had its own JS relay, and subprocesses
//! inherited whatever environment the desktop app happened to be
//! launched with — a GUI-launched Boom has no shell env at all, so
//! on a restricted network everything silently timed out.
//!
//! Resolution order (first non-empty wins):
//! 1. `BOOM_PROXY_URL` env — Boom's explicit setting.
//! 2. `$BOOM_HOME/egress.json` → `{"proxy_url": "http://user:pass@host:3128"}`
//!    (so a GUI-launched app can be configured without a shell).
//! 3. Standard env: `https_proxy`, `HTTPS_PROXY`, `http_proxy`,
//!    `HTTP_PROXY`, `all_proxy`, `ALL_PROXY`.
//!
//! Consumers:
//! * [`config_proxy_url`] (sources 1–2 only) feeds `reqwest` clients
//!   explicitly in `tools::http`; env proxies (source 3) are left to
//!   reqwest's system-proxy handling, which is proven and honours
//!   `NO_PROXY` itself.
//! * [`local_proxy_url`] is the address handed to subprocesses
//!   (browser sidecar, bridges): when the upstream proxy carries
//!   credentials, a process-wide local CONNECT relay is started
//!   (below) and its credential-free `127.0.0.1` URL is returned —
//!   Chromium only answers 407 challenges instead of sending
//!   preemptive auth, so without the relay its tunnels die with
//!   `ERR_TUNNEL_CONNECTION_FAILED` (the pattern the browser
//!   sidecar's JS relay proved; this is the same relay, owned by the
//!   core so every consumer shares one). Without credentials the
//!   upstream URL is returned as-is. SOCKS proxies are returned
//!   as-is too (the relay speaks HTTP CONNECT only; Chromium
//!   handles SOCKS natively).
//!
//! The proxy password is a secret: it is never logged, never put in
//! a tool result, and [`redacted`] is the only display form.

use std::sync::OnceLock;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Config-file sources only: `BOOM_PROXY_URL` env, then
/// `$BOOM_HOME/egress.json`. Returns the raw URL (credentials
/// included) — handle with care, never log it.
pub fn config_proxy_url() -> Option<String> {
    resolve_from(&mut |key| std::env::var(key).ok(), &read_egress_file())
}

/// The full resolution chain (config sources + standard proxy env).
pub fn proxy_url() -> Option<String> {
    resolve_from(&mut |key| std::env::var(key).ok(), &read_egress_file())
}

/// Pure resolution core, split out so tests can drive it without
/// touching process env or the filesystem.
fn resolve_from(
    get_env: &mut dyn FnMut(&str) -> Option<String>,
    file: &Option<serde_json::Value>,
) -> Option<String> {
    let clean = |v: Option<String>| {
        v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    };
    if let Some(v) = clean(get_env("BOOM_PROXY_URL")) {
        return Some(v);
    }
    if let Some(v) = file
        .as_ref()
        .and_then(|f| f.get("proxy_url"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Some(v);
    }
    for key in [
        "https_proxy",
        "HTTPS_PROXY",
        "http_proxy",
        "HTTP_PROXY",
        "all_proxy",
        "ALL_PROXY",
    ] {
        if let Some(v) = clean(get_env(key)) {
            return Some(v);
        }
    }
    None
}

fn read_egress_file() -> Option<serde_json::Value> {
    let path = crate::server::state::boom_home_dir().join("egress.json");
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Display form of a proxy URL with the password masked:
/// `http://user:***@host:3128`. Unparseable values are masked whole.
pub fn redacted(url: &str) -> String {
    let parsed = reqwest::Url::parse(url);
    match parsed {
        Ok(mut u) => {
            if u.password().is_some() {
                let _ = u.set_password(Some("***"));
            }
            u.to_string()
        }
        Err(_) => "***".to_string(),
    }
}

/// True when `url` carries credentials (username or password).
fn has_credentials(url: &str) -> bool {
    reqwest::Url::parse(url)
        .map(|u| !u.username().is_empty() || u.password().is_some())
        .unwrap_or(false)
}

/// True for `http`/`https` proxy URLs (the relay's dialect).
fn is_http_proxy(url: &str) -> bool {
    reqwest::Url::parse(url)
        .map(|u| matches!(u.scheme(), "http" | "https"))
        .unwrap_or(false)
}

/// Whether `host` is exempted by the `NO_PROXY`/`no_proxy` env
/// (comma/space separated; suffix match; `*` exempts everything).
pub fn no_proxy_matches(host: &str) -> bool {
    let raw = std::env::var("NO_PROXY")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var("no_proxy").ok())
        .unwrap_or_default();
    no_proxy_matches_in(&raw, host)
}

fn no_proxy_matches_in(list: &str, host: &str) -> bool {
    let host = host.trim().trim_start_matches('.').to_lowercase();
    for entry in list.split(|c| c == ',' || c == ' ') {
        let e = entry.trim().trim_start_matches('.').to_lowercase();
        if e.is_empty() {
            continue;
        }
        if e == "*" || host == e || host.ends_with(&format!(".{e}")) {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Local CONNECT relay (preemptive-auth)
// ---------------------------------------------------------------------------

static RELAY_PORT: OnceLock<std::sync::Mutex<Option<u16>>> = OnceLock::new();

/// The proxy address subprocesses should use, starting the local
/// relay first when the upstream needs credentials. `None` when no
/// proxy is configured at all. Async because the relay binds a port;
/// repeated calls return the same relay.
pub async fn local_proxy_url() -> Option<String> {
    let upstream = proxy_url()?;
    if !is_http_proxy(&upstream) || !has_credentials(&upstream) {
        return Some(upstream);
    }
    let slot = RELAY_PORT.get_or_init(|| std::sync::Mutex::new(None));
    if let Some(port) = *slot.lock().unwrap() {
        return Some(format!("http://127.0.0.1:{port}"));
    }
    let port = start_relay(upstream).await?;
    *slot.lock().unwrap() = Some(port);
    Some(format!("http://127.0.0.1:{port}"))
}

/// Split a proxy URL into (host, port, basic-auth header value).
fn upstream_parts(url: &str) -> Option<(String, u16, String)> {
    let u = reqwest::Url::parse(url).ok()?;
    let host = u.host_str()?.to_string();
    let port = u.port_or_known_default().unwrap_or(3128);
    let user = url_decode(u.username());
    let pass = u.password().map(url_decode).unwrap_or_default();
    use base64::Engine;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
    Some((host, port, auth))
}

fn url_decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut bytes = s.as_bytes().iter();
    while let Some(&b) = bytes.next() {
        if b == b'%' {
            let hi = bytes.next().copied().unwrap_or(b'0');
            let lo = bytes.next().copied().unwrap_or(b'0');
            let hex = |c: u8| match c {
                b'0'..=b'9' => c - b'0',
                b'a'..=b'f' => c - b'a' + 10,
                b'A'..=b'F' => c - b'A' + 10,
                _ => 0,
            };
            out.push((hex(hi) * 16 + hex(lo)) as char);
        } else if b == b'+' {
            out.push(' ');
        } else {
            out.push(b as char);
        }
    }
    out
}

/// Read one HTTP head (up to the blank line) from `stream`; returns
/// the head bytes plus any bytes already read past it.
async fn read_head(stream: &mut TcpStream) -> std::io::Result<(Vec<u8>, Vec<u8>)> {
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut chunk = [0u8; 2048];
    loop {
        if let Some(idx) = find_subslice(&buf, b"\r\n\r\n") {
            let rest = buf.split_off(idx + 4);
            return Ok((buf, rest));
        }
        if buf.len() > 32 * 1024 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "proxy request head too large",
            ));
        }
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "client closed before sending a full request head",
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|w| w == needle)
}

/// Handle one relay client connection against the upstream proxy.
async fn relay_conn(mut client: TcpStream, upstream: String) {
    let (host, port, auth) = match upstream_parts(&upstream) {
        Some(p) => p,
        None => return,
    };
    let (head, rest) = match read_head(&mut client).await {
        Ok(v) => v,
        Err(_) => return,
    };
    let head_text = String::from_utf8_lossy(&head).into_owned();
    let mut lines = head_text.split("\r\n");
    let request_line = lines.next().unwrap_or("").to_string();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    if target.is_empty() {
        return;
    }
    let mut up = match TcpStream::connect((host.as_str(), port)).await {
        Ok(s) => s,
        Err(_) => {
            let _ = client
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n")
                .await;
            return;
        }
    };
    if method.eq_ignore_ascii_case("CONNECT") {
        let req = format!(
            "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nProxy-Authorization: Basic {auth}\r\nProxy-Connection: keep-alive\r\n\r\n"
        );
        if up.write_all(req.as_bytes()).await.is_err() {
            return;
        }
        // Read the upstream's response head; only a 200 opens the tunnel.
        let (resp_head, resp_rest) = match read_head(&mut up).await {
            Ok(v) => v,
            Err(_) => return,
        };
        let status_line = String::from_utf8_lossy(&resp_head)
            .lines()
            .next()
            .unwrap_or("")
            .to_string();
        if !status_line.contains(" 200 ") && !status_line.ends_with(" 200") {
            let _ = client
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n")
                .await;
            return;
        }
        if client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .is_err()
        {
            return;
        }
        if !resp_rest.is_empty() {
            let _ = client.write_all(&resp_rest).await;
        }
        if !rest.is_empty() {
            let _ = up.write_all(&rest).await;
        }
        let _ = tokio::io::copy_bidirectional(&mut client, &mut up).await;
    } else {
        // Plain-HTTP proxying: forward the request verbatim, with
        // the auth header injected and any client-sent one replaced.
        let mut fwd = String::new();
        fwd.push_str(&request_line);
        fwd.push_str("\r\n");
        for line in lines {
            if line.is_empty() {
                continue;
            }
            let lower = line.to_lowercase();
            if lower.starts_with("proxy-authorization:") || lower.starts_with("proxy-connection:") {
                continue;
            }
            fwd.push_str(line);
            fwd.push_str("\r\n");
        }
        fwd.push_str(&format!("Proxy-Authorization: Basic {auth}\r\n"));
        fwd.push_str("Proxy-Connection: keep-alive\r\n\r\n");
        if up.write_all(fwd.as_bytes()).await.is_err() {
            return;
        }
        if !rest.is_empty() {
            let _ = up.write_all(&rest).await;
        }
        let _ = tokio::io::copy_bidirectional(&mut client, &mut up).await;
    }
}

/// Bind the relay on an ephemeral loopback port and serve forever
/// (detached task). Returns the port.
async fn start_relay(upstream: String) -> Option<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.ok()?;
    let port = listener.local_addr().ok()?.port();
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let up = upstream.clone();
                    tokio::spawn(relay_conn(stream, up));
                }
                Err(_) => break,
            }
        }
    });
    Some(port)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn env_map(pairs: &[(&str, &str)]) -> impl FnMut(&str) -> Option<String> {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k: &str| map.get(k).cloned()
    }

    #[test]
    fn resolve_prefers_boom_proxy_url_then_file_then_env() {
        let file = serde_json::json!({"proxy_url": "http://file-proxy:3128"});
        let mut env = env_map(&[
            ("BOOM_PROXY_URL", "http://boom:1"),
            ("https_proxy", "http://env:2"),
        ]);
        assert_eq!(
            resolve_from(&mut env, &Some(file.clone())).as_deref(),
            Some("http://boom:1")
        );
        let mut env = env_map(&[("https_proxy", "http://env:2")]);
        assert_eq!(
            resolve_from(&mut env, &Some(file.clone())).as_deref(),
            Some("http://file-proxy:3128")
        );
        let mut env = env_map(&[("https_proxy", "http://env:2")]);
        assert_eq!(
            resolve_from(&mut env, &None).as_deref(),
            Some("http://env:2")
        );
        let mut env = env_map(&[]);
        assert_eq!(resolve_from(&mut env, &None), None);
        // Empty strings count as unset.
        let mut env = env_map(&[("BOOM_PROXY_URL", "  "), ("http_proxy", "http://h:3")]);
        assert_eq!(
            resolve_from(&mut env, &None).as_deref(),
            Some("http://h:3")
        );
    }

    #[test]
    fn redaction_masks_password_only() {
        assert_eq!(
            redacted("http://user:secret@proxy.local:3128"),
            "http://user:***@proxy.local:3128/"
        );
        assert_eq!(
            redacted("http://proxy.local:3128"),
            "http://proxy.local:3128/"
        );
        assert_eq!(redacted("not a url"), "***");
    }

    #[test]
    fn no_proxy_suffix_matching() {
        assert!(no_proxy_matches_in("localhost,127.0.0.1", "localhost"));
        assert!(no_proxy_matches_in("example.com", "www.example.com"));
        assert!(no_proxy_matches_in(".example.com", "example.com"));
        assert!(no_proxy_matches_in("*", "anything.dev"));
        assert!(!no_proxy_matches_in("example.com", "badexample.com"));
        assert!(!no_proxy_matches_in("", "example.com"));
    }

    /// End-to-end relay test, fully offline: a fake upstream proxy
    /// demands the exact preemptive auth header, answers CONNECT
    /// with 200, and pipes to a local echo server; the client goes
    /// through the relay and must get its bytes echoed back.
    #[tokio::test]
    async fn relay_tunnels_connect_with_preemptive_auth() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // Echo server (the CONNECT target).
        let echo = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let echo_port = echo.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = echo.accept().await.unwrap();
            let mut buf = [0u8; 64];
            let n = s.read(&mut buf).await.unwrap();
            s.write_all(&buf[..n]).await.unwrap();
        });
        // Fake upstream proxy: checks auth, connects to the target.
        let proxy = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let proxy_port = proxy.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = proxy.accept().await.unwrap();
            let (head, _rest) = read_head(&mut s).await.unwrap();
            let text = String::from_utf8_lossy(&head).into_owned();
            assert!(
                text.starts_with("CONNECT 127.0.0.1:"),
                "expected CONNECT, got: {text}"
            );
            // base64("alice:s3cret") precomputed.
            assert!(
                text.contains("Proxy-Authorization: Basic YWxpY2U6czNjcmV0"),
                "preemptive auth missing: {text}"
            );
            let target = text
                .split_whitespace()
                .nth(1)
                .unwrap()
                .to_string();
            let mut backend = TcpStream::connect(target.as_str()).await.unwrap();
            s.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
            let _ = tokio::io::copy_bidirectional(&mut s, &mut backend).await;
        });
        // The relay under test.
        let upstream = format!("http://alice:s3cret@127.0.0.1:{proxy_port}");
        let relay_port = start_relay(upstream).await.expect("relay binds");
        // Client: CONNECT through the relay to the echo server.
        let mut c = TcpStream::connect(("127.0.0.1", relay_port)).await.unwrap();
        c.write_all(
            format!("CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\nHost: 127.0.0.1:{echo_port}\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        let (head, _rest) = read_head(&mut c).await.unwrap();
        let head_text = String::from_utf8_lossy(&head).into_owned();
        assert!(head_text.contains(" 200 "), "relay refused tunnel: {head_text}");
        c.write_all(b"ping-through-proxy").await.unwrap();
        let mut buf = [0u8; 18];
        c.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping-through-proxy");
    }

    #[tokio::test]
    async fn relay_reports_502_when_upstream_refuses() {
        use tokio::io::AsyncWriteExt;
        // Upstream that always answers 407.
        let proxy = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let proxy_port = proxy.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = proxy.accept().await.unwrap();
            let _ = read_head(&mut s).await.unwrap();
            s.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n")
                .await
                .unwrap();
        });
        let upstream = format!("http://alice:wrong@127.0.0.1:{proxy_port}");
        let relay_port = start_relay(upstream).await.expect("relay binds");
        let mut c = TcpStream::connect(("127.0.0.1", relay_port)).await.unwrap();
        c.write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
            .await
            .unwrap();
        let (head, _rest) = read_head(&mut c).await.unwrap();
        let head_text = String::from_utf8_lossy(&head).into_owned();
        assert!(head_text.contains(" 502 "), "expected 502, got: {head_text}");
    }
}
