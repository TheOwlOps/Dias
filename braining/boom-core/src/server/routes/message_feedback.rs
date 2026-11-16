//! Per-message feedback (like / dislike), minimal and additive.
//!
//! `POST /api/messages/{message_id}/feedback` with body
//! `{"value": "like" | "dislike"}` stores the viewer's verdict for
//! that message; posting again REPLACES the previous value
//! (idempotent upsert). `GET` on the same path returns the current
//! record, or `value: null` when the message has no feedback yet.
//! The message itself is NOT required to exist in storage — feedback
//! is keyed by the message id exactly as given, so any surface
//! (DM, group, channel mirror) can attach feedback to its own ids.
//!
//! Persistence follows the `tools/plan.rs` plans.json precedent: one
//! small JSON file under `boom_home_dir()` (`message_feedback.json`),
//! load-modify-save under a process-wide lock (same pattern as
//! `bot_template_store`). Deliberately NOT part of the storage crate.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use axum::extract::Path as AxumPath;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::server::state::{boom_home_dir, now_iso};
use crate::server::{ApiError, JsonBody};

/// One stored feedback verdict.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedbackRecord {
    pub message_id: String,
    /// `"like"` or `"dislike"` (validated at the handler).
    pub value: String,
    /// `now_iso()` timestamp of the last write.
    pub updated_at: String,
}

/// Process-wide lock guarding load-modify-save cycles on the
/// feedback file, so two concurrent posts can't lose each other.
static STORE_LOCK: Mutex<()> = Mutex::new(());

fn store_lock() -> std::sync::MutexGuard<'static, ()> {
    STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn default_feedback_path() -> PathBuf {
    boom_home_dir().join("message_feedback.json")
}

fn load_all_at(path: &Path) -> HashMap<String, FeedbackRecord> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_all_at(
    path: &Path,
    data: &HashMap<String, FeedbackRecord>,
) -> Result<(), ApiError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            ApiError::new(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to store feedback: {e}"),
            )
        })?;
    }
    let body = serde_json::to_string_pretty(data).map_err(|e| {
        ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to store feedback: {e}"),
        )
    })?;
    std::fs::write(path, body).map_err(|e| {
        ApiError::new(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to store feedback: {e}"),
        )
    })
}

/// The stored record for `message_id`, read fresh from `path`.
pub fn get_feedback_at(path: &Path, message_id: &str) -> Option<FeedbackRecord> {
    load_all_at(path).get(message_id).cloned()
}

/// Upsert the verdict for `message_id` in the file at `path` and
/// return the stored record. Re-posting replaces the old value.
pub fn set_feedback_at(
    path: &Path,
    message_id: &str,
    value: &str,
) -> Result<FeedbackRecord, ApiError> {
    let _guard = store_lock();
    let mut all = load_all_at(path);
    let record = FeedbackRecord {
        message_id: message_id.to_string(),
        value: value.to_string(),
        updated_at: now_iso(),
    };
    all.insert(message_id.to_string(), record.clone());
    save_all_at(path, &all)?;
    Ok(record)
}

/// `GET /api/messages/{message_id}/feedback` → 200
/// `{ok: true, feedback: {message_id, value, updated_at}}`; when the
/// message has no feedback, `value` (and `updated_at`) are `null` —
/// absence is a normal state, not an error.
pub async fn get_message_feedback(
    AxumPath(message_id): AxumPath<String>,
) -> Json<Value> {
    match get_feedback_at(&default_feedback_path(), &message_id) {
        Some(record) => Json(json!({ "ok": true, "feedback": record })),
        None => Json(json!({
            "ok": true,
            "feedback": {
                "message_id": message_id,
                "value": null,
                "updated_at": null,
            },
        })),
    }
}

/// `POST /api/messages/{message_id}/feedback` — body
/// `{"value": "like" | "dislike"}`; anything else is a 400.
/// Responds 200 `{ok: true, feedback: <stored record>}`. Re-posting
/// replaces the previous verdict.
pub async fn post_message_feedback(
    AxumPath(message_id): AxumPath<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let value = match body.get("value").and_then(|v| v.as_str()) {
        Some(v @ ("like" | "dislike")) => v.to_string(),
        _ => {
            return Err(ApiError::bad_request(
                "value must be \"like\" or \"dislike\"",
            ))
        }
    };
    if message_id.trim().is_empty() {
        return Err(ApiError::bad_request("message_id is required"));
    }
    let record = set_feedback_at(&default_feedback_path(), &message_id, &value)?;
    Ok(Json(json!({ "ok": true, "feedback": record })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;

    /// BOOM_HOME redirect, mirroring bot_templates' TempHome: the
    /// handlers resolve their store path from `boom_home_dir()`.
    struct TempHome {
        _guard: tokio::sync::MutexGuard<'static, ()>,
        _dir: tempfile::TempDir,
        prev: Option<String>,
    }

    impl TempHome {
        async fn set() -> Self {
            let guard = crate::connectors::TEST_ENV_LOCK.lock().await;
            let dir = tempfile::tempdir().unwrap();
            let prev = std::env::var("BOOM_HOME").ok();
            std::env::set_var("BOOM_HOME", dir.path());
            Self { _guard: guard, _dir: dir, prev }
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var("BOOM_HOME", v),
                None => std::env::remove_var("BOOM_HOME"),
            }
        }
    }

    fn body(value: Value) -> JsonBody {
        let mut map = serde_json::Map::new();
        map.insert("value".to_string(), value);
        JsonBody(map)
    }

    #[tokio::test]
    async fn post_like_then_get_like() {
        let _home = TempHome::set().await;
        let Json(posted) = post_message_feedback(
            AxumPath("msg-1".to_string()),
            body(json!("like")),
        )
        .await
        .unwrap();
        assert_eq!(posted["ok"], true);
        assert_eq!(posted["feedback"]["message_id"], "msg-1");
        assert_eq!(posted["feedback"]["value"], "like");
        assert!(posted["feedback"]["updated_at"].is_string());

        let Json(fetched) = get_message_feedback(AxumPath("msg-1".to_string())).await;
        assert_eq!(fetched["ok"], true);
        assert_eq!(fetched["feedback"]["value"], "like");
        assert_eq!(
            fetched["feedback"]["updated_at"],
            posted["feedback"]["updated_at"]
        );
    }

    #[tokio::test]
    async fn post_dislike_replaces_like() {
        let _home = TempHome::set().await;
        let _ = post_message_feedback(AxumPath("msg-2".to_string()), body(json!("like")))
            .await
            .unwrap();
        let Json(posted) = post_message_feedback(
            AxumPath("msg-2".to_string()),
            body(json!("dislike")),
        )
        .await
        .unwrap();
        assert_eq!(posted["feedback"]["value"], "dislike");
        let Json(fetched) = get_message_feedback(AxumPath("msg-2".to_string())).await;
        assert_eq!(fetched["feedback"]["value"], "dislike");
        // Still exactly one record for the id — replace, not append.
        let all = load_all_at(&default_feedback_path());
        assert_eq!(all.len(), 1);
    }

    #[tokio::test]
    async fn get_unknown_message_returns_null_value() {
        let _home = TempHome::set().await;
        let Json(fetched) =
            get_message_feedback(AxumPath("never-seen".to_string())).await;
        assert_eq!(fetched["ok"], true);
        assert_eq!(fetched["feedback"]["message_id"], "never-seen");
        assert!(fetched["feedback"]["value"].is_null());
        assert!(fetched["feedback"]["updated_at"].is_null());
    }

    #[tokio::test]
    async fn post_invalid_value_is_400() {
        let _home = TempHome::set().await;
        for bad in [json!("love"), json!(""), json!(1), json!(null)] {
            let err = post_message_feedback(
                AxumPath("msg-3".to_string()),
                body(bad.clone()),
            )
            .await
            .expect_err("invalid value must be rejected");
            assert_eq!(
                err.into_response().status(),
                axum::http::StatusCode::BAD_REQUEST,
                "value {bad} must be a 400"
            );
        }
        // Nothing was stored for the rejected posts.
        let Json(fetched) = get_message_feedback(AxumPath("msg-3".to_string())).await;
        assert!(fetched["feedback"]["value"].is_null());
    }

    #[test]
    fn feedback_survives_store_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("message_feedback.json");
        let saved = set_feedback_at(&path, "msg-9", "like").unwrap();
        assert_eq!(saved.value, "like");
        // A fresh load from disk (new process equivalent) sees it.
        let loaded = get_feedback_at(&path, "msg-9").expect("record must persist");
        assert_eq!(loaded, saved);
        // And the file really is the JSON map keyed by message id.
        let raw: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["msg-9"]["value"], "like");
        assert_eq!(raw["msg-9"]["message_id"], "msg-9");
    }
}
