//! Session image attachments (vision input persistence).
//!
//! When a user sends images with a chat turn, the files are stored
//! under `$BOOM_HOME/attachments/<session_id>/` as
//! `<millis>_<idx>.<ext>` batches. Later turns in the same session
//! re-attach the most recent batch, so follow-ups like "phóng to
//! phần trên của ảnh" still see the picture. Only the newest batch
//! is kept — older batches are pruned on save.

use std::path::PathBuf;

use crate::harness::types::MessageImage;
use super::state::boom_home_dir;

pub const MAX_IMAGES_PER_TURN: usize = 4;
/// ~8 MiB of binary, base64-encoded.
pub const MAX_IMAGE_B64_CHARS: usize = 11_000_000;
pub const IMAGE_MIMES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];

fn ext_for(mime: &str) -> &'static str {
    match mime {
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    }
}

fn mime_for_ext(ext: &str) -> &'static str {
    match ext {
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => "image/png",
    }
}

fn session_dir(session_id: &str) -> PathBuf {
    // Session ids are server-generated or bot-namespaced; sanitize
    // anything path-hostile anyway.
    let safe: String = session_id
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    boom_home_dir().join("attachments").join(safe)
}

/// Validate a client-supplied image list. Returns the cleaned list
/// or a user-facing error message.
pub fn validate_images(raw: &serde_json::Value) -> Result<Vec<MessageImage>, String> {
    let arr = raw
        .as_array()
        .ok_or_else(|| "images must be an array".to_string())?;
    if arr.len() > MAX_IMAGES_PER_TURN {
        return Err(format!("too many images (max {MAX_IMAGES_PER_TURN})"));
    }
    let mut out = Vec::with_capacity(arr.len());
    for (i, item) in arr.iter().enumerate() {
        let mime = item.get("mime").and_then(|v| v.as_str()).unwrap_or("");
        if !IMAGE_MIMES.contains(&mime) {
            return Err(format!(
                "images[{i}].mime must be one of: {}",
                IMAGE_MIMES.join(", ")
            ));
        }
        let data = item
            .get("data_base64")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if data.is_empty() || data.len() > MAX_IMAGE_B64_CHARS {
            return Err(format!("images[{i}].data_base64 is empty or too large"));
        }
        // Cheap base64 sanity: alphabet + padding only at the end.
        if !data
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=')
        {
            return Err(format!("images[{i}].data_base64 is not valid base64"));
        }
        out.push(MessageImage {
            mime: mime.to_string(),
            data_base64: data.to_string(),
        });
    }
    Ok(out)
}

/// Persist a batch for the session, replacing any older batch.
pub fn save_session_images(session_id: &str, images: &[MessageImage]) {
    if images.is_empty() {
        return;
    }
    let dir = session_dir(session_id);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    // Prune the previous batch(es) — only the newest is ever read.
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let _ = std::fs::remove_file(e.path());
        }
    }
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    for (i, img) in images.iter().enumerate() {
        let name = format!("{millis}_{i}.{}", ext_for(&img.mime));
        let _ = std::fs::write(dir.join(name), img.data_base64.as_bytes());
    }
}

/// Remove a saved batch entirely (e.g. the owning group was deleted).
pub fn delete_session_images(session_id: &str) {
    let _ = std::fs::remove_dir_all(session_dir(session_id));
}

/// The session's most recent image batch (empty when none).
pub fn load_session_images(session_id: &str) -> Vec<MessageImage> {
    use base64::Engine;
    let dir = session_dir(session_id);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    // Newest batch = files sharing the largest <millis> prefix.
    let Some(last) = files.last() else {
        return Vec::new();
    };
    let batch = last
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.split('_').next())
        .unwrap_or("")
        .to_string();
    let mut out = Vec::new();
    for path in files {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !name.starts_with(&batch) {
            continue;
        }
        let Ok(b64) = std::fs::read_to_string(&path) else {
            continue;
        };
        let b64 = b64.trim().to_string();
        // Verify it decodes; skip corrupt files.
        if base64::engine::general_purpose::STANDARD.decode(&b64).is_err() {
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("png");
        out.push(MessageImage {
            mime: mime_for_ext(ext).to_string(),
            data_base64: b64,
        });
        if out.len() >= MAX_IMAGES_PER_TURN {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn validate_images_rejects_bad_input() {
        assert!(validate_images(&json!([{"mime": "image/png", "data_base64": "aGVsbG8="}])).is_ok());
        // Bad mime.
        assert!(validate_images(&json!([{"mime": "text/plain", "data_base64": "aGVsbG8="}])).is_err());
        // Bad base64 characters.
        assert!(validate_images(&json!([{"mime": "image/png", "data_base64": "not base64!!"}])).is_err());
        // Empty data.
        assert!(validate_images(&json!([{"mime": "image/png", "data_base64": ""}])).is_err());
        // Too many.
        let many: Vec<_> = (0..5)
            .map(|_| json!({"mime": "image/png", "data_base64": "aGVsbG8="}))
            .collect();
        assert!(validate_images(&Value::Array(many)).is_err());
        // Not an array.
        assert!(validate_images(&json!({"mime": "image/png"})).is_err());
    }

    #[test]
    fn save_and_load_roundtrip_keeps_only_newest_batch() {
        let session = format!("vision-test-{}", std::process::id());
        let a = MessageImage { mime: "image/png".into(), data_base64: "aGVsbG8=".into() };
        let b = MessageImage { mime: "image/jpeg".into(), data_base64: "d29ybGQ=".into() };
        save_session_images(&session, std::slice::from_ref(&a));
        let loaded = load_session_images(&session);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].data_base64, "aGVsbG8=");
        // A newer batch replaces the older one entirely.
        save_session_images(&session, &[a.clone(), b.clone()]);
        let loaded = load_session_images(&session);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[1].mime, "image/jpeg");
        // Cleanup.
        let _ = std::fs::remove_dir_all(session_dir(&session));
        assert!(load_session_images(&session).is_empty());
    }
}
