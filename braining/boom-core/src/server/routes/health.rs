//! `GET /api/health` and `GET /api/version`.

use axum::{extract::State, Json};
use serde_json::json;

use super::super::{state::AppState, ApiError};

/// `GET /api/health` →
/// `{status, version, model, uptime_sec, tools_count, skills_count,
/// instance_id}`.
/// `model` is `"unconfigured"` when no harness model is set, exactly like Python.
/// `instance_id` is the random per-boot identity the desktop app uses to
/// verify port adoption (see `$BOOM_HOME/.backend_id`).
pub async fn health(State(state): State<AppState>) -> Result<Json<serde_json::Value>, ApiError> {
    let tools_count = state.tools.list_tools().len();
    let skills_count = count_skills(state.skills_dir.as_deref());
    Ok(Json(json!({
        "status": "ok",
        "version": state.version,
        "configured": state.harness.is_configured(),
        "model": state.harness.model_name().unwrap_or_else(|| "unconfigured".to_string()),
        "uptime_sec": state.start.elapsed().as_secs(),
        "tools_count": tools_count,
        "skills_count": skills_count,
        "instance_id": state.instance_id,
    })))
}

/// `GET /api/version` → `{version, data_dir}`.
///
/// `data_dir` is where all user data lives (provider keys, bots, channels:
/// `$BOOM_HOME` or `~/.boom`). Shown in Settings → About so a "my keys are
/// gone after update" report can be diagnosed from one screenshot.
pub async fn version(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(json!({
        "version": state.version,
        "data_dir": super::super::state::boom_home_dir().to_string_lossy(),
    }))
}

/// Count skill directories (each subdir of `skills_dir`), mirroring Python's
/// scan of the repo `skills/` directory.
fn count_skills(dir: Option<&std::path::Path>) -> usize {
    let dir = match dir {
        Some(d) => d,
        None => return 0,
    };
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                .count()
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_hex32(s: &str) -> bool {
        s.len() == 32 && s.chars().all(|c| c.is_ascii_hexdigit())
    }

    #[test]
    fn instance_id_is_unique_per_boot() {
        let a = AppState::with_defaults_at_skills_dir(None);
        let b = AppState::with_defaults_at_skills_dir(None);
        assert!(is_hex32(&a.instance_id), "not 128-bit hex: {}", a.instance_id);
        assert!(is_hex32(&b.instance_id), "not 128-bit hex: {}", b.instance_id);
        assert_ne!(a.instance_id, b.instance_id, "instance_id must differ per boot");
    }

    #[tokio::test]
    async fn health_reports_matching_instance_id() {
        let state = AppState::with_defaults_at_skills_dir(None);
        let Json(body) = health(State(state.clone())).await.unwrap();
        assert_eq!(body.get("status").and_then(|v| v.as_str()), Some("ok"));
        assert_eq!(
            body.get("instance_id").and_then(|v| v.as_str()),
            Some(state.instance_id.as_str()),
            "health instance_id must match the in-memory per-boot id"
        );
    }
}
