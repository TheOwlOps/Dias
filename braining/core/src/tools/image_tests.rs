use super::*;

// A 1x1 transparent PNG, base64-encoded (standard Gemini part shape).
const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

#[test]
fn extracts_inline_image_from_antigravity_envelope() {
    let v = serde_json::json!({
        "response": {
            "candidates": [{
                "content": { "parts": [
                    { "text": "here you go" },
                    { "inlineData": { "mimeType": "image/png", "data": TINY_PNG_B64 } }
                ]}
            }]
        }
    });
    let (mime, bytes) = extract_inline_image(&v).expect("image present");
    assert_eq!(mime, "image/png");
    assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G']));
    assert_eq!(extract_text_note(&v).as_deref(), Some("here you go"));
}

#[test]
fn no_image_returns_none() {
    let v = serde_json::json!({
        "candidates": [{ "content": { "parts": [{ "text": "I cannot draw that" }] } }]
    });
    assert!(extract_inline_image(&v).is_none());
    assert_eq!(
        extract_text_note(&v).as_deref(),
        Some("I cannot draw that")
    );
}
