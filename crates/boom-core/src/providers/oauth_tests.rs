//! Regression tests for the OAuth refresh flow.
//!
//! Bug (2026-10-20): `refresh_token()` parsed the refresh response with
//! the same parser as the initial exchange, which REQUIRES a
//! `refresh_token` field. Google/OpenAI/Anthropic never return one on
//! refresh, so every token refresh failed with "no refresh token
//! returned — re-authenticate" and OAuth providers (gemini-oauth,
//! claude-oauth, codex-oauth) could never chat after the first hour.

use super::oauth::{apply_refresh_response, OAuthTokens};
use serde_json::json;

fn stored() -> OAuthTokens {
    OAuthTokens {
        refresh_token: "old-refresh".to_string(),
        access_token: "old-access".to_string(),
        expires_at: 0,
        email: String::new(),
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
