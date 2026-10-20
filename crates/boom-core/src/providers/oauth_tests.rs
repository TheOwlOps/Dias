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
