//! Session image attachments (vision input persistence).
//!
//! When a user sends images with a chat turn, the files are stored
//! under `$BOOM_HOME/attachments/<session_id>/` as
//! `<millis>_<idx>.<ext>` batches. Later turns in the same session
//! re-attach the most recent batch, so follow-ups like "phóng to
//! phần trên của ảnh" still see the picture. Only the newest batch
//! is kept — older batches are pruned on save.
//!
//! Videos ride the same request `images` array (discriminated by
//! mime) but NEVER become [`MessageImage`]s: a video is decoded and
//! stored as a real file under `$BOOM_HOME/uploads/`, and the turn
//! text gains a `[video attached: <path> — …]` reference line so
//! the bot analyses it with the `video_analyze` tool on the path.
//! Design cap for a video is [`MAX_VIDEO_BYTES`] (500 MB, per the
//! video-analysis design); over THIS route the practical limit is
//! lower — the server's global request-body cap
//! (`server::state::MAX_BODY_BYTES`, 12 MiB) — because the bytes
//! travel base64-encoded in the JSON body. Large videos reach the
//! bot as local paths or direct URLs instead, never via this route.

use std::path::PathBuf;

use crate::harness::types::MessageImage;
use super::state::boom_home_dir;

pub const MAX_IMAGES_PER_TURN: usize = 4;
/// ~8 MiB of binary, base64-encoded.
pub const MAX_IMAGE_B64_CHARS: usize = 11_000_000;
pub const IMAGE_MIMES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];

pub const MAX_VIDEOS_PER_TURN: usize = 4;
/// Design cap for one attached video, decoded bytes (500 MB).
/// Enforced when the upload is stored; the chat route's global
/// body cap is far smaller, so in practice only the streaming /
/// local-path ingest paths can approach this.
pub const MAX_VIDEO_BYTES: usize = 500 * 1024 * 1024;
pub const VIDEO_MIMES: [&str; 3] = ["video/mp4", "video/webm", "video/quicktime"];

fn video_ext_for(mime: &str) -> &'static str {
    match mime {
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        _ => "mp4",
    }
}

pub fn is_video_mime(mime: &str) -> bool {
    VIDEO_MIMES.contains(&mime)
}

/// Make a client-supplied file name safe to store on disk: keep
/// only the final path component, keep `[A-Za-z0-9._-]` (everything
/// else becomes `_`), strip leading dots (no hidden files, no
/// `..`), and fall back to `"video"` when nothing usable remains.
/// The stored extension is NOT taken from this name — it comes
/// from the validated mime — so a lying name cannot change the
/// file's type.
pub fn sanitize_upload_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stem = cleaned.trim_start_matches('.');
    // Drop any client extension; the mime-derived one is appended
    // at store time.
    let stem = stem.rsplit_once('.').map(|(s, _)| s).unwrap_or(stem);
    let stem: String = stem.chars().take(80).collect();
    if stem.is_empty() {
        "video".to_string()
    } else {
        stem
    }
}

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

fn validate_image_item(item: &serde_json::Value, i: usize) -> Result<MessageImage, String> {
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
    if !is_base64_text(data) {
        return Err(format!("images[{i}].data_base64 is not valid base64"));
    }
    Ok(MessageImage {
        mime: mime.to_string(),
        data_base64: data.to_string(),
    })
}

fn is_base64_text(data: &str) -> bool {
    data.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=')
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
        out.push(validate_image_item(item, i)?);
    }
    Ok(out)
}

/// One validated video attachment, still base64 in memory. It is
/// stored to disk by [`store_video_uploads`] and from then on is
/// referenced by path only — never as a [`MessageImage`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoUpload {
    /// Client-supplied file name, if any (sanitized at store time).
    pub name: Option<String>,
    pub mime: String,
    pub data_base64: String,
}

fn validate_video_item(item: &serde_json::Value, i: usize) -> Result<VideoUpload, String> {
    let mime = item.get("mime").and_then(|v| v.as_str()).unwrap_or("");
    if !VIDEO_MIMES.contains(&mime) {
        return Err(format!(
            "videos[{i}].mime must be one of: {}",
            VIDEO_MIMES.join(", ")
        ));
    }
    let data = item
        .get("data_base64")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if data.is_empty() {
        return Err(format!("videos[{i}].data_base64 is empty"));
    }
    // No per-item char cap here (unlike images): the design cap is
    // on decoded bytes and is enforced at store time; over the
    // chat route the global body cap binds long before that.
    if !is_base64_text(data) {
        return Err(format!("videos[{i}].data_base64 is not valid base64"));
    }
    Ok(VideoUpload {
        name: item
            .get("name")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        mime: mime.to_string(),
        data_base64: data.to_string(),
    })
}

/// Validate the video items of a client-supplied attachment list
/// (the same array images ride in; non-video items are ignored).
pub fn validate_videos(raw: &serde_json::Value) -> Result<Vec<VideoUpload>, String> {
    let arr = raw
        .as_array()
        .ok_or_else(|| "images must be an array".to_string())?;
    let mut out = Vec::new();
    for (i, item) in arr.iter().enumerate() {
        let mime = item.get("mime").and_then(|v| v.as_str()).unwrap_or("");
        if is_video_mime(mime) {
            out.push(validate_video_item(item, i)?);
        }
    }
    if out.len() > MAX_VIDEOS_PER_TURN {
        return Err(format!("too many videos (max {MAX_VIDEOS_PER_TURN})"));
    }
    Ok(out)
}

/// Everything one chat turn's attachment array carried, split by
/// kind: images for the vision path, stored-video paths for the
/// `video_analyze` path.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnAttachments {
    pub images: Vec<MessageImage>,
    pub video_paths: Vec<PathBuf>,
}

/// Validate a mixed attachment array (images + videos, told apart
/// by mime) and store any videos under `$BOOM_HOME/uploads/`.
/// Image handling is exactly [`validate_images`]'s rules — an
/// images-only array behaves identically to before. An item whose
/// mime is neither a known image nor a known video mime is
/// rejected with the image error, as before.
pub fn validate_attachments(raw: &serde_json::Value) -> Result<TurnAttachments, String> {
    let arr = raw
        .as_array()
        .ok_or_else(|| "images must be an array".to_string())?;
    let mut images = Vec::new();
    let mut videos = Vec::new();
    for (i, item) in arr.iter().enumerate() {
        let mime = item.get("mime").and_then(|v| v.as_str()).unwrap_or("");
        if is_video_mime(mime) {
            videos.push(validate_video_item(item, i)?);
        } else {
            images.push(validate_image_item(item, i)?);
        }
    }
    if images.len() > MAX_IMAGES_PER_TURN {
        return Err(format!("too many images (max {MAX_IMAGES_PER_TURN})"));
    }
    if videos.len() > MAX_VIDEOS_PER_TURN {
        return Err(format!("too many videos (max {MAX_VIDEOS_PER_TURN})"));
    }
    let video_paths = store_video_uploads(&videos)?;
    Ok(TurnAttachments { images, video_paths })
}

/// Directory chat-attached videos are stored in.
pub fn uploads_dir() -> PathBuf {
    boom_home_dir().join("uploads")
}

/// Decode and store validated video uploads under
/// `$BOOM_HOME/uploads/` as `<millis>-<sanitized name>.<ext>`,
/// returning the stored paths in upload order. The extension
/// comes from the validated mime, never from the client name.
pub fn store_video_uploads(videos: &[VideoUpload]) -> Result<Vec<PathBuf>, String> {
    store_video_uploads_in(&uploads_dir(), videos)
}

fn store_video_uploads_in(dir: &std::path::Path, videos: &[VideoUpload]) -> Result<Vec<PathBuf>, String> {
    use base64::Engine;
    if videos.is_empty() {
        return Ok(Vec::new());
    }
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("could not create the uploads directory: {e}"))?;
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let mut out = Vec::with_capacity(videos.len());
    for (i, video) in videos.iter().enumerate() {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(video.data_base64.as_bytes())
            .map_err(|_| format!("videos[{i}].data_base64 is not valid base64"))?;
        if bytes.len() > MAX_VIDEO_BYTES {
            return Err(format!(
                "videos[{i}] is too large (max {} bytes)",
                MAX_VIDEO_BYTES
            ));
        }
        let stem = sanitize_upload_name(video.name.as_deref().unwrap_or("video"));
        let name = format!("{millis}_{i}-{stem}.{}", video_ext_for(&video.mime));
        let path = dir.join(name);
        std::fs::write(&path, &bytes)
            .map_err(|e| format!("could not store the uploaded video: {e}"))?;
        out.push(path);
    }
    Ok(out)
}

/// The reference line a stored video adds to a turn's text: the
/// bot is told the exact local path and the tool to analyse it
/// with, so the video is reachable instead of a bare placeholder.
pub fn video_reference_line(path: &std::path::Path) -> String {
    format!(
        "[video attached: {} — use video_analyze with this path to analyse it]",
        path.display()
    )
}

/// Append one [`video_reference_line`] per stored video to a
/// turn's prompt text (no-op when there are no videos).
pub fn append_video_references(prompt: &str, video_paths: &[PathBuf]) -> String {
    if video_paths.is_empty() {
        return prompt.to_string();
    }
    let mut out = prompt.to_string();
    for path in video_paths {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&video_reference_line(path));
    }
    out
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
    fn validate_videos_accepts_video_mimes_and_rejects_others() {
        // "aGVsbG8=" is "hello" — payload content is irrelevant here.
        for mime in ["video/mp4", "video/webm", "video/quicktime"] {
            let v = validate_videos(&json!([{"mime": mime, "data_base64": "aGVsbG8=", "name": "clip.mp4"}]))
                .unwrap_or_else(|e| panic!("{mime} should validate: {e}"));
            assert_eq!(v.len(), 1);
            assert_eq!(v[0].mime, mime);
            assert_eq!(v[0].name.as_deref(), Some("clip.mp4"));
        }
        // A non-video payload (e.g. an executable) is not a video.
        assert!(validate_videos(&json!([{"mime": "video/mp4", "data_base64": "aGVsbG8="}])).is_ok());
        let mixed = json!([
            {"mime": "image/png", "data_base64": "aGVsbG8="},
            {"mime": "application/x-msdownload", "data_base64": "aGVsbG8="},
        ]);
        // Non-video items are ignored by the video validator…
        assert_eq!(validate_videos(&mixed).unwrap().len(), 0);
        // …but the combined validator rejects the unknown mime.
        assert!(validate_attachments(&mixed).is_err());
        // Bad base64 / empty data on a video item.
        assert!(validate_videos(&json!([{"mime": "video/mp4", "data_base64": "not base64!!"}])).is_err());
        assert!(validate_videos(&json!([{"mime": "video/mp4", "data_base64": ""}])).is_err());
        // Too many videos.
        let many: Vec<_> = (0..MAX_VIDEOS_PER_TURN + 1)
            .map(|_| json!({"mime": "video/mp4", "data_base64": "aGVsbG8="}))
            .collect();
        assert!(validate_videos(&Value::Array(many)).is_err());
    }

    #[test]
    fn sanitize_upload_name_strips_paths_and_lies() {
        assert_eq!(sanitize_upload_name("clip.mp4"), "clip");
        assert_eq!(sanitize_upload_name("../../etc/evil.mp4"), "evil");
        assert_eq!(sanitize_upload_name("..\\..\\win.mov"), "win");
        assert_eq!(sanitize_upload_name("my video!.webm"), "my_video_");
        assert_eq!(sanitize_upload_name(""), "video");
        assert_eq!(sanitize_upload_name("..."), "video");
        assert_eq!(sanitize_upload_name(".hidden.mp4"), "hidden");
        // A lying extension does not survive into the stem.
        assert_eq!(sanitize_upload_name("photo.png.exe"), "photo.png");
    }

    #[test]
    fn store_video_uploads_writes_decoded_bytes_with_mime_extension() {
        let dir = std::env::temp_dir().join(format!("boom-upload-test-{}", std::process::id()));
        let videos = vec![
            VideoUpload { name: Some("../clip one.mp4".into()), mime: "video/mp4".into(), data_base64: "aGVsbG8=".into() },
            VideoUpload { name: None, mime: "video/quicktime".into(), data_base64: "d29ybGQ=".into() },
        ];
        let paths = store_video_uploads_in(&dir, &videos).unwrap();
        assert_eq!(paths.len(), 2);
        assert_eq!(std::fs::read(&paths[0]).unwrap(), b"hello");
        assert_eq!(std::fs::read(&paths[1]).unwrap(), b"world");
        let n0 = paths[0].file_name().unwrap().to_str().unwrap().to_string();
        let n1 = paths[1].file_name().unwrap().to_str().unwrap().to_string();
        assert!(n0.ends_with("-clip_one.mp4"), "stored name: {n0}");
        assert!(n1.ends_with("-video.mov"), "stored name: {n1}");
        // Corrupt base64 that passed the alphabet check still fails at decode.
        let bad = vec![VideoUpload { name: None, mime: "video/mp4".into(), data_base64: "a===".into() }];
        assert!(store_video_uploads_in(&dir, &bad).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_attachments_images_only_matches_validate_images() {
        let raw = json!([{"mime": "image/png", "data_base64": "aGVsbG8="}]);
        let turn = validate_attachments(&raw).unwrap();
        assert_eq!(turn.images, validate_images(&raw).unwrap());
        assert!(turn.video_paths.is_empty());
        // The reference line names the path and the tool, verbatim shape.
        let line = video_reference_line(std::path::Path::new("/boom/uploads/1-clip.mp4"));
        assert_eq!(
            line,
            "[video attached: /boom/uploads/1-clip.mp4 — use video_analyze with this path to analyse it]"
        );
        let prompt = append_video_references("what happens here?", &[PathBuf::from("/boom/uploads/1-clip.mp4")]);
        assert_eq!(prompt, format!("what happens here?\n{line}"));
        assert_eq!(append_video_references("unchanged", &[]), "unchanged");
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
