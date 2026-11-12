//! Feishu (Lark) Open Platform client: tenant-token verify + bot
//! info, `POST /open-apis/im/v1/messages` send, webhook event parse.
//!
//! The credential pair is a **self-built app's** App ID + App Secret
//! (from <https://open.feishu.cn>). The App Secret is exchanged for a
//! short-lived `tenant_access_token` on every call (stateless in v1 —
//! no token cache, exactly like the sibling webhook channels re-read
//! their credential per call); every other call carries
//! `Authorization: Bearer <tenant_access_token>`.
//!
//! Lark (international) is the same API on a different host
//! (`https://open.larksuite.com`): the registry's injectable API base
//! covers it, defaulting to Feishu's `https://open.feishu.cn`.
//!
//! Ingress has no polling API: receiving messages requires the app's
//! Event Subscription (HTTP mode) pointing at Boom's webhook URL.
//! `poll_updates` drains the webhook queue like LINE/Zalo/WhatsApp.
//!
//! Webhook security (Amendment A §3 — the route is NEW, so it is
//! fail-closed, unlike the legacy fail-open siblings): the
//! Verification Token stored at connect time must match the token in
//! every payload, and when an Encrypt Key is configured the payload
//! arrives sealed (`{encrypt: <base64>}`) — AES-256-CBC under
//! `SHA-256(encrypt_key)`, IV = first 16 bytes of the decoded
//! ciphertext, PKCS7 padding — and must carry a valid
//! `x-lark-signature` (hex SHA-256 of
//! `timestamp + nonce + encrypt_key + raw_body`).

use std::time::Duration;

use base64::Engine as _;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::model::{
    ChannelManifest, ChannelWorld, LoginFlow, ManifestKind, ManifestRuntime,
    ManifestSecret, ManifestTransport,
};
use super::InboundMessage;

/// Feishu Open Platform base (overridable in tests / for Lark intl).
pub const API_BASE: &str = "https://open.feishu.cn";
const TIMEOUT: Duration = Duration::from_secs(15);

/// Bot identity from `GET /open-apis/bot/v3/info`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeishuIdentity {
    /// The bot's display name (`bot.app_name`).
    pub app_name: String,
    /// The bot's own open_id (`bot.open_id`).
    pub open_id: String,
}

/// Render a Feishu error body: `{"code": 99991663, "msg": "..."}`.
/// Feishu answers HTTP 200 with a nonzero `code` on most API errors,
/// so `code` — not the HTTP status — is the success signal. Error
/// text never contains credentials (they are request-side only).
fn describe_error(body: &Value, action: &str) -> String {
    let code = body.get("code").and_then(Value::as_i64);
    let msg = body
        .get("msg")
        .and_then(Value::as_str)
        .unwrap_or("unknown error")
        .trim();
    match code {
        Some(c) => format!("Feishu {action} (code {c}): {msg}"),
        None => format!("Feishu {action}: {msg}"),
    }
}

/// Parse a `POST /open-apis/auth/v3/tenant_access_token/internal`
/// response → the tenant access token.
pub fn parse_tenant_token(body: &Value) -> Result<String, String> {
    if body.get("code").and_then(Value::as_i64).unwrap_or(-1) != 0 {
        return Err(describe_error(body, "rejected the app credentials"));
    }
    body.get("tenant_access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .ok_or_else(|| "Feishu tenant token response missing tenant_access_token".to_string())
}

/// Parse a `GET /open-apis/bot/v3/info` response.
pub fn parse_bot_info(body: &Value) -> Result<FeishuIdentity, String> {
    if body.get("code").and_then(Value::as_i64).unwrap_or(-1) != 0 {
        return Err(describe_error(body, "rejected the tenant token"));
    }
    let bot = body
        .get("bot")
        .ok_or_else(|| "Feishu bot info response missing bot".to_string())?;
    let open_id = bot
        .get("open_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Feishu bot info response missing bot.open_id".to_string())?;
    let app_name = bot
        .get("app_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Ok(FeishuIdentity {
        app_name,
        open_id: open_id.to_string(),
    })
}

/// Parse a `POST /open-apis/im/v1/messages` response. `Ok` → the sent
/// message id (empty when the platform omits it).
pub fn parse_send(body: &Value) -> Result<String, String> {
    if body.get("code").and_then(Value::as_i64).unwrap_or(-1) != 0 {
        return Err(describe_error(body, "refused to send"));
    }
    Ok(body
        .get("data")
        .and_then(|d| d.get("message_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string())
}

/// Read a JSON response body; degrade non-JSON/empty to generic text.
/// Returns (parsed body, http success).
async fn read_body(resp: reqwest::Response) -> Result<(Value, bool), String> {
    let status = resp.status();
    let text = resp.text().await.map_err(|_| "request failed".to_string())?;
    let text = text.trim();
    if text.is_empty() {
        return Err(format!(
            "Feishu returned HTTP {} with an empty body",
            status.as_u16()
        ));
    }
    let body: Value = serde_json::from_str(text)
        .map_err(|_| format!("Feishu returned HTTP {} with a non-JSON body", status.as_u16()))?;
    Ok((body, status.is_success()))
}

/// Generic transport failure. Never echo credentials.
fn transport_error(err: reqwest::Error) -> String {
    if err.is_timeout() {
        "connection to Feishu timed out".to_string()
    } else if err.is_connect() {
        "could not reach Feishu (connection failed)".to_string()
    } else {
        "request to Feishu failed".to_string()
    }
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(TIMEOUT)
        .build()
        .map_err(|_| "failed to build HTTP client".to_string())
}

/// Exchange the app credentials for a tenant access token:
/// `POST /open-apis/auth/v3/tenant_access_token/internal`.
pub async fn fetch_tenant_token(
    api_base: &str,
    app_id: &str,
    app_secret: &str,
) -> Result<String, String> {
    let url = format!(
        "{}/open-apis/auth/v3/tenant_access_token/internal",
        api_base.trim_end_matches('/')
    );
    let resp = client()?
        .post(&url)
        .json(&serde_json::json!({ "app_id": app_id, "app_secret": app_secret }))
        .send()
        .await
        .map_err(transport_error)?;
    let (body, _ok) = read_body(resp).await?;
    parse_tenant_token(&body)
}

/// Live verify: tenant token, then `GET /open-apis/bot/v3/info`.
pub async fn verify_credentials(
    api_base: &str,
    app_id: &str,
    app_secret: &str,
) -> Result<FeishuIdentity, String> {
    let token = fetch_tenant_token(api_base, app_id, app_secret).await?;
    let url = format!(
        "{}/open-apis/bot/v3/info",
        api_base.trim_end_matches('/')
    );
    let resp = client()?
        .get(&url)
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .map_err(transport_error)?;
    let (body, _ok) = read_body(resp).await?;
    parse_bot_info(&body)
}

/// Live send: fetch a tenant token, then
/// `POST /open-apis/im/v1/messages?receive_id_type=chat_id` with a
/// text message. `content` is a JSON-encoded string, per the API.
/// `Ok` → the sent message id (may be empty).
pub async fn send_text(
    api_base: &str,
    app_id: &str,
    app_secret: &str,
    chat_id: &str,
    text: &str,
) -> Result<String, String> {
    let token = fetch_tenant_token(api_base, app_id, app_secret).await?;
    let url = format!(
        "{}/open-apis/im/v1/messages?receive_id_type=chat_id",
        api_base.trim_end_matches('/')
    );
    let content = serde_json::json!({ "text": text }).to_string();
    let resp = client()?
        .post(&url)
        .header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({
            "receive_id": chat_id,
            "msg_type": "text",
            "content": content,
        }))
        .send()
        .await
        .map_err(transport_error)?;
    let (body, _ok) = read_body(resp).await?;
    parse_send(&body)
}

// ---------------------------------------------------------------------------
// Webhook envelope: verification token, URL verification, encryption
// ---------------------------------------------------------------------------

/// The verification token carried by a webhook payload: the top-level
/// `token` (URL-verification / schema 1.0 bodies) or `header.token`
/// (schema 2.0 event bodies).
pub fn webhook_token(body: &Value) -> Option<String> {
    body.get("token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| {
            body.get("header")
                .and_then(|h| h.get("token"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
        })
}

/// The challenge of a URL-verification payload
/// (`{"type": "url_verification", "token": ..., "challenge": ...}`),
/// or `None` for any other payload.
pub fn url_verification_challenge(body: &Value) -> Option<String> {
    if body.get("type").and_then(Value::as_str) != Some("url_verification") {
        return None;
    }
    body.get("challenge")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// Verify the `x-lark-signature` header of an encrypted webhook:
/// hex SHA-256 of `timestamp + nonce + encrypt_key + raw_body`.
/// Compared in constant time over the decoded digest bytes.
pub fn verify_signature(
    encrypt_key: &str,
    timestamp: &str,
    nonce: &str,
    raw_body: &str,
    signature_hex: &str,
) -> bool {
    let mut hasher = Sha256::new();
    hasher.update(timestamp.as_bytes());
    hasher.update(nonce.as_bytes());
    hasher.update(encrypt_key.as_bytes());
    hasher.update(raw_body.as_bytes());
    let digest = hasher.finalize();
    let expected = match hex_decode(signature_hex.trim()) {
        Some(b) => b,
        None => return false,
    };
    if expected.len() != digest.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in digest.iter().zip(expected.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Decode hex (either case); `None` on odd length or bad digits.
fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for i in (0..s.len()).step_by(2) {
        out.push(u8::from_str_radix(&s[i..i + 2], 16).ok()?);
    }
    Some(out)
}

/// AES-256-CBC decrypt with manual block chaining over the `aes`
/// block cipher re-exported by `aes-gcm` (already a direct dep —
/// no new dependency). Key = raw SHA-256 of the encrypt key;
/// IV = first 16 bytes of `data`; PKCS7 unpad at the end.
fn aes256_cbc_decrypt(encrypt_key: &str, data: &[u8]) -> Result<Vec<u8>, String> {
    use aes_gcm::aes::cipher::{BlockDecrypt, KeyInit};
    use aes_gcm::aes::{Aes256, Block};

    if data.len() <= 16 || data.len() % 16 != 0 {
        return Err("Feishu encrypted payload has a malformed length".to_string());
    }
    let key = Sha256::digest(encrypt_key.as_bytes());
    let cipher = Aes256::new(&key);
    let (iv, ciphertext) = data.split_at(16);
    let mut prev = iv.to_vec();
    let mut out = Vec::with_capacity(ciphertext.len());
    for chunk in ciphertext.chunks_exact(16) {
        let mut block = Block::clone_from_slice(chunk);
        cipher.decrypt_block(&mut block);
        for (b, p) in block.iter_mut().zip(prev.iter()) {
            *b ^= p;
        }
        prev = chunk.to_vec();
        out.extend_from_slice(&block);
    }
    // PKCS7 unpad: last byte n (1..=16), the last n bytes all equal n.
    let pad = match out.last() {
        Some(&b) if (1..=16).contains(&b) => b as usize,
        _ => return Err("Feishu encrypted payload has invalid PKCS7 padding".to_string()),
    };
    if out.len() < pad || out[out.len() - pad..].iter().any(|&b| b as usize != pad) {
        return Err("Feishu encrypted payload has invalid PKCS7 padding".to_string());
    }
    out.truncate(out.len() - pad);
    Ok(out)
}

/// AES-256-CBC encrypt — the mirror of [`aes256_cbc_decrypt`], used
/// ONLY by tests to build protocol-faithful encrypted fixtures with
/// the official algorithm.
#[cfg(test)]
pub(crate) fn aes256_cbc_encrypt(encrypt_key: &str, iv: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
    use aes_gcm::aes::cipher::{BlockEncrypt, KeyInit};
    use aes_gcm::aes::{Aes256, Block};

    let key = Sha256::digest(encrypt_key.as_bytes());
    let cipher = Aes256::new(&key);
    // PKCS7 pad to a multiple of 16 (a full block when already aligned).
    let pad = 16 - (plaintext.len() % 16);
    let mut padded = plaintext.to_vec();
    padded.extend(std::iter::repeat(pad as u8).take(pad));
    let mut out = iv.to_vec();
    let mut prev = iv.to_vec();
    for chunk in padded.chunks_exact(16) {
        let mut block_bytes = [0u8; 16];
        for i in 0..16 {
            block_bytes[i] = chunk[i] ^ prev[i];
        }
        let mut block = Block::clone_from_slice(&block_bytes);
        cipher.encrypt_block(&mut block);
        prev = block.to_vec();
        out.extend_from_slice(&block);
    }
    out
}

/// Decrypt an encrypted webhook body (`{"encrypt": <base64>}`) into
/// the plaintext JSON payload (a URL-verification body or a schema
/// 2.0 event envelope).
pub fn decrypt_payload(encrypt_key: &str, encrypt_b64: &str) -> Result<Value, String> {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(encrypt_b64.trim())
        .map_err(|_| "Feishu encrypted payload is not valid base64".to_string())?;
    let plain = aes256_cbc_decrypt(encrypt_key, &raw)?;
    let text = String::from_utf8(plain)
        .map_err(|_| "Feishu decrypted payload is not valid UTF-8".to_string())?;
    serde_json::from_str(&text)
        .map_err(|_| "Feishu decrypted payload is not valid JSON".to_string())
}

// ---------------------------------------------------------------------------
// Webhook events (schema 2.0)
// ---------------------------------------------------------------------------

/// Parse a schema-2.0 Feishu webhook body into inbound messages.
/// Only `im.message.receive_v1` events with `message_type == "text"`
/// from a human `sender_type == "user"` are kept — the bot's own
/// (`app`) messages and non-text messages are skipped, so a reply can
/// never loop. Mention placeholders (`@_user_1`, …) are replaced by
/// `@<display name>` from `message.mentions[]` (stripped when the
/// mention carries no name).
pub fn parse_webhook(body: &Value) -> Vec<InboundMessage> {
    let mut out = Vec::new();
    let event_type = body
        .get("header")
        .and_then(|h| h.get("event_type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if event_type != "im.message.receive_v1" {
        return out;
    }
    let event = match body.get("event") {
        Some(e) => e,
        None => return out,
    };
    if event
        .get("sender")
        .and_then(|s| s.get("sender_type"))
        .and_then(Value::as_str)
        != Some("user")
    {
        return out;
    }
    let message = match event.get("message") {
        Some(m) => m,
        None => return out,
    };
    if message.get("message_type").and_then(Value::as_str) != Some("text") {
        return out;
    }
    let content_raw = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("");
    let content: Value = match serde_json::from_str(content_raw) {
        Ok(v) => v,
        Err(_) => return out,
    };
    let mut text = content
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if let Some(mentions) = message.get("mentions").and_then(Value::as_array) {
        for mention in mentions {
            let key = mention.get("key").and_then(Value::as_str).unwrap_or("");
            if key.is_empty() {
                continue;
            }
            let name = mention
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let replacement = if name.is_empty() {
                String::new()
            } else {
                format!("@{name}")
            };
            text = text.replace(key, &replacement);
        }
    }
    let text = text.trim().to_string();
    if text.is_empty() {
        return out;
    }
    let chat_id = message
        .get("chat_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if chat_id.is_empty() {
        return out;
    }
    let id = message
        .get("message_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let sender = event
        .get("sender")
        .and_then(|s| s.get("sender_id"))
        .and_then(|sid| sid.get("open_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let ts = body
        .get("header")
        .and_then(|h| h.get("create_time"))
        .and_then(Value::as_str)
        .map(|s| s.to_string());
    out.push(InboundMessage {
        id,
        chat_id,
        sender,
        text,
        ts,
        language_code: None,
        image_file_id: None,
        images: Vec::new(),
        sender_is_bot: false,
    });
    out
}

/// Poll for ingress — Feishu has no polling API; inbound messages
/// arrive through the webhook queue (`poll_updates` drains it).
pub fn poll_ingress_hint() -> String {
    "Feishu không có API polling — nhận tin nhắn cần Event Subscription (HTTP) trỏ về webhook của Boom: xem docs/channels.md".to_string()
}

// ---------------------------------------------------------------------------
// Unified-login manifest (BBP P6 shape, following telegram_manifest)
// ---------------------------------------------------------------------------

/// The builtin manifest for Feishu — an in-core channel like
/// Telegram/Slack, so it declares the same descriptor shape from Rust
/// constants. The single login flow is the mautrix-style sequence:
/// external setup instructions, then the staged credential inputs
/// (app_id → app_secret verifies + persists, verification_token and
/// the optional encrypt_key land as stored secrets afterwards).
pub fn feishu_manifest() -> ChannelManifest {
    ChannelManifest {
        manifest_version: 1,
        id: "feishu".to_string(),
        display_name: "Feishu".to_string(),
        kind: ManifestKind::Builtin,
        version: env!("CARGO_PKG_VERSION").to_string(),
        protocol_versions: vec![1],
        // An official self-built app (Open Platform), not a
        // personal-account route.
        world: ChannelWorld::Business,
        unofficial: false,
        runtime: ManifestRuntime {
            kind: "in-core".to_string(),
            asset: None,
            entry: None,
        },
        transport: ManifestTransport {
            transport_type: "in-core".to_string(),
            bind: None,
            default_port: None,
        },
        state_dir: "channels".to_string(),
        config_schema: serde_json::json!({ "type": "object", "properties": {} }),
        secrets: vec![
            ManifestSecret {
                key: "app_secret".to_string(),
                storage: "channel-file".to_string(),
                required: true,
            },
            ManifestSecret {
                key: "verification_token".to_string(),
                storage: "channel-file".to_string(),
                required: true,
            },
            ManifestSecret {
                key: "encrypt_key".to_string(),
                storage: "channel-file".to_string(),
                required: false,
            },
        ],
        capabilities: super::model::builtin_capabilities("feishu")
            .expect("feishu has a builtin capability table"),
        login_flows: vec![LoginFlow {
            id: "app".to_string(),
            label_i18n: "loginFlow.feishuTitle".to_string(),
            steps: vec![
                "external_instructions:feishu-create-app".to_string(),
                "user_input:app_id".to_string(),
                "user_input:app_secret".to_string(),
                "user_input:verification_token".to_string(),
                "user_input:encrypt_key".to_string(),
            ],
        }],
        actions: ["message.send", "account.status"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        events: ["message.created"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        pacing: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::channels::mock::{closed_port_url, mock_server_n};

    /// One canned body that satisfies both calls of a verify/send
    /// sequence (the mock server answers the same body per request):
    /// tenant token + bot info + send data in a single payload.
    const COMBINED_BODY: &str = r#"{"code":0,"msg":"success","tenant_access_token":"t-mock-token","expire":7200,"bot":{"app_name":"Boomi","open_id":"ou_bot123","avatar_url":"https://..."},"data":{"message_id":"om_sent1"}}"#;

    #[test]
    fn parse_tenant_token_ok_and_rejected() {
        let body: Value = serde_json::from_str(
            r#"{"code":0,"msg":"success","tenant_access_token":"t-abc","expire":7200}"#,
        )
        .unwrap();
        assert_eq!(parse_tenant_token(&body).expect("token"), "t-abc");

        let body: Value = serde_json::from_str(
            r#"{"code":10003,"msg":"invalid param"}"#,
        )
        .unwrap();
        let err = parse_tenant_token(&body).unwrap_err();
        assert!(err.contains("10003"), "err: {err}");
    }

    #[test]
    fn parse_bot_info_ok() {
        let body: Value = serde_json::from_str(
            r#"{"code":0,"bot":{"activate_status":2,"app_name":"Boomi","open_id":"ou_bot123"}}"#,
        )
        .unwrap();
        let id = parse_bot_info(&body).expect("identity");
        assert_eq!(id.app_name, "Boomi");
        assert_eq!(id.open_id, "ou_bot123");
    }

    #[test]
    fn parse_send_ok_and_rejected() {
        let body: Value =
            serde_json::from_str(r#"{"code":0,"data":{"message_id":"om_1"}}"#).unwrap();
        assert_eq!(parse_send(&body).expect("send"), "om_1");
        let body: Value = serde_json::from_str(
            r#"{"code":230001,"msg":"invalid receive_id"}"#,
        )
        .unwrap();
        assert!(parse_send(&body).is_err());
    }

    #[tokio::test]
    async fn verify_credentials_fetches_token_then_bot_info() {
        let (base, handle) = mock_server_n(200, COMBINED_BODY, 2).await;
        let id = verify_credentials(&base, "cli_test_app", "test-secret")
            .await
            .expect("verify");
        assert_eq!(id.app_name, "Boomi");
        assert_eq!(id.open_id, "ou_bot123");
        let reqs = handle.await.expect("server task");
        assert_eq!(reqs.len(), 2);
        assert!(
            reqs[0].starts_with("POST /open-apis/auth/v3/tenant_access_token/internal "),
            "req: {}",
            reqs[0]
        );
        assert!(reqs[0].contains(r#""app_id":"cli_test_app""#), "req: {}", reqs[0]);
        assert!(
            reqs[1].starts_with("GET /open-apis/bot/v3/info "),
            "req: {}",
            reqs[1]
        );
        assert!(
            reqs[1].to_lowercase().contains("authorization: bearer t-mock-token"),
            "req: {}",
            reqs[1]
        );
    }

    #[tokio::test]
    async fn send_text_posts_documented_payload() {
        let (base, handle) = mock_server_n(200, COMBINED_BODY, 2).await;
        let mid = send_text(&base, "cli_test_app", "test-secret", "oc_chat1", "hello feishu")
            .await
            .expect("send");
        assert_eq!(mid, "om_sent1");
        let reqs = handle.await.expect("server task");
        assert_eq!(reqs.len(), 2);
        assert!(
            reqs[1].starts_with("POST /open-apis/im/v1/messages?receive_id_type=chat_id "),
            "req: {}",
            reqs[1]
        );
        assert!(reqs[1].contains(r#""receive_id":"oc_chat1""#), "req: {}", reqs[1]);
        assert!(reqs[1].contains(r#""msg_type":"text""#), "req: {}", reqs[1]);
        // content is a JSON-encoded string: {"text":"hello feishu"}
        assert!(
            reqs[1].contains(r#""content":"{\"text\":\"hello feishu\"}""#),
            "req: {}",
            reqs[1]
        );
        assert!(
            reqs[1].to_lowercase().contains("authorization: bearer t-mock-token"),
            "req: {}",
            reqs[1]
        );
    }

    #[tokio::test]
    async fn verify_credentials_connection_refused_is_generic() {
        let base = closed_port_url().await;
        let err = verify_credentials(&base, "cli_test_app", "test-secret")
            .await
            .unwrap_err();
        assert!(!err.is_empty());
        assert!(!err.contains("test-secret"), "err: {err}");
    }

    fn group_text_event() -> Value {
        serde_json::json!({
            "schema": "2.0",
            "header": {
                "event_id": "ev1",
                "event_type": "im.message.receive_v1",
                "create_time": "1729000000000",
                "token": "verify-token-1",
                "app_id": "cli_test_app",
                "tenant_key": "t1"
            },
            "event": {
                "sender": {
                    "sender_id": {"open_id": "ou_user1", "union_id": "on_1", "user_id": "u1"},
                    "sender_type": "user",
                    "tenant_key": "t1"
                },
                "message": {
                    "message_id": "om_msg1",
                    "chat_id": "oc_group1",
                    "chat_type": "group",
                    "message_type": "text",
                    "content": "{\"text\":\"@_user_1 hello there\"}",
                    "mentions": [
                        {"key": "@_user_1", "id": {"open_id": "ou_bot123"}, "name": "Boomi"}
                    ]
                }
            }
        })
    }

    #[test]
    fn parse_webhook_group_text_with_mention() {
        let msgs = parse_webhook(&group_text_event());
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].id, "om_msg1");
        assert_eq!(msgs[0].chat_id, "oc_group1");
        assert_eq!(msgs[0].sender.as_deref(), Some("ou_user1"));
        // Mention placeholder replaced by the mentioned display name.
        assert_eq!(msgs[0].text, "@Boomi hello there");
        assert_eq!(msgs[0].ts.as_deref(), Some("1729000000000"));
    }

    #[test]
    fn parse_webhook_p2p_text() {
        let mut body = group_text_event();
        body["event"]["message"]["chat_type"] = Value::String("p2p".to_string());
        body["event"]["message"]["chat_id"] = Value::String("oc_p2p1".to_string());
        body["event"]["message"]["content"] =
            Value::String(r#"{"text":"hi bot"}"#.to_string());
        body["event"]["message"].as_object_mut().unwrap().remove("mentions");
        let msgs = parse_webhook(&body);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].chat_id, "oc_p2p1");
        assert_eq!(msgs[0].text, "hi bot");
    }

    #[test]
    fn parse_webhook_skips_non_text_and_app_senders() {
        // Non-text message.
        let mut body = group_text_event();
        body["event"]["message"]["message_type"] = Value::String("image".to_string());
        body["event"]["message"]["content"] =
            Value::String(r#"{"image_key":"img_1"}"#.to_string());
        assert!(parse_webhook(&body).is_empty());

        // The bot's own / app-sent message must never loop.
        let mut body = group_text_event();
        body["event"]["sender"]["sender_type"] = Value::String("app".to_string());
        assert!(parse_webhook(&body).is_empty());

        // A non-message event type is a no-op.
        let mut body = group_text_event();
        body["header"]["event_type"] =
            Value::String("im.chat.member.bot.added_v1".to_string());
        assert!(parse_webhook(&body).is_empty());
    }

    #[test]
    fn webhook_token_and_challenge_extraction() {
        let v2 = group_text_event();
        assert_eq!(webhook_token(&v2).as_deref(), Some("verify-token-1"));
        assert_eq!(url_verification_challenge(&v2), None);

        let challenge_body: Value = serde_json::from_str(
            r#"{"challenge":"abc-123","token":"verify-token-1","type":"url_verification"}"#,
        )
        .unwrap();
        assert_eq!(webhook_token(&challenge_body).as_deref(), Some("verify-token-1"));
        assert_eq!(
            url_verification_challenge(&challenge_body).as_deref(),
            Some("abc-123")
        );
    }

    #[test]
    fn encrypt_decrypt_round_trip_with_official_algorithm() {
        // Encrypt a fixture with the official algorithm (AES-256-CBC,
        // key = SHA-256(encrypt_key), IV prefix, PKCS7) and decrypt
        // it through the module under test.
        let encrypt_key = "test-encrypt-key";
        let iv = [7u8; 16];
        let fixture = group_text_event().to_string();
        let sealed = aes256_cbc_encrypt(encrypt_key, &iv, fixture.as_bytes());
        let b64 = base64::engine::general_purpose::STANDARD.encode(&sealed);
        let body = decrypt_payload(encrypt_key, &b64).expect("decrypt");
        assert_eq!(body["header"]["event_type"], "im.message.receive_v1");
        let msgs = parse_webhook(&body);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].text, "@Boomi hello there");
        // Wrong key must fail (padding / UTF-8 / JSON gate), never
        // produce a payload.
        assert!(decrypt_payload("wrong-key", &b64).is_err());
    }

    #[test]
    fn signature_verify_accepts_and_rejects() {
        let encrypt_key = "test-encrypt-key";
        let raw_body = r#"{"encrypt":"c2VhbGVk"}"#;
        let timestamp = "1729000000";
        let nonce = "nonce-1";
        let mut hasher = Sha256::new();
        hasher.update(timestamp.as_bytes());
        hasher.update(nonce.as_bytes());
        hasher.update(encrypt_key.as_bytes());
        hasher.update(raw_body.as_bytes());
        let signature = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        assert!(verify_signature(encrypt_key, timestamp, nonce, raw_body, &signature));
        // Tampered body, wrong key, and garbage hex are all rejected.
        assert!(!verify_signature(
            encrypt_key,
            timestamp,
            nonce,
            r#"{"encrypt":"dGFtcGVyZWQ="}"#,
            &signature
        ));
        assert!(!verify_signature(
            "other-key",
            timestamp,
            nonce,
            raw_body,
            &signature
        ));
        assert!(!verify_signature(
            encrypt_key,
            timestamp,
            nonce,
            raw_body,
            "not-hex"
        ));
    }
}
