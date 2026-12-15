//! Generic OAuth2 token management for subscription-based providers.
//!
//! Several providers (Claude Pro/Max, ChatGPT Plus via Codex, Gemini via
//! Google) authenticate with OAuth instead of API keys. This module provides
//! shared token storage, PKCE helpers, and refresh logic.
//!
//! Each provider defines its OAuth config (client ID, endpoints, scopes);
//! tokens live at `$BOOM_HOME/oauth/<provider_id>.json` (0600). At login
//! the account identity a token response carries (email, and Codex's
//! ChatGPT account id) is captured into the record so the status routes
//! can show WHICH account is connected; see
//! [`identity_from_token_response`].

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::ProviderError;

/// OAuth configuration for a provider (public values).
#[derive(Debug, Clone)]
pub struct OAuthConfig {
    pub provider_id: &'static str,
    pub client_id: &'static str,
    pub client_secret: Option<&'static str>,
    pub authorize_url: &'static str,
    pub token_url: &'static str,
    pub scopes: &'static [&'static str],
    /// PKCE (S256) required for the authorize + token exchange.
    pub pkce: bool,
    /// Extra query params for the authorize URL.
    pub extra_params: &'static [(&'static str, &'static str)],
    /// Some providers register exactly ONE redirect URI for their
    /// public client and reject every authorize request that names a
    /// different one (OpenAI/Codex: `http://127.0.0.1:1455/auth/callback`
    /// — any other value gets "Invalid authorize request"). When set,
    /// the authorize + exchange use this URI verbatim and the server
    /// runs a dedicated listener on it; the main server's dynamic port
    /// cannot be used.
    pub fixed_redirect_uri: Option<&'static str>,
    /// After a successful exchange, best-effort fetch the account
    /// email from Google's userinfo endpoint (see
    /// [`fill_email_from_userinfo`]). Only gemini-oauth sets this: its
    /// scope set earns no `id_token`, so userinfo is the only identity
    /// source. Defaults to `false` for the other generic providers.
    pub fetch_userinfo_email: bool,
}

/// Stored OAuth tokens for one provider.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OAuthTokens {
    pub refresh_token: String,
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub expires_at: i64,
    /// Account email captured from the token response at login (and on
    /// refresh when the provider re-issues identity) — see
    /// [`identity_from_token_response`]. Display only: it tells the user
    /// WHICH account is connected. Empty when the provider's token
    /// response carried no identity (older records, or providers whose
    /// scope set earns them no `id_token`); never fabricated.
    #[serde(default)]
    pub email: String,
    /// Provider account identifier captured alongside `email` (Codex:
    /// the ChatGPT account id from the `id_token`). `#[serde(default)]`
    /// so token files written before this field existed still load.
    #[serde(default)]
    pub account_id: String,
}

fn token_path(provider_id: &str) -> std::path::PathBuf {
    crate::server::state::boom_home_dir()
        .join("oauth")
        .join(format!("{provider_id}.json"))
}

impl OAuthTokens {
    pub fn load(provider_id: &str) -> Option<Self> {
        std::fs::read_to_string(token_path(provider_id))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .filter(|t: &Self| !t.refresh_token.is_empty())
    }

    pub fn save(&self, provider_id: &str) -> std::io::Result<()> {
        let path = token_path(provider_id);
        let data = serde_json::to_string_pretty(self).unwrap_or_default();
        // Atomic + owner-only via the shared helper (tmp + rename,
        // 0600 from creation): a truncate-write torn by a crash would
        // destroy the stored refresh token, and chmod-after-write
        // leaves a world-readable window for a live credential.
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| std::io::Error::other("oauth token path has no file name"))?;
        crate::server::state::atomic_write_secret(&dir, &name, &data)?;
        Ok(())
    }

    pub fn clear(provider_id: &str) {
        let _ = std::fs::remove_file(token_path(provider_id));
    }

    pub fn is_expired(&self) -> bool {
        let now = now_secs();
        self.access_token.is_empty() || self.expires_at - 300 < now
    }

    pub fn is_connected(&self) -> bool {
        !self.refresh_token.is_empty()
    }
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// PKCE code verifier (43-128 chars) + S256 challenge.
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

impl Pkce {
    pub fn generate() -> Self {
        // 64 CSPRNG bytes → 86-char verifier (within 43-128). The
        // verifier is a bearer secret for the token exchange, so it
        // must not be derivable from wall-clock time: the previous
        // implementation expanded a single time-hashed u64 seed, and an
        // attacker who sees the `code_challenge` (auth URLs leak via
        // browser history/logs) could brute-force the verifier offline
        // over a narrow time window.
        let mut bytes = [0u8; 64];
        getrandom::getrandom(&mut bytes)
            .expect("CSPRNG failure while generating PKCE verifier");
        let verifier = base64_url_encode(&bytes);
        let challenge = pkce_challenge(&verifier);
        Self {
            verifier,
            challenge,
        }
    }
}

pub(crate) fn base64_url_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        // Left-align the chunk's bits in a 24-bit group (missing tail
        // bytes are zero). Without this shift the final partial group
        // encodes wrong — which silently broke PKCE: the challenge sent
        // at authorize time never matched BASE64URL(SHA256(verifier))
        // as recomputed by the provider, so every token exchange for
        // PKCE providers (Codex, Claude) was rejected.
        let pad = 3 - chunk.len();
        let mut n = chunk.iter().fold(0u32, |a, &b| (a << 8) | b as u32);
        n <<= pad * 8;
        for i in 0..(4 - pad) {
            out.push(ALPHABET[((n >> (18 - i * 6)) & 63) as usize] as char);
        }
    }
    out
}

/// `BASE64URL(SHA256(verifier))` — the PKCE S256 code challenge.
pub(crate) fn pkce_challenge(verifier: &str) -> String {
    base64_url_encode(&sha256(verifier.as_bytes()))
}

/// Inverse of [`base64_url_encode`]; padding is optional (JWT segments
/// are unpadded). `None` on any character outside the URL-safe alphabet
/// or an impossible length.
pub(crate) fn base64_url_decode(s: &str) -> Option<Vec<u8>> {
    let mut vals: Vec<u8> = Vec::with_capacity(s.len());
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            b'=' => break, // padding — nothing meaningful follows
            _ => return None,
        };
        vals.push(v);
    }
    if vals.len() % 4 == 1 {
        return None; // can never be valid base64
    }
    let mut out = Vec::with_capacity(vals.len() * 3 / 4 + 3);
    for chunk in vals.chunks(4) {
        let mut n: u32 = 0;
        for (i, &v) in chunk.iter().enumerate() {
            n |= (v as u32) << (18 - 6 * i);
        }
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    Some(out)
}

/// Decode a JWT's payload (claims) WITHOUT verifying the signature.
///
/// Display use only. The token arrives over TLS directly from the
/// provider's own token endpoint in response to our request, and the
/// claims read from it (email, account id) are shown to the user as
/// "which account is connected" — they are never trusted for an
/// authorization decision. Nothing about the token is ever logged;
/// callers extract the two identity claims and discard the rest.
pub(crate) fn decode_jwt_payload(token: &str) -> Option<Value> {
    let segments: Vec<&str> = token.split('.').collect();
    if segments.len() != 3 {
        return None;
    }
    let bytes = base64_url_decode(segments[1])?;
    serde_json::from_slice(&bytes).ok()
}

/// Account identity a token response carries, as `(email, account_id)`
/// — empty strings for whatever the provider did not tell us.
///
/// Sources, in order: the `id_token`'s claims when the provider issues
/// one (OpenAI/Codex: `email` plus the ChatGPT account id under the
/// `https://api.openai.com/auth` claim), then identity fields on the
/// response body itself (Anthropic returns the account as
/// `account.email_address`). Providers whose scope set earns no
/// `id_token` and whose responses carry no identity fields yield
/// `("", "")` — callers store that as-is rather than guessing.
pub(crate) fn identity_from_token_response(v: &Value) -> (String, String) {
    let mut email = String::new();
    let mut account_id = String::new();
    if let Some(id_token) = v.get("id_token").and_then(Value::as_str) {
        if let Some(claims) = decode_jwt_payload(id_token) {
            if let Some(e) = claims.get("email").and_then(Value::as_str) {
                email = e.to_string();
            }
            if let Some(id) = claims
                .get("https://api.openai.com/auth")
                .and_then(|a| a.get("chatgpt_account_id"))
                .and_then(Value::as_str)
                .or_else(|| claims.get("chatgpt_account_id").and_then(Value::as_str))
            {
                account_id = id.to_string();
            }
        }
    }
    if email.is_empty() {
        if let Some(e) = v
            .get("email")
            .and_then(Value::as_str)
            .or_else(|| {
                v.get("account")
                    .and_then(|a| a.get("email_address"))
                    .and_then(Value::as_str)
            })
        {
            email = e.to_string();
        }
    }
    (email, account_id)
}

fn sha256(data: &[u8]) -> [u8; 32] {
    // Minimal SHA-256 (no new dependency).
    sha256_impl(data)
}

// ---------------------------------------------------------------------------
// Minimal SHA-256 (public domain algorithm, compact implementation)
// ---------------------------------------------------------------------------

fn sha256_impl(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

/// Build the OAuth authorize URL.
pub fn auth_url(cfg: &OAuthConfig, redirect_uri: &str, state: &str, pkce: Option<&Pkce>) -> String {
    let mut params: Vec<(String, String)> = vec![
        ("client_id".to_string(), cfg.client_id.to_string()),
        ("response_type".to_string(), "code".to_string()),
        ("redirect_uri".to_string(), redirect_uri.to_string()),
        ("scope".to_string(), cfg.scopes.join(" ")),
        ("state".to_string(), state.to_string()),
    ];
    if let Some(p) = pkce {
        params.push(("code_challenge".to_string(), p.challenge.clone()));
        params.push(("code_challenge_method".to_string(), "S256".to_string()));
    } else {
        params.push(("access_type".to_string(), "offline".to_string()));
        params.push(("prompt".to_string(), "consent".to_string()));
    }
    for (k, v) in cfg.extra_params {
        params.push((k.to_string(), v.to_string()));
    }
    let q = params
        .iter()
        .map(|(k, v)| format!("{k}={}", percent_encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{}?{q}", cfg.authorize_url)
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Exchange an authorization code for tokens. `state` is the OAuth
/// state the caller has already validated against the one minted for
/// this provider at authorize time (both callback surfaces consume it
/// before calling here).
pub async fn exchange_code(
    cfg: &OAuthConfig,
    code: &str,
    redirect_uri: &str,
    pkce: Option<&Pkce>,
    state: &str,
) -> Result<OAuthTokens, ProviderError> {
    let client = reqwest::Client::new();
    // Handle `code#state` form (some providers append state after #).
    let auth_code = code.split('#').next().unwrap_or(code);
    let mut form: Vec<(&str, String)> = vec![
        ("grant_type", "authorization_code".to_string()),
        ("client_id", cfg.client_id.to_string()),
        ("code", auth_code.to_string()),
        ("redirect_uri", redirect_uri.to_string()),
    ];
    if let Some(s) = cfg.client_secret {
        form.push(("client_secret", s.to_string()));
    }
    if let Some(p) = pkce {
        form.push(("code_verifier", p.verifier.clone()));
    }
    // Anthropic wants JSON; most others accept form.
    let is_json = cfg.provider_id == "claude-oauth";
    let res = if is_json {
        let mut body: std::collections::HashMap<&str, String> =
            form.into_iter().collect();
        // Anthropic's JSON exchange body also carries the validated
        // `state` (9Router, CLIProxyAPI and the opencode Anthropic
        // plugin all send it). Form-encoded exchanges (Codex, Gemini)
        // send no `state` field — no reference does — so it is added
        // only on this JSON branch, for claude-oauth.
        if !state.is_empty() {
            body.insert("state", state.to_string());
        }
        client
            .post(cfg.token_url)
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
    } else {
        client.post(cfg.token_url).form(&form).send().await
    }
    .map_err(ProviderError::from_reqwest)?;
    if !res.status().is_success() {
        let status = res.status().as_u16();
        let body = res.text().await.unwrap_or_default();
        return Err(ProviderError::Api {
            retry_after: None,
            status,
            message: format!("token exchange failed: {}", truncate(&body, 300)),
        });
    }
    let v: Value = res
        .json()
        .await
        .map_err(|e| ProviderError::Parse(format!("bad token response: {e}")))?;
    tokens_from_json(&v)
}

/// Google's userinfo endpoint, as called by the official gemini-cli
/// and 9Router (`?alt=json`) to learn the connected account's email.
pub const GOOGLE_USERINFO_URL: &str =
    "https://www.googleapis.com/oauth2/v2/userinfo?alt=json";

/// Best-effort: fetch the account email from Google's userinfo
/// endpoint with `access_token`. Returns `None` on ANY failure
/// (network, non-2xx, unparseable body, missing/empty `email`) —
/// callers must treat that as "email stays empty", never as a failed
/// connect. Shared by the generic OAuth path and Antigravity.
pub async fn fetch_userinfo_email(access_token: &str) -> Option<String> {
    fetch_userinfo_email_at(GOOGLE_USERINFO_URL, access_token).await
}

/// URL-injectable variant of [`fetch_userinfo_email`] (tests point it
/// at a mock endpoint; mirrors `antigravity`'s `*_at` precedent).
pub(crate) async fn fetch_userinfo_email_at(
    userinfo_url: &str,
    access_token: &str,
) -> Option<String> {
    if access_token.is_empty() {
        return None;
    }
    let client = reqwest::Client::new();
    let res = client
        .get(userinfo_url)
        .bearer_auth(access_token)
        .send()
        .await
        .ok()?;
    if !res.status().is_success() {
        return None;
    }
    let v: Value = res.json().await.ok()?;
    v.get("email").and_then(Value::as_str).and_then(|e| {
        let e = e.trim();
        if e.is_empty() {
            None
        } else {
            Some(e.to_string())
        }
    })
}

/// Fill `tokens.email` from Google userinfo when it is still empty.
/// Best-effort in the same sense as [`fetch_userinfo_email`]: any
/// failure leaves the email empty and never fails the caller.
pub async fn fill_email_from_userinfo(tokens: &mut OAuthTokens) {
    fill_email_from_userinfo_at(tokens, GOOGLE_USERINFO_URL).await
}

/// URL-injectable variant of [`fill_email_from_userinfo`].
pub(crate) async fn fill_email_from_userinfo_at(tokens: &mut OAuthTokens, userinfo_url: &str) {
    if !tokens.email.is_empty() {
        return;
    }
    if let Some(email) = fetch_userinfo_email_at(userinfo_url, &tokens.access_token).await {
        tokens.email = email;
    }
}

/// Per-provider single-flight lock for token refresh (H5).
///
/// `access_token()` is a load→refresh→save sequence; without a lock,
/// two concurrent callers at expiry both present the same refresh
/// token, the provider rotates it on the winner's request, and the
/// loser's 400 then used to DELETE the winner's freshly saved
/// credentials. The lock is keyed by provider id (following the
/// per-key `Arc<tokio::sync::Mutex>` pattern of `server::state`'s
/// TurnLocks) and held across the whole sequence; callers re-read
/// the tokens from disk after acquiring it.
fn refresh_lock(provider_id: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static LOCKS: OnceLock<Mutex<HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|p| p.into_inner());
    guard
        .entry(provider_id.to_string())
        .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Whether a failed refresh may delete the stored credentials.
///
/// Conservative (H5): only when the on-disk record still holds the
/// exact refresh token this attempt presented — i.e. nobody else has
/// rotated/saved credentials in the meantime. If disk state has moved
/// on, the failure is almost certainly the stale-token loser of a
/// refresh race and the winner's record must be left untouched.
pub(crate) fn should_clear_on_refresh_failure(
    presented_refresh_token: &str,
    on_disk: Option<&OAuthTokens>,
) -> bool {
    match on_disk {
        Some(disk) => disk.refresh_token == presented_refresh_token,
        None => false,
    }
}

/// Refresh the access token in place.
pub async fn refresh_token(
    cfg: &OAuthConfig,
    tokens: &mut OAuthTokens,
) -> Result<(), ProviderError> {
    // Single-flight even for direct callers (access_token uses the
    // inner fn directly because it already holds the lock).
    let lock = refresh_lock(cfg.provider_id);
    let _guard = lock.lock().await;
    refresh_token_inner(cfg, tokens).await
}

async fn refresh_token_inner(
    cfg: &OAuthConfig,
    tokens: &mut OAuthTokens,
) -> Result<(), ProviderError> {
    // The refresh token this attempt presents, captured up front: the
    // clear-on-failure guard compares the on-disk state against it.
    let presented_refresh_token = tokens.refresh_token.clone();
    let client = reqwest::Client::new();
    let mut form: Vec<(&str, String)> = vec![
        ("grant_type", "refresh_token".to_string()),
        ("client_id", cfg.client_id.to_string()),
        ("refresh_token", tokens.refresh_token.clone()),
    ];
    if let Some(s) = cfg.client_secret {
        form.push(("client_secret", s.to_string()));
    }
    let is_json = cfg.provider_id == "claude-oauth";
    let res = if is_json {
        let body: std::collections::HashMap<&str, String> =
            form.into_iter().collect();
        client
            .post(cfg.token_url)
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
    } else {
        client.post(cfg.token_url).form(&form).send().await
    }
    .map_err(ProviderError::from_reqwest)?;
    if !res.status().is_success() {
        let status = res.status().as_u16();
        let body = res.text().await.unwrap_or_default();
        if status == 400 || status == 401 {
            // Only clear when disk still holds the token WE presented
            // (H5): a concurrent winner may have just saved rotated
            // credentials — deleting those silently disconnects the
            // provider and forces the user to re-authenticate.
            let on_disk = OAuthTokens::load(cfg.provider_id);
            if should_clear_on_refresh_failure(&presented_refresh_token, on_disk.as_ref()) {
                OAuthTokens::clear(cfg.provider_id);
            }
        }
        return Err(ProviderError::Api {
            retry_after: None,
            status,
            message: format!("token refresh failed: {}", truncate(&body, 300)),
        });
    }
    let v: Value = res
        .json()
        .await
        .map_err(|e| ProviderError::Parse(format!("bad refresh response: {e}")))?;
    // Providers do NOT return a new refresh token on refresh (Google,
    // OpenAI, Anthropic return only access_token + expires_in). Parse
    // the refresh response directly — requiring a refresh_token here
    // made EVERY refresh fail with "no refresh token returned".
    apply_refresh_response(tokens, &v)?;
    // A failed save must not be silent (H5): the in-memory tokens hold
    // a possibly-rotated refresh token, so swallowing the error makes
    // the next call re-present a stale token and land in the
    // 400→clear path. Propagate instead.
    tokens.save(cfg.provider_id).map_err(|e| {
        ProviderError::Parse(format!("cannot save refreshed tokens: {e}"))
    })?;
    Ok(())
}

/// Apply a token-REFRESH response to stored tokens. Only the access
/// token (and expiry) are required; a refresh token in the response is
/// adopted when present, otherwise the stored one is kept. Pure — the
/// regression tests for the "no refresh token returned" bug live in
/// `oauth_tests.rs`.
pub fn apply_refresh_response(
    tokens: &mut OAuthTokens,
    v: &Value,
) -> Result<(), ProviderError> {
    let access = v
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if access.is_empty() {
        return Err(ProviderError::Parse(
            "refresh response has no access_token".to_string(),
        ));
    }
    let expires_in = v.get("expires_in").and_then(Value::as_i64).unwrap_or(3600);
    tokens.access_token = access;
    tokens.expires_at = now_secs() + expires_in;
    if let Some(rt) = v.get("refresh_token").and_then(Value::as_str) {
        if !rt.is_empty() {
            tokens.refresh_token = rt.to_string();
        }
    }
    // A refresh response can carry a fresh `id_token` (OpenAI does).
    // Adopt its identity claims when present, so an account connected
    // before identity capture existed heals on its next refresh
    // instead of showing an empty email forever. Empty claims never
    // clear a stored value.
    let (email, account_id) = identity_from_token_response(v);
    if !email.is_empty() {
        tokens.email = email;
    }
    if !account_id.is_empty() {
        tokens.account_id = account_id;
    }
    Ok(())
}

pub(crate) fn tokens_from_json(v: &Value) -> Result<OAuthTokens, ProviderError> {
    let expires_in = v
        .get("expires_in")
        .and_then(Value::as_i64)
        .unwrap_or(3600);
    let refresh_token = v
        .get("refresh_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if refresh_token.is_empty() {
        return Err(ProviderError::MissingKey(
            "no refresh token returned — re-authenticate".to_string(),
        ));
    }
    let (email, account_id) = identity_from_token_response(v);
    Ok(OAuthTokens {
        refresh_token,
        access_token: v
            .get("access_token")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        expires_at: now_secs() + expires_in,
        email,
        account_id,
    })
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Get a valid access token for the provider, refreshing if needed.
pub async fn access_token(cfg: &OAuthConfig) -> Result<String, ProviderError> {
    // Single-flight (H5): hold the per-provider lock across the whole
    // load→refresh→save sequence, and load (re-read) the tokens only
    // AFTER acquiring it — a caller that waited on the lock then sees
    // the winner's freshly refreshed tokens and does not refresh
    // again with the rotated-away token.
    let lock = refresh_lock(cfg.provider_id);
    let _guard = lock.lock().await;
    let mut tokens = OAuthTokens::load(cfg.provider_id).ok_or_else(|| {
        ProviderError::MissingKey(format!(
            "{} not connected — authenticate in Settings → Providers",
            cfg.provider_id
        ))
    })?;
    if tokens.is_expired() {
        refresh_token_inner(cfg, &mut tokens).await?;
    }
    Ok(tokens.access_token.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_verifiers_are_unique_and_well_formed() {
        // The verifier is a bearer secret: consecutive generations
        // must differ (CSPRNG, not a time-derived seed) and the
        // verifier must stay within the RFC 7636 length bounds with
        // its challenge matching BASE64URL(SHA256(verifier)).
        let a = Pkce::generate();
        let b = Pkce::generate();
        assert_ne!(a.verifier, b.verifier, "verifiers must not repeat");
        assert_ne!(a.challenge, b.challenge);
        assert!(
            (43..=128).contains(&a.verifier.len()),
            "verifier length {} out of RFC 7636 bounds",
            a.verifier.len()
        );
        assert_eq!(a.challenge, pkce_challenge(&a.verifier));
    }
}

#[cfg(all(test, unix))]
mod data_integrity_tests {
    use super::*;

    /// Bughunt 2026-11-05 lane 4: OAuth refresh tokens must be written
    /// atomically (tmp+rename) at 0600. A truncate-write torn by a
    /// crash destroys the stored login; following a symlink proves
    /// the write is NOT rename-based today.
    #[cfg(unix)]
    #[tokio::test]
    async fn token_save_is_atomic_and_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let old = std::env::var("BOOM_HOME").ok();
        std::env::set_var("BOOM_HOME", dir.path());
        let oauth_dir = dir.path().join("oauth");
        std::fs::create_dir_all(&oauth_dir).unwrap();
        let victim = dir.path().join("victim.json");
        std::fs::write(&victim, "ORIGINAL").unwrap();
        let target = oauth_dir.join("testprov.json");
        std::os::unix::fs::symlink(&victim, &target).unwrap();
        let toks = OAuthTokens {
            refresh_token: format!("sample-rt-{}", 7),
            access_token: format!("sample-at-{}", 7),
            expires_at: 42,
            ..Default::default()
        };
        toks.save("testprov").expect("save tokens");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "ORIGINAL");
        assert!(!target.is_symlink());
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // Roundtrip via the file itself (not load(), whose path is
        // re-derived from BOOM_HOME and can race other env tests).
        let on_disk: OAuthTokens =
            serde_json::from_str(&std::fs::read_to_string(&target).unwrap()).unwrap();
        assert_eq!(on_disk.refresh_token, format!("sample-rt-{}", 7));
        match old {
            Some(v) => std::env::set_var("BOOM_HOME", v),
            None => std::env::remove_var("BOOM_HOME"),
        }
    }
}
