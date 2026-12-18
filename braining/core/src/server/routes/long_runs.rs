//! Work-until-done routes (P2):
//!
//! - `POST /api/bots/{id}/long-runs` — start a long-budget run
//!   for one user-assigned task. Body: `{task, budget_mins?,
//!   session_id?}`; the budget clamps to the supported 60–120
//!   minute band (default 90). The session defaults to the bot's
//!   DM session, where its PlanCard and history live.
//! - `GET /api/bots/{id}/long-runs` — the bot's runs, newest
//!   first, with their end-of-run reports.
//! - `POST /api/long-runs/{id}/stop` — stop a running run through
//!   the existing turn-cancellation path.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{sse::Event, IntoResponse, Response, Sse},
    Json,
};
use serde_json::{json, Value};

use super::super::{
    long_runs as lr,
    state::AppState,
    ApiError,
};

/// `POST /api/bots/{id}/long-runs`
pub async fn start_bot_long_run(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let Some(bot) = state.storage.get_bot(&bot_id) else {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    };
    let task = body
        .get("task")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| ApiError::bad_request("task is required"))?;
    let budget_mins = body
        .get("budget_mins")
        .and_then(Value::as_u64)
        .map(|m| lr::clamp_budget_mins(m.min(u32::MAX as u64) as u32))
        .unwrap_or(lr::DEFAULT_BUDGET_MINS);
    let session_id = body
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("botmsg_{bot_id}"));
    // One long run per bot (the per-bot turn lock would refuse a
    // second anyway — refuse HERE, with a sentence, instead of
    // journaling an instant failure).
    if let Some(running) = lr::load_store().running_for_bot(&bot_id) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!(
                "bot already has a work-until-done run in progress ({})",
                running.id
            ),
        ));
    }
    if state
        .turn
        .is_running(&crate::server::state::bot_turn_key(&bot_id))
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "bot already has a turn running — wait for it to finish first",
        ));
    }
    if !state.harness.is_configured() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "no LLM provider is configured",
        ));
    }
    let run = lr::start_long_run(&state, &bot, task, budget_mins, &session_id);
    Ok(Json(json!({ "ok": true, "run": run })))
}

/// `GET /api/bots/{id}/long-runs`
pub async fn list_bot_long_runs(
    State(state): State<AppState>,
    Path(bot_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if state.storage.get_bot(&bot_id).is_none() {
        return Err(ApiError::not_found(format!("bot not found: '{bot_id}'")));
    }
    let runs = lr::list_runs_for_bot(&bot_id);
    Ok(Json(json!({ "ok": true, "runs": runs, "count": runs.len() })))
}

/// `POST /api/long-runs/{id}/stop` — 404 when the run is unknown
/// or already finished.
pub async fn stop_long_run(
    State(_state): State<AppState>,
    Path(run_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    if lr::stop_run(&run_id) {
        Ok(Json(json!({ "ok": true, "stopped": true })))
    } else {
        Err(ApiError::not_found(format!(
            "long run not found or not running: '{run_id}'"
        )))
    }
}

/// `POST /api/long-runs/{id}/resume` — manually resume a stopped/interrupted
/// long run from its last saved plan and remaining (or topped-up) budget.
pub async fn resume_long_run(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    body: Option<Json<Value>>,
) -> Result<Json<Value>, ApiError> {
    if !state.harness.is_configured() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "no LLM provider is configured",
        ));
    }
    let extra_mins = body
        .as_ref()
        .and_then(|b| b.get("extra_mins"))
        .and_then(Value::as_u64)
        .map(|m| m.min(120) as u32);
    match lr::resume_run_manual(&state, &run_id, extra_mins) {
        Ok(run) => Ok(Json(json!({ "ok": true, "run": run }))),
        Err(msg) if msg.contains("not found") => Err(ApiError::not_found(msg)),
        Err(msg) => Err(ApiError::new(StatusCode::CONFLICT, msg)),
    }
}

/// `GET /api/desktop/status` — current kill-switch state & permission toggles.
pub async fn desktop_status() -> Json<Value> {
    let home = crate::server::state::dias_home_dir();
    Json(json!({
        "ok": true,
        "paused": crate::tools::desktop::is_desktop_paused(),
        "permissions": crate::tools::desktop::load_desktop_permissions_at(&home),
    }))
}

/// `POST /api/desktop/kill-switch` — pause or resume OS desktop control immediately.
pub async fn desktop_set_kill_switch(Json(body): Json<Value>) -> Json<Value> {
    let paused = body
        .get("paused")
        .and_then(Value::as_bool)
        .unwrap_or(!crate::tools::desktop::is_desktop_paused());
    crate::tools::desktop::set_desktop_paused(paused);
    Json(json!({ "ok": true, "paused": paused }))
}

/// `PUT /api/desktop/permissions` — update `$DIAS_HOME/desktop-permissions.json`.
pub async fn desktop_update_permissions(
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let home = crate::server::state::dias_home_dir();
    let patch = body.get("permissions").unwrap_or(&body);
    let saved = crate::tools::desktop::save_desktop_permissions_at(&home, patch)
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "ok": true, "permissions": saved })))
}

/// `POST /api/desktop/screenshot` — on-demand live desktop preview PNG (base64).
pub async fn desktop_capture_preview() -> Result<Json<Value>, ApiError> {
    let preview = crate::tools::desktop::capture_owner_preview_base64()
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "ok": true, "preview": preview })))
}

/// `GET /api/desktop/stream` — Skydive live screen stream (SSE).
/// Frames arrive as they change (native capture loop, hash-deduped);
/// each event carries seq/ts/dimensions + base64 PNG. This replaces
/// screenshot polling: the owner and the bot watch the same stream.
pub async fn desktop_stream() -> Response {
    use base64::Engine as _;
    let rx = crate::tools::desktop::subscribe_desktop_stream();
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(frame) => {
                    let event = Event::default().event("frame").data(
                        json!({
                            "seq": frame.seq,
                            "ts_ms": frame.ts_ms,
                            "width": frame.width,
                            "height": frame.height,
                            "mime": "image/jpeg",
                            "image_base64": base64::engine::general_purpose::STANDARD
                                .encode(frame.png.as_slice()),
                        })
                        .to_string(),
                    );
                    return Some((Ok::<Event, axum::Error>(event), rx));
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    Sse::new(stream).into_response()
}

/// `GET /api/desktop/elements` — latest accessibility element
/// snapshot (element_id/name/bounds/center) for the Skydive overlay.
pub async fn desktop_elements() -> Json<Value> {
    Json(json!({
        "ok": true,
        "snapshot": crate::tools::desktop::desktop_elements_json(),
    }))
}

/// `POST /api/desktop/skydive/start` — open a Skydive session;
/// the core policy gate (teach read-only, rate limit, audit) applies
/// to every desktop action until stop.
pub async fn skydive_start(Json(body): Json<Value>) -> Json<Value> {
    let bot_id = body.get("bot_id").and_then(Value::as_str).unwrap_or("");
    let teach = body.get("teach").and_then(Value::as_bool).unwrap_or(false);
    #[cfg(windows)]
    if !teach && !bot_id.is_empty() {
        tokio::spawn(crate::tools::desktop::win::warm_apps());
    }
    Json(json!({
        "ok": true,
        "session": crate::tools::desktop::skydive_start(bot_id, teach, body["badge"].as_str(), body["animate"] == true),
    }))
}

/// `POST /api/desktop/skydive/stop` — close the Skydive session.
pub async fn skydive_stop() -> Json<Value> {
    Json(json!({
        "ok": true,
        "session": crate::tools::desktop::skydive_stop(),
    }))
}

/// `POST /api/desktop/skydive/teach` — toggle teach (read-only) mode.
pub async fn skydive_teach(Json(body): Json<Value>) -> Json<Value> {
    let teach = body.get("teach").and_then(Value::as_bool).unwrap_or(false);
    Json(json!({
        "ok": true,
        "session": crate::tools::desktop::skydive_set_teach(teach),
    }))
}

/// `GET /api/desktop/skydive/status` — session + action/blocked counts.
pub async fn skydive_status() -> Json<Value> {
    Json(json!({
        "ok": true,
        "session": crate::tools::desktop::skydive_status_json(),
    }))
}

/// `GET /api/cua/status` — probe Cua sandbox server reachability & public config.
pub async fn cua_status() -> Json<Value> {
    let home = crate::server::state::dias_home_dir();
    let cfg = crate::tools::cua::load_cua_config_at(&home);
    let mut info = crate::tools::cua::probe_cua_status(&cfg).await;
    if let Some(obj) = info.as_object_mut() {
        obj.insert("ok".to_string(), json!(true));
    }
    Json(info)
}

/// `PUT /api/cua/config` — update `$DIAS_HOME/cua.json` (endpoint, docker_image, container_name, api_key).
pub async fn cua_update_config(Json(body): Json<Value>) -> Result<Json<Value>, ApiError> {
    let home = crate::server::state::dias_home_dir();
    let saved = crate::tools::cua::save_cua_config_at(&home, &body)
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({
        "ok": true,
        "config": crate::tools::cua::cua_config_public_view(&saved),
    })))
}

/// `POST /api/cua/sandbox/start` — launch isolated Cua Docker VM sandbox (`trycua/cua-xfce:latest`).
pub async fn cua_start_sandbox(body: Option<Json<Value>>) -> Result<Json<Value>, ApiError> {
    let home = crate::server::state::dias_home_dir();
    let cfg = crate::tools::cua::load_cua_config_at(&home);
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));
    let image = b
        .get("docker_image")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&cfg.docker_image);
    let port = b.get("port").and_then(Value::as_u64).unwrap_or(3211).clamp(1024, 65535) as u16;
    let vnc_port = b.get("vnc_port").and_then(Value::as_u64).unwrap_or(6901).clamp(1024, 65535) as u16;
    let (res, token) = crate::tools::cua::start_cua_docker_sandbox("default", image, port, vnc_port)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    let _ = crate::tools::cua::save_cua_config_at(
        &home,
        &json!({
            "endpoint": format!("http://127.0.0.1:{port}"),
            "docker_image": image,
            "container_name": "dias-cua-default",
            "api_key": token,
            "vnc_url": res.get("vnc_url").cloned().unwrap_or(Value::Null),
        }),
    );
    Ok(Json(json!({ "ok": true, "sandbox": res })))
}

/// `POST /api/cua/sandbox/stop` — stop & remove the local Cua Docker VM sandbox.
pub async fn cua_stop_sandbox() -> Result<Json<Value>, ApiError> {
    let home = crate::server::state::dias_home_dir();
    let res = crate::tools::cua::stop_cua_docker_sandbox("default")
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    let _ = crate::tools::cua::save_cua_config_at(&home, &json!({ "vnc_url": null }));
    Ok(Json(json!({ "ok": true, "sandbox": res })))
}
