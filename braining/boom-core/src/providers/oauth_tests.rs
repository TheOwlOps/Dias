//! Regression tests for the OAuth refresh flow.
//!
//! Bug (2026-10-20): `refresh_token()` parsed the refresh response with
//! the same parser as the initial exchange, which REQUIRES a
//! `refresh_token` field. Google/OpenAI/Anthropic never return one on
//! refresh, so every token refresh failed with "no refresh token
//! returned — re-authenticate" and OAuth providers (gemini-oauth,
//! claude-oauth, codex-oauth) could never chat after the first hour.

use super::oauth::{
    access_token, apply_refresh_response, decode_jwt_payload, exchange_code,
    fill_email_from_userinfo_at, identity_from_token_response, refresh_token,
    should_clear_on_refresh_failure, tokens_from_json, OAuthConfig, OAuthTokens, Pkce,
};
use serde_json::{json, Value};

fn stored() -> OAuthTokens {
    OAuthTokens {
        refresh_token: "old-refresh".to_string(),
        access_token: "old-access".to_string(),
        expires_at: 0,
        email: String::new(),
        account_id: String::new(),
    }
}

#[test]
fn refresh_without_new_refresh_token_keeps_the_stored_one() {
    // Exactly what Google returns on refresh: no refresh_token field.
    let mut tokens = stored();
    let v = json!({ "access_token": "new-access", "expires_in": 3599 });
    apply_refresh_response(&mut tokens, &v).expect("refresh must succeed");
    assert_eq!(tokens.access_token, "new-access");
    assert_eq!(tokens.refresh_token, "old-refresh");
    assert!(tokens.expires_at > 0);
}

#[test]
fn refresh_adopts_a_rotated_refresh_token_when_present() {
    let mut tokens = stored();
    let v = json!({
        "access_token": "new-access",
        "expires_in": 3600,
        "refresh_token": "rotated-refresh"
    });
    apply_refresh_response(&mut tokens, &v).expect("refresh must succeed");
    assert_eq!(tokens.refresh_token, "rotated-refresh");
}

#[test]
fn refresh_without_access_token_is_an_error() {
    let mut tokens = stored();
    let v = json!({ "expires_in": 3600 });
    assert!(apply_refresh_response(&mut tokens, &v).is_err());
}

#[test]
fn base64_url_encode_matches_rfc4648_vectors() {
    // RFC 4648 test vectors (url-safe alphabet differs only for +/):
    // partial final groups are where a hand-rolled encoder breaks.
    assert_eq!(super::oauth::base64_url_encode(b""), "");
    assert_eq!(super::oauth::base64_url_encode(b"f"), "Zg");
    assert_eq!(super::oauth::base64_url_encode(b"fo"), "Zm8");
    assert_eq!(super::oauth::base64_url_encode(b"foo"), "Zm9v");
    assert_eq!(super::oauth::base64_url_encode(b"foob"), "Zm9vYg");
    assert_eq!(super::oauth::base64_url_encode(b"fooba"), "Zm9vYmE");
    assert_eq!(super::oauth::base64_url_encode(b"foobar"), "Zm9vYmFy");
}

#[test]
fn pkce_challenge_matches_rfc7636_vector() {
    // RFC 7636 Appendix B known-answer: this exact verifier must
    // produce this exact challenge, or providers reject the exchange.
    assert_eq!(
        super::oauth::pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

#[test]
fn generated_pkce_pair_verifies() {
    let p = super::oauth::Pkce::generate();
    assert_eq!(super::oauth::pkce_challenge(&p.verifier), p.challenge);
    assert_eq!(p.challenge.len(), 43); // 32 bytes -> 43 base64url chars
}

// ---------------------------------------------------------------------------
// Identity capture (status email gap): the token record used to hardcode
// `email: ""`, so the status route showed no account even when connected.
// Identity now comes from the token response itself — the `id_token`
// claims (decoded WITHOUT signature verification, display only) or
// identity fields on the response body.
// ---------------------------------------------------------------------------

/// Build a fixture JWT (unsigned — decode never verifies) carrying
/// `payload` as its claims.
fn fixture_jwt(payload: &Value) -> String {
    let header = super::oauth::base64_url_encode(br#"{"alg":"none","typ":"JWT"}"#);
    let body = super::oauth::base64_url_encode(payload.to_string().as_bytes());
    format!("{header}.{body}.sig")
}

/// The claim shape OpenAI puts in Codex `id_token`s.
fn codex_id_token() -> String {
    fixture_jwt(&json!({
        "iss": "https://auth.openai.com",
        "email": "dev@example.com",
        "https://api.openai.com/auth": {
            "chatgpt_account_id": "acct-123",
            "chatgpt_plan_type": "plus"
        }
    }))
}

#[test]
fn base64_url_decode_inverts_the_encoder() {
    for raw in [&b""[..], b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar"] {
        let enc = super::oauth::base64_url_encode(raw);
        let dec = super::oauth::base64_url_decode(&enc).expect("decode");
        assert_eq!(dec, raw);
    }
    // URL-safe alphabet characters and garbage handling.
    assert_eq!(
        super::oauth::base64_url_decode("-_8"),
        Some(vec![0xfb, 0xff])
    );
    assert_eq!(super::oauth::base64_url_decode("a b!"), None);
    assert_eq!(super::oauth::base64_url_decode("abcde"), None); // len % 4 == 1
}

#[test]
fn jwt_payload_decodes_claims_without_verification() {
    let claims = decode_jwt_payload(&codex_id_token()).expect("claims");
    assert_eq!(claims["email"], "dev@example.com");
    assert_eq!(
        claims["https://api.openai.com/auth"]["chatgpt_account_id"],
        "acct-123"
    );
}

#[test]
fn jwt_payload_rejects_malformed_tokens() {
    assert!(decode_jwt_payload("not-a-jwt").is_none());
    assert!(decode_jwt_payload("only.two").is_none());
    assert!(decode_jwt_payload("a.b.c.d").is_none());
    assert!(decode_jwt_payload("a.!!!.c").is_none()); // payload not base64url
    // Valid base64url payload that is not JSON.
    let not_json = format!(
        "{}.{}.sig",
        super::oauth::base64_url_encode(b"{}"),
        super::oauth::base64_url_encode(b"plain text")
    );
    assert!(decode_jwt_payload(&not_json).is_none());
}

#[test]
fn identity_comes_from_codex_id_token() {
    let v = json!({
        "access_token": "a",
        "refresh_token": "r",
        "expires_in": 3600,
        "id_token": codex_id_token()
    });
    let (email, account_id) = identity_from_token_response(&v);
    assert_eq!(email, "dev@example.com");
    assert_eq!(account_id, "acct-123");
}

#[test]
fn identity_comes_from_anthropic_account_field() {
    // Anthropic is not OIDC (no id_token); its token response carries
    // the account on the body instead.
    let v = json!({
        "access_token": "a",
        "refresh_token": "r",
        "expires_in": 28800,
        "account": { "uuid": "u-1", "email_address": "claude@example.com" }
    });
    let (email, account_id) = identity_from_token_response(&v);
    assert_eq!(email, "claude@example.com");
    assert_eq!(account_id, "");
}

#[test]
fn identity_is_empty_when_the_provider_sends_none() {
    // Google's token response for the Gemini/Antigravity scope sets
    // (no `openid` scope → no id_token, no identity fields).
    let v = json!({ "access_token": "a", "refresh_token": "r", "expires_in": 3599 });
    assert_eq!(identity_from_token_response(&v), (String::new(), String::new()));
    // A malformed id_token must not break extraction or panic.
    let v = json!({ "id_token": "garbage" });
    assert_eq!(identity_from_token_response(&v), (String::new(), String::new()));
}

#[test]
fn exchange_parse_captures_identity_into_the_saved_record() {
    let v = json!({
        "access_token": "a",
        "refresh_token": "r",
        "expires_in": 3600,
        "id_token": codex_id_token()
    });
    let tokens = tokens_from_json(&v).expect("exchange parse");
    assert_eq!(tokens.email, "dev@example.com");
    assert_eq!(tokens.account_id, "acct-123");
    // The record is what `save()` writes and `load()`/status read back:
    // serialize + reparse is exactly that round trip.
    let text = serde_json::to_string(&tokens).unwrap();
    let back: OAuthTokens = serde_json::from_str(&text).unwrap();
    assert_eq!(back.email, "dev@example.com");
    assert_eq!(back.account_id, "acct-123");
    assert_eq!(back.refresh_token, "r");
}

#[test]
fn legacy_record_without_identity_fields_still_loads() {
    // Token files written before identity capture (and before the
    // account_id field existed) must parse with empty identity — the
    // status route then honestly reports "".
    let legacy = r#"{"refresh_token":"r","access_token":"a","expires_at":42}"#;
    let tokens: OAuthTokens = serde_json::from_str(legacy).expect("legacy record loads");
    assert_eq!(tokens.email, "");
    assert_eq!(tokens.account_id, "");
    assert!(tokens.is_connected());
}

#[test]
fn refresh_adopts_identity_from_a_fresh_id_token() {
    // An account connected before identity capture existed heals on
    // its next refresh when the provider re-issues an id_token.
    let mut tokens = stored();
    let v = json!({
        "access_token": "new-access",
        "expires_in": 3600,
        "id_token": codex_id_token()
    });
    apply_refresh_response(&mut tokens, &v).expect("refresh must succeed");
    assert_eq!(tokens.email, "dev@example.com");
    assert_eq!(tokens.account_id, "acct-123");
}

#[test]
fn refresh_without_identity_preserves_the_stored_email() {
    let mut tokens = stored();
    tokens.email = "keep@example.com".to_string();
    let v = json!({ "access_token": "new-access", "expires_in": 3599 });
    apply_refresh_response(&mut tokens, &v).expect("refresh must succeed");
    assert_eq!(tokens.email, "keep@example.com");
}

// ---------------------------------------------------------------------------
// H5: refresh race — single-flight + conservative clear.
//
// The mock token endpoint ROTATES the refresh token on every
// successful refresh and 400s a stale one, like the real providers.
// Against the old code (no lock, unconditional clear on 400) two
// concurrent `access_token()` calls double-refresh, the loser 400s
// and deletes the winner's record: these tests fail on request count
// and on the missing token file.
// ---------------------------------------------------------------------------

/// RAII temp `$BOOM_HOME` + the crate-wide env lock, mirroring the
/// connectors'/wiring tests' idiom.
struct OAuthTestHome {
    _lock: tokio::sync::MutexGuard<'static, ()>,
    _dir: tempfile::TempDir,
    old: Option<String>,
}

impl OAuthTestHome {
    async fn new() -> Self {
        let lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let old = std::env::var("BOOM_HOME").ok();
        std::env::set_var("BOOM_HOME", dir.path());
        Self {
            _lock: lock,
            _dir: dir,
            old,
        }
    }
}

impl Drop for OAuthTestHome {
    fn drop(&mut self) {
        match self.old.take() {
            Some(v) => std::env::set_var("BOOM_HOME", v),
            None => std::env::remove_var("BOOM_HOME"),
        }
    }
}

/// A `&'static str` token URL for a test listener (config URLs are
/// `&'static str`; leaking one short string per test is acceptable).
fn leaked_url(url: String) -> &'static str {
    Box::leak(url.into_boxed_str())
}

fn test_cfg(provider_id: &'static str, token_url: &'static str) -> OAuthConfig {
    OAuthConfig {
        provider_id,
        client_id: "test-client",
        client_secret: None,
        authorize_url: "http://unused.invalid/authorize",
        token_url,
        scopes: &[],
        pkce: false,
        extra_params: &[],
        fixed_redirect_uri: None,
        fetch_userinfo_email: false,
    }
}

fn form_field(body: &str, name: &str) -> Option<String> {
    body.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == name).then(|| v.to_string())
    })
}

/// Spawn a one-shot-per-connection HTTP token endpoint. The handler
/// receives the request body and returns (status, JSON). Responses
/// are delayed ~75 ms so racing callers genuinely overlap. Returns
/// (url, request count, server task).
async fn spawn_token_server(
    handler: impl Fn(&str) -> (u16, Value) + Send + Sync + 'static,
) -> (String, std::sync::Arc<std::sync::Mutex<usize>>, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let handler = std::sync::Arc::new(handler);
    let count = std::sync::Arc::new(std::sync::Mutex::new(0usize));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let count_task = count.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let handler = handler.clone();
            let count = count_task.clone();
            tokio::spawn(async move {
                // Read headers, then exactly Content-Length body bytes.
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let (header_end, content_length) = loop {
                    let Ok(n) = socket.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                        let len = head
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.trim().eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        break (pos + 4, len);
                    }
                };
                while buf.len() < header_end + content_length {
                    let Ok(n) = socket.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body = String::from_utf8_lossy(
                    &buf[header_end..(header_end + content_length).min(buf.len())],
                )
                .to_string();
                *count.lock().unwrap() += 1;
                // Widen the race window: racing callers overlap here.
                tokio::time::sleep(std::time::Duration::from_millis(75)).await;
                let (status, json) = handler(&body);
                let body_str = json.to_string();
                let reason = if status == 200 { "OK" } else { "Bad Request" };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_str}",
                    body_str.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (format!("http://{addr}/token"), count, task)
}

/// One request captured by [`spawn_capture_server`].
#[derive(Debug, Clone)]
struct CapturedRequest {
    content_type: String,
    body: String,
}

/// Spawn a token endpoint that records each request's Content-Type
/// and raw body, then always answers with a successful token JSON.
/// Returns (url, captured requests, server task).
async fn spawn_capture_server() -> (
    String,
    std::sync::Arc<std::sync::Mutex<Vec<CapturedRequest>>>,
    tokio::task::JoinHandle<()>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured_task = captured.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let captured = captured_task.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let (header_end, content_length, content_type) = loop {
                    let Ok(n) = socket.read(&mut tmp).await else { return };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                        let mut len = 0usize;
                        let mut ctype = String::new();
                        for l in head.lines() {
                            if let Some((k, v)) = l.split_once(':') {
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    len = v.trim().parse::<usize>().unwrap_or(0);
                                } else if k.trim().eq_ignore_ascii_case("content-type") {
                                    ctype = v.trim().to_string();
                                }
                            }
                        }
                        break (pos + 4, len, ctype);
                    }
                };
                while buf.len() < header_end + content_length {
                    let Ok(n) = socket.read(&mut tmp).await else { return };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body = String::from_utf8_lossy(
                    &buf[header_end..(header_end + content_length).min(buf.len())],
                )
                .to_string();
                captured.lock().unwrap().push(CapturedRequest {
                    content_type,
                    body,
                });
                let payload = json!({
                    "access_token": "exchanged-access",
                    "refresh_token": "exchanged-refresh",
                    "expires_in": 3600
                });
                let body_str = payload.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_str}",
                    body_str.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (format!("http://{addr}/token"), captured, task)
}

#[tokio::test]
async fn claude_exchange_sends_state_in_json_body_with_all_prior_fields() {
    let (url, captured, server) = spawn_capture_server().await;
    let mut cfg = test_cfg("claude-oauth", leaked_url(url));
    cfg.pkce = true;
    let pkce = Pkce {
        verifier: "test-verifier".to_string(),
        challenge: String::new(),
    };
    let tokens = exchange_code(
        &cfg,
        "auth-code-1",
        "http://localhost:18080/api/oauth/claude-oauth/callback",
        Some(&pkce),
        "validated-state-123",
    )
    .await
    .expect("claude exchange must succeed");
    assert_eq!(tokens.access_token, "exchanged-access");
    assert_eq!(tokens.refresh_token, "exchanged-refresh");
    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    let req = &reqs[0];
    assert!(
        req.content_type.contains("application/json"),
        "claude exchange must be JSON, got: {}",
        req.content_type
    );
    let body: Value = serde_json::from_str(&req.body).expect("JSON body");
    assert_eq!(body["state"], "validated-state-123");
    // All previously-sent fields unchanged.
    assert_eq!(body["grant_type"], "authorization_code");
    assert_eq!(body["client_id"], "test-client");
    assert_eq!(body["code"], "auth-code-1");
    assert_eq!(
        body["redirect_uri"],
        "http://localhost:18080/api/oauth/claude-oauth/callback"
    );
    assert_eq!(body["code_verifier"], "test-verifier");
    server.abort();
}

#[tokio::test]
async fn codex_exchange_form_body_has_no_state_field() {
    let (url, captured, server) = spawn_capture_server().await;
    let mut cfg = test_cfg("codex-oauth", leaked_url(url));
    cfg.pkce = true;
    let pkce = Pkce {
        verifier: "test-verifier".to_string(),
        challenge: String::new(),
    };
    let tokens = exchange_code(
        &cfg,
        "auth-code-2",
        "http://127.0.0.1:1455/auth/callback",
        Some(&pkce),
        "validated-state-456",
    )
    .await
    .expect("codex exchange must succeed");
    assert_eq!(tokens.access_token, "exchanged-access");
    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    let req = &reqs[0];
    assert!(
        req.content_type
            .contains("application/x-www-form-urlencoded"),
        "codex exchange must stay form-encoded, got: {}",
        req.content_type
    );
    assert_eq!(
        form_field(&req.body, "state"),
        None,
        "form exchange must not carry state: {}",
        req.body
    );
    assert_eq!(
        form_field(&req.body, "grant_type").as_deref(),
        Some("authorization_code")
    );
    assert_eq!(
        form_field(&req.body, "client_id").as_deref(),
        Some("test-client")
    );
    assert_eq!(form_field(&req.body, "code").as_deref(), Some("auth-code-2"));
    assert_eq!(
        form_field(&req.body, "code_verifier").as_deref(),
        Some("test-verifier")
    );
    server.abort();
}

/// Rotating handler: only the CURRENT refresh token succeeds, and a
/// success rotates it — a second use of the old token 400s.
fn rotating_handler(
    current: std::sync::Arc<std::sync::Mutex<String>>,
) -> impl Fn(&str) -> (u16, Value) + Send + Sync + 'static {
    move |body: &str| {
        let presented = form_field(body, "refresh_token").unwrap_or_default();
        let mut cur = current.lock().unwrap();
        if presented == *cur {
            *cur = "rotated-refresh".to_string();
            (
                200,
                json!({
                    "access_token": "new-access",
                    "expires_in": 3600,
                    "refresh_token": "rotated-refresh"
                }),
            )
        } else {
            (400, json!({ "error": "invalid_grant" }))
        }
    }
}

#[tokio::test]
async fn concurrent_access_token_refreshes_exactly_once_and_keeps_credentials() {
    let _home = OAuthTestHome::new().await;
    const PID: &str = "test-oauth-race";
    OAuthTokens {
        refresh_token: "old-refresh".to_string(),
        access_token: "old-access".to_string(),
        expires_at: 0, // expired → both callers want a refresh
        email: String::new(),
        account_id: String::new(),
    }
    .save(PID)
    .unwrap();

    let current = std::sync::Arc::new(std::sync::Mutex::new("old-refresh".to_string()));
    let (url, count, server) = spawn_token_server(rotating_handler(current)).await;
    let cfg = test_cfg(PID, leaked_url(url));

    let (r1, r2) = tokio::join!(access_token(&cfg), access_token(&cfg));
    assert_eq!(r1.unwrap(), "new-access");
    assert_eq!(r2.unwrap(), "new-access");
    assert_eq!(
        *count.lock().unwrap(),
        1,
        "single-flight: exactly one refresh request for two concurrent callers"
    );
    let saved = OAuthTokens::load(PID).expect("credentials must survive the race");
    assert_eq!(saved.refresh_token, "rotated-refresh");
    assert_eq!(saved.access_token, "new-access");
    server.abort();
}

#[tokio::test]
async fn failed_refresh_does_not_clear_credentials_rotated_by_someone_else() {
    let _home = OAuthTestHome::new().await;
    const PID: &str = "test-oauth-stale-clear";
    OAuthTokens {
        refresh_token: "old-refresh".to_string(),
        access_token: "old-access".to_string(),
        expires_at: 0,
        email: String::new(),
        account_id: String::new(),
    }
    .save(PID)
    .unwrap();

    // The endpoint simulates the race's loser view: by the time it
    // answers (400, stale token), a winner has already saved rotated
    // credentials to disk. It performs that save itself, then 400s.
    let (url, _count, server) = spawn_token_server(move |_body: &str| {
        let winner = OAuthTokens {
            refresh_token: "rotated-refresh".to_string(),
            access_token: "winner-access".to_string(),
            expires_at: super::oauth::now_secs() + 3600,
            email: String::new(),
            account_id: String::new(),
        };
        let _ = winner.save(PID);
        (400, json!({ "error": "invalid_grant" }))
    })
    .await;
    let cfg = test_cfg(PID, leaked_url(url));

    // The loser still holds the pre-rotation record it loaded earlier.
    let mut loser = OAuthTokens {
        refresh_token: "old-refresh".to_string(),
        access_token: "old-access".to_string(),
        expires_at: 0,
        email: String::new(),
        account_id: String::new(),
    };
    let err = refresh_token(&cfg, &mut loser).await.unwrap_err();
    assert!(err.to_string().contains("400"), "refresh must fail: {err}");
    let saved = OAuthTokens::load(PID)
        .expect("winner's credentials must NOT be cleared by the loser's 400");
    assert_eq!(saved.refresh_token, "rotated-refresh");
    assert_eq!(saved.access_token, "winner-access");
    server.abort();
}

#[tokio::test]
async fn gemini_userinfo_email_is_saved_after_exchange() {
    // The generic callback sequence for a fetch_userinfo_email
    // provider: exchange → best-effort userinfo fill → save.
    let _home = OAuthTestHome::new().await;
    const PID: &str = "gemini-oauth";
    let (token_url, _cap, token_server) = spawn_capture_server().await;
    let mut cfg = test_cfg(PID, leaked_url(token_url));
    cfg.fetch_userinfo_email = true;
    let mut tokens = exchange_code(&cfg, "auth-code-3", "http://localhost/callback", None, "st")
        .await
        .expect("exchange must succeed");
    assert_eq!(tokens.email, "", "token response carries no identity");

    let (userinfo_url, _count, userinfo_server) =
        spawn_token_server(|_body: &str| (200, json!({ "email": "gemini@example.com" }))).await;
    fill_email_from_userinfo_at(&mut tokens, &userinfo_url).await;
    tokens.save(PID).unwrap();
    let saved = OAuthTokens::load(PID).expect("saved record");
    assert_eq!(saved.email, "gemini@example.com");
    token_server.abort();
    userinfo_server.abort();
}

#[tokio::test]
async fn gemini_userinfo_failure_still_saves_with_empty_email() {
    let _home = OAuthTestHome::new().await;
    const PID: &str = "gemini-oauth";
    let (token_url, _cap, token_server) = spawn_capture_server().await;
    let cfg = test_cfg(PID, leaked_url(token_url));
    let mut tokens = exchange_code(&cfg, "auth-code-4", "http://localhost/callback", None, "st")
        .await
        .expect("exchange must succeed even though userinfo will fail");

    let (userinfo_url, _count, userinfo_server) =
        spawn_token_server(|_body: &str| (500, json!({ "error": "boom" }))).await;
    // Must not panic or error: email simply stays empty.
    fill_email_from_userinfo_at(&mut tokens, &userinfo_url).await;
    tokens.save(PID).unwrap();
    let saved = OAuthTokens::load(PID).expect("saved record");
    assert_eq!(saved.email, "");
    assert_eq!(saved.access_token, "exchanged-access");
    token_server.abort();
    userinfo_server.abort();
}

#[test]
fn clear_guard_only_clears_when_disk_still_matches_presented_token() {
    let mut disk = stored(); // refresh_token = "old-refresh"
    assert!(should_clear_on_refresh_failure("old-refresh", Some(&disk)));
    // Disk moved on (rotated by a concurrent winner) → never clear.
    disk.refresh_token = "rotated-refresh".to_string();
    assert!(!should_clear_on_refresh_failure("old-refresh", Some(&disk)));
    // Nothing on disk → nothing to clear.
    assert!(!should_clear_on_refresh_failure("old-refresh", None));
}
