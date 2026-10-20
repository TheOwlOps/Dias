//! Tests for the Gemini OAuth (CloudCode v1internal) envelope helpers.

use serde_json::json;

use super::gemini_oauth::{parse_project_id, unwrap_response, wrap_body};

#[test]
fn wrap_body_uses_v1internal_envelope() {
    let inner = json!({ "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }] });
    let wrapped = wrap_body("gemini-3.8-flash", "my-project", inner.clone());
    assert_eq!(wrapped["model"], "gemini-3.8-flash");
    assert_eq!(wrapped["project"], "my-project");
    assert_eq!(wrapped["request"], inner);
}

#[test]
fn unwrap_response_extracts_inner() {
    let v = json!({ "response": { "candidates": [] }, "traceId": "x" });
    let inner = unwrap_response(v);
    assert!(inner.get("candidates").is_some());
    // A bare (unwrapped) body passes through untouched.
    let bare = json!({ "candidates": [] });
    assert_eq!(unwrap_response(bare.clone()), bare);
}

#[test]
fn parse_project_id_accepts_string_and_object_forms() {
    assert_eq!(
        parse_project_id(&json!({ "cloudaicompanionProject": "projects/abc-123" })),
        Some("abc-123".to_string())
    );
    assert_eq!(
        parse_project_id(&json!({ "cloudaicompanionProject": "abc-123" })),
        Some("abc-123".to_string())
    );
    assert_eq!(
        parse_project_id(&json!({ "cloudaicompanionProject": { "id": "xyz" } })),
        Some("xyz".to_string())
    );
}

#[test]
fn parse_project_id_none_when_absent_or_blank() {
    // The free-individual loadCodeAssist answer: tiers only, no project.
    assert_eq!(
        parse_project_id(&json!({ "allowedTiers": [], "ineligibleTiers": [] })),
        None
    );
    assert_eq!(
        parse_project_id(&json!({ "cloudaicompanionProject": "" })),
        None
    );
    assert_eq!(
        parse_project_id(&json!({ "cloudaicompanionProject": { "name": "x" } })),
        None
    );
}
