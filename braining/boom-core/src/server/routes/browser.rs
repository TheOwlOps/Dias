//! Bot Browser v2 routes: live view, viewer input/control, pool
//! status, and the saved-login vault.
//!
//! Backing machinery: `crate::tools::browser` (the BrowserManager
//! and the saved-login storage).
//!
//! View transport: **SSE**, not WebSocket — axum's `ws` feature
//! needs `tokio-tungstenite`, which is not in this build's
//! dependency tree, so the view is a one-way frame stream and
//! viewer→server messages travel over the companion POST:
//!
//! * `GET  /api/browser/view?bot_id=` — SSE stream; each event is
//!   `event: frame` with data `{"bot_id", "jpeg_base64", "width",
//!   "height"}`. Connecting issues `view_start` for the bot;
//!   viewers are refcounted per bot and the last disconnect issues
//!   `view_stop` (plus a control release if a viewer held it).
//! * `POST /api/browser/view/input` `{bot_id, type, …}` —
//!   `type: "input"` forwards the remaining fields to the sidecar's
//!   `input` method; `type: "take"` / `"release"` map to
//!   `control_set` held true/false.
//! * `POST /api/browser/control` `{bot_id, held}` — programmatic
//!   control parity with the view messages.
//! * `GET  /api/browser/status` — the sidecar pool status,
//!   passed through verbatim.
//! * `GET  /api/browser/logins` → `[{host, username}]` (never
//!   passwords); `POST /api/browser/logins` `{host, username,
//!   password}`; `DELETE /api/browser/logins/{host}`.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Mutex, OnceLock};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive};
use axum::response::{IntoResponse, Response, Sse};
use axum::Json;
use futures_util::{stream::unfold, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};

use super::super::state::AppState;
use super::super::{ApiError, JsonBody};
use crate::tools::browser as bb;

// ---------------------------------------------------------------------------
// Viewer bookkeeping (per bot): how many view streams are open, and
// whether one of them took control (so the last disconnect can
// release it). Programmatic control via /api/browser/control is NOT
// tracked here — that caller manages its own hold.
// ---------------------------------------------------------------------------

#[derive(Default)]
struct ViewerEntry {
    count: usize,
    viewer_held: bool,
}

fn viewers() -> &'static Mutex<HashMap<String, ViewerEntry>> {
    static VIEWERS: OnceLock<Mutex<HashMap<String, ViewerEntry>>> = OnceLock::new();
    VIEWERS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn viewer_join(bot_id: &str) {
    let mut map = viewers().lock().unwrap();
    map.entry(bot_id.to_string()).or_default().count += 1;
}

fn viewer_set_held(bot_id: &str, held: bool) {
    let mut map = viewers().lock().unwrap();
    if let Some(entry) = map.get_mut(bot_id) {
        entry.viewer_held = held;
    }
}

/// Whether a live viewer of this bot currently holds control,
/// per this route's own bookkeeping. Programmatic holds taken via
/// `/api/browser/control` are deliberately NOT visible here (that
/// caller manages its own hold); the sidecar's `controlHeld` map
/// remains the authoritative gate for those.
fn viewer_is_held(bot_id: &str) -> bool {
    let map = viewers().lock().unwrap();
    map.get(bot_id).map(|e| e.viewer_held).unwrap_or(false)
}

/// RAII: leaving decrements the bot's viewer count; the last
/// viewer out releases viewer-held control and stops the frame
/// stream (`view_stop`).
struct ViewerGuard {
    bot_id: String,
}

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        let (is_last, was_held) = {
            let mut map = viewers().lock().unwrap();
            match map.get_mut(&self.bot_id) {
                Some(entry) => {
                    entry.count = entry.count.saturating_sub(1);
                    if entry.count == 0 {
                        let held = entry.viewer_held;
                        map.remove(&self.bot_id);
                        (true, held)
                    } else {
                        (false, false)
                    }
                }
                None => (false, false),
            }
        };
        if is_last {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let bot_id = self.bot_id.clone();
                handle.spawn(async move {
                    let mgr = bb::manager();
                    if was_held {
                        let _ = mgr.set_control(&bot_id, false, None).await;
                    }
                    let _ = mgr.view_stop(&bot_id).await;
                });
            }
        }
    }
}

fn upstream(err: crate::tools::ToolError) -> ApiError {
    ApiError::new(StatusCode::BAD_GATEWAY, err.to_string())
}

fn body_bot_id(body: &Value) -> Result<String, ApiError> {
    body.get("bot_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| ApiError::bad_request("bot_id is required"))
}

// ---------------------------------------------------------------------------
// Live view (SSE) + viewer input
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct ViewQuery {
    pub bot_id: Option<String>,
}

/// One failed-view_start as an SSE `error` event
/// (`data: {"error": "<message>"}`). The desktop panel treats this
/// event as definitive: it closes its EventSource instead of
/// auto-reconnecting, and marks any frame on screen as stale.
fn view_error_event(message: &str) -> Event {
    let data = json!({ "error": message }).to_string();
    Event::default().event("error").data(data)
}

/// `GET /api/browser/view?bot_id=` — SSE stream of `frame` events
/// for one bot's live view.
///
/// The response is returned IMMEDIATELY and `view_start` runs in a
/// spawned task (WS-A): awaiting it here used to hold the response
/// — and every frame — hostage for the sidecar's whole cold-start
/// chain (launch + rehydration navigation; measured 33.6 s to first
/// byte for a cold bot), even though the sidecar now attaches the
/// screencast before that navigation and frames are ready within
/// ~1 s. The frame subscription is created BEFORE the spawn so
/// frames emitted during the cold start are buffered by the
/// broadcast channel instead of dropped. If `view_start` fails, the
/// stream emits ONE `error` event (see [`view_error_event`]) and
/// then ends — NOT a bare 200 close, which the desktop EventSource
/// answered with an endless ~3s reconnect loop, each retry
/// re-issuing `view_start` (and racing `view_stop` via the viewer
/// guard) while any frame already on screen kept looking live.
pub async fn view_stream(
    State(_state): State<AppState>,
    Query(query): Query<ViewQuery>,
) -> Result<Response, ApiError> {
    let bot_id = query
        .bot_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "default".to_string());
    let mgr = bb::manager();
    let frames = mgr.subscribe_frames(&bot_id);
    viewer_join(&bot_id);
    let guard = ViewerGuard {
        bot_id: bot_id.clone(),
    };
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<Result<(), String>>();
    {
        let bot_id = bot_id.clone();
        tokio::spawn(async move {
            let res = mgr
                .view_start(&bot_id)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string());
            let _ = done_tx.send(res);
        });
    }
    // State: (frames, guard, done_rx, end_after_current). The last
    // flag is set only when the current item is the terminal
    // `error` event for a failed view_start: the NEXT unfold call
    // then ends the stream, so the client receives exactly one
    // error event before the close.
    let stream = unfold(
        (frames, guard, Some(done_rx), false),
        |(mut frames, guard, done_rx, end_after)| async move {
            if end_after {
                return None;
            }
            let mut done_rx = done_rx;
            loop {
                match &mut done_rx {
                    // view_start still in flight: race it against the
                    // frames — early frames win and are delivered,
                    // a failure emits the error event, then ends.
                    Some(rx) => {
                        tokio::select! {
                            frame = frames.next() => {
                                match frame {
                                    Some(frame) => {
                                        return Some((Ok::<Event, Infallible>(frame_event(&frame)), (frames, guard, done_rx, false)));
                                    }
                                    None => return None,
                                }
                            }
                            res = &mut *rx => {
                                match res {
                                    Ok(Err(msg)) => {
                                        return Some((
                                            Ok::<Event, Infallible>(view_error_event(&msg)),
                                            (frames, guard, None, true),
                                        ));
                                    }
                                    _ => {
                                        done_rx = None;
                                        continue;
                                    }
                                }
                            }
                        }
                    }
                    None => match frames.next().await {
                        Some(frame) => {
                            return Some((Ok::<Event, Infallible>(frame_event(&frame)), (frames, guard, None, false)));
                        }
                        None => return None,
                    },
                }
            }
        },
    );
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()).into_response())
}

/// One live-view frame as an SSE `frame` event.
fn frame_event(frame: &bb::BrowserFrame) -> Event {
    let data = json!({
        "bot_id": frame.bot_id,
        "jpeg_base64": frame.jpeg_base64,
        "width": frame.width,
        "height": frame.height,
    })
    .to_string();
    Event::default().event("frame").data(data)
}

/// `POST /api/browser/view/input` `{bot_id, type, …}` — the
/// client→server half of the live view (SSE is one-way).
pub async fn view_input(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let body = Value::Object(body);
    let bot_id = body_bot_id(&body)?;
    let ty = body
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_request("type is required"))?;
    let mgr = bb::manager();
    match ty {
        "input" => {
            // Defense-in-depth (takeover D1): viewer input is only
            // legitimate while a viewer of THIS bot holds control.
            // The sidecar enforces the same rule against its own
            // `controlHeld` map (INPUT_NOT_HELD); this route refuses
            // earlier, from its viewer bookkeeping, so an unheld
            // input never even reaches the sidecar. The desktop's
            // real flow is take → held → input, so nothing
            // legitimate is refused here.
            if !viewer_is_held(&bot_id) {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "INPUT_NOT_HELD: viewer input is refused unless the viewer \
                     is holding control of this bot's browser — take control first",
                ));
            }
            let mut params = body.as_object().cloned().unwrap_or_default();
            params.remove("type");
            params.remove("bot_id");
            mgr.send_input(&bot_id, Value::Object(params))
                .await
                .map_err(upstream)?;
        }
        "take" => {
            mgr.set_control(&bot_id, true, None)
                .await
                .map_err(upstream)?;
            viewer_set_held(&bot_id, true);
        }
        "release" => {
            // Wave 6 hand-back window: a release may carry
            // `help_outcome: "done" | "skipped"`, forwarded to the
            // sidecar, which records it as the bot's
            // last_help_resolution when a help request is pending.
            // Absent = an ordinary release (records nothing). Any
            // other value is a caller bug — refuse it here rather
            // than letting a meaningless outcome reach the record.
            let help_outcome = match body.get("help_outcome") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if s == "done" || s == "skipped" => Some(s.as_str()),
                Some(other) => {
                    return Err(ApiError::bad_request(format!(
                        "help_outcome must be \"done\" or \"skipped\", got {other}"
                    )));
                }
            };
            mgr.set_control(&bot_id, false, help_outcome)
                .await
                .map_err(upstream)?;
            viewer_set_held(&bot_id, false);
            // A release WITH a help outcome is the owner handing
            // the browser back after helping: the model-raised
            // help question (browser_request_help) is answered, so
            // its durable park record clears now instead of
            // lingering until its 900s expiry. An ordinary release
            // (no outcome) changes nothing — the record's TTL
            // stays its timeout, as designed. (An automated
            // challenge wait sharing this slot clears its own
            // record by id when it resolves; clearing here is a
            // no-op for it by then.)
            if help_outcome.is_some() {
                crate::server::park_questions::clear(
                    crate::server::park_questions::KIND_CHALLENGE,
                    &bot_id,
                    "",
                    "challenge_help",
                );
            }
        }
        other => {
            return Err(ApiError::bad_request(format!(
                "unknown view message type '{other}' (expected input, take or release)"
            )));
        }
    }
    Ok(Json(json!({ "ok": true })))
}

/// `POST /api/browser/control` `{bot_id, held}` — programmatic
/// control, parity with the view's take/release.
pub async fn control(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let body = Value::Object(body);
    let bot_id = body_bot_id(&body)?;
    let held = body
        .get("held")
        .and_then(Value::as_bool)
        .ok_or_else(|| ApiError::bad_request("held (boolean) is required"))?;
    bb::manager()
        .set_control(&bot_id, held, None)
        .await
        .map_err(upstream)?;
    Ok(Json(json!({ "ok": true, "bot_id": bot_id, "held": held })))
}

/// `GET /api/browser/status` — pool status, passed through.
pub async fn status(State(_state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let status = bb::manager()
        .call("status", json!({}))
        .await
        .map_err(upstream)?;
    Ok(Json(status))
}

// ---------------------------------------------------------------------------
// Saved logins — passwords go in, never come out.
// ---------------------------------------------------------------------------

/// `GET /api/browser/logins` → `[{host, username}]`.
pub async fn list_logins(State(_state): State<AppState>) -> Json<Value> {
    Json(Value::Array(bb::list_saved_logins()))
}

/// `POST /api/browser/logins` `{host, username, password}`.
pub async fn save_login(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let body = Value::Object(body);
    let field = |name: &str| -> Result<String, ApiError> {
        body.get(name)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| ApiError::bad_request(format!("{name} is required")))
    };
    let host_raw = field("host")?;
    if bb::normalize_host(&host_raw).is_none() {
        return Err(ApiError::bad_request(format!("invalid host: {host_raw:?}")));
    }
    let username = field("username")?;
    let password = field("password")?;
    if username.trim().is_empty() || password.is_empty() {
        return Err(ApiError::bad_request(
            "username and password must not be empty",
        ));
    }
    let (host, username) = bb::save_saved_login(&host_raw, &username, &password)
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({ "ok": true, "host": host, "username": username })))
}

/// `DELETE /api/browser/logins/{host}` — idempotent.
pub async fn delete_login(
    State(_state): State<AppState>,
    Path(host): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let removed = bb::delete_saved_login(&host)
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({
        "ok": true,
        "host": removed.unwrap_or_else(|| host.trim().to_lowercase()),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use tower::ServiceExt;

    const TEST_TOKEN: &str = "browser-routes-test-token";

    /// RAII guard pointing `$BOOM_HOME` at a fresh temp dir (the
    /// logins index + secret-store fallback live under it).
    static HOME_LOCK: Mutex<()> = Mutex::new(());

    struct TempHome {
        _dir: tempfile::TempDir,
        prev: Option<String>,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    fn temp_home() -> TempHome {
        let guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let prev = std::env::var("BOOM_HOME").ok();
        std::env::set_var("BOOM_HOME", dir.path());
        TempHome {
            _dir: dir,
            prev,
            _guard: guard,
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

    fn test_router() -> axum::Router {
        crate::server::router_with_token(
            AppState::with_defaults(),
            TEST_TOKEN.to_string(),
        )
    }

    async fn call(
        router: axum::Router,
        method: &str,
        uri: &str,
        body: &str,
    ) -> (StatusCode, String) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {TEST_TOKEN}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = router.oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).to_string())
    }

    #[tokio::test]
    async fn logins_crud_roundtrip_and_password_never_leaks() {
        let _home = temp_home();
        let router = test_router();
        // Create — host arrives unnormalized on purpose.
        let (status, body) = call(
            router.clone(),
            "POST",
            "/api/browser/logins",
            r#"{"host": "HTTPS://Example.COM:8443/login", "username": "alice", "password": "s3cret-value"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["host"], "example.com");
        assert_eq!(v["username"], "alice");
        assert!(!body.contains("s3cret-value"), "POST response leaked the password");
        // List — host + username only, never the password.
        let (status, body) = call(router.clone(), "GET", "/api/browser/logins", "").await;
        assert_eq!(status, StatusCode::OK);
        let v: Value = serde_json::from_str(&body).unwrap();
        let arr = v.as_array().expect("logins list is an array");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["host"], "example.com");
        assert_eq!(arr[0]["username"], "alice");
        assert!(
            !body.contains("s3cret-value"),
            "GET /api/browser/logins leaked the password: {body}"
        );
        // Missing password → 400.
        let (status, _body) = call(
            router.clone(),
            "POST",
            "/api/browser/logins",
            r#"{"host": "other.com", "username": "bob"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // Delete → listing empties; deleting again stays 200.
        let (status, _body) =
            call(router.clone(), "DELETE", "/api/browser/logins/example.com", "").await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = call(router.clone(), "GET", "/api/browser/logins", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), json!([]));
        let (status, _body) =
            call(router, "DELETE", "/api/browser/logins/example.com", "").await;
        assert_eq!(status, StatusCode::OK);
    }

    /// A view_start failure must surface as an SSE `error` event
    /// before the stream ends — NOT as a bare 200 close, which the
    /// desktop EventSource answers with an endless ~3s reconnect
    /// loop (each retry re-issuing view_start). The failure here is
    /// deterministic: a bot_id over the sidecar's 128-char limit is
    /// refused with INVALID_PARAMS before any Chromium work.
    #[tokio::test]
    async fn view_stream_reports_view_start_failure_as_sse_error_event() {
        let router = test_router();
        let long_bot = "x".repeat(200);
        let req = Request::builder()
            .method("GET")
            .uri(format!("/api/browser/view?bot_id={long_bot}"))
            .header("authorization", format!("Bearer {TEST_TOKEN}"))
            .body(Body::empty())
            .unwrap();
        let res = router.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            to_bytes(res.into_body(), usize::MAX),
        )
        .await
        .expect("the stream must END after a view_start failure, not hang")
        .unwrap();
        let body = String::from_utf8_lossy(&bytes).to_string();
        assert!(
            body.contains("event: error"),
            "failed view_start must emit an SSE error event before closing; body: {body:?}"
        );
        assert!(
            body.contains("\"error\""),
            "the error event must carry an error payload; body: {body:?}"
        );
    }

    /// Takeover D1, defense-in-depth: `type: "input"` must be
    /// refused by the ROUTE (403 INPUT_NOT_HELD) when its viewer
    /// bookkeeping does not show the bot viewer-held — before the
    /// sidecar is ever consulted. Once the bot IS viewer-held, the
    /// gate opens: the request proceeds upstream and fails there
    /// instead (502 — this bot has no page / no live sidecar in the
    /// test env), which proves the refusal above came from the
    /// route's held check and not from downstream.
    #[tokio::test]
    async fn view_input_refused_unless_viewer_holds_control() {
        let bot = "d1-held-bot";
        // No viewer at all → refused by the route.
        let (status, body) = call(
            test_router(),
            "POST",
            "/api/browser/view/input",
            r#"{"bot_id": "d1-held-bot", "type": "input", "kind": "mouse", "action": "down", "x": 1, "y": 2}"#,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
        assert!(body.contains("INPUT_NOT_HELD"), "body: {body}");

        // A viewer that joined but never took control → still refused.
        viewer_join(bot);
        let (status, body) = call(
            test_router(),
            "POST",
            "/api/browser/view/input",
            r#"{"bot_id": "d1-held-bot", "type": "input", "kind": "mouse", "action": "down", "x": 1, "y": 2}"#,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
        assert!(body.contains("INPUT_NOT_HELD"), "body: {body}");

        // Viewer-held → the route's gate opens; the failure now
        // comes from upstream (no page/sidecar), NOT from the gate.
        viewer_set_held(bot, true);
        assert!(viewer_is_held(bot));
        let (status, body) = call(
            test_router(),
            "POST",
            "/api/browser/view/input",
            r#"{"bot_id": "d1-held-bot", "type": "input", "kind": "mouse", "action": "down", "x": 1, "y": 2}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "body: {body}");

        // Another bot's hold does not leak across bots.
        let (status, body) = call(
            test_router(),
            "POST",
            "/api/browser/view/input",
            r#"{"bot_id": "d1-other-bot", "type": "input", "kind": "key", "key": "a", "text": "a"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
        assert!(body.contains("INPUT_NOT_HELD"), "body: {body}");
    }

    /// Wave 6: a release carrying a `help_outcome` other than
    /// "done"/"skipped" is refused 400 by the route BEFORE the
    /// sidecar is consulted — a meaningless outcome must never
    /// reach the bot's last_help_resolution record.
    #[tokio::test]
    async fn view_input_release_rejects_invalid_help_outcome() {
        for body in [
            r#"{"bot_id": "b1", "type": "release", "help_outcome": "maybe"}"#,
            r#"{"bot_id": "b1", "type": "release", "help_outcome": 42}"#,
            r#"{"bot_id": "b1", "type": "release", "help_outcome": ""}"#,
        ] {
            let (status, resp) = call(
                test_router(),
                "POST",
                "/api/browser/view/input",
                body,
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body} resp: {resp}");
            assert!(resp.contains("help_outcome"), "resp: {resp}");
        }
    }

    #[tokio::test]
    async fn view_input_rejects_unknown_types_before_the_sidecar() {
        let (status, body) = call(
            test_router(),
            "POST",
            "/api/browser/view/input",
            r#"{"bot_id": "b1", "type": "bogus"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains("unknown view message type"), "body: {body}");
        // bot_id is required too.
        let (status, _body) = call(
            test_router(),
            "POST",
            "/api/browser/view/input",
            r#"{"type": "take"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}
