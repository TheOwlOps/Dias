//! Regression tests for the OAuth refresh flow.
//!
//! Bug (2026-10-20): `refresh_token()` parsed the refresh response with
//! the same parser as the initial exchange, which REQUIRES a
//! `refresh_token` field. Google/OpenAI/Anthropic never return one on
//! refresh, so every token refresh failed with "no refresh token
//! returned — re-authenticate" and OAuth providers (gemini-oauth,
//! claude-oauth, codex-oauth) could never chat after the first hour.

use super::oauth::{
    apply_refresh_response, decode_jwt_payload, identity_from_token_response, tokens_from_json,
    OAuthTokens,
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
