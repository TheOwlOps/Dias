//! Real subscription-plan usage — the numbers a Plus/Pro/Max plan
//! actually has left, NOT a local token estimate.
//!
//! Each subscription provider reports quota its own way:
//!
//! - **Codex (ChatGPT plan)**: every `/codex/responses` reply carries
//!   `x-codex-primary-*` (5-hour window) and `x-codex-secondary-*`
//!   (7-day window) headers — used-percent, window minutes, and
//!   seconds until reset. Captured here on each response.
//! - **Claude (Pro/Max plan)**: replies carry the unified rate-limit
//!   headers `anthropic-ratelimit-unified-5h-utilization` / `-7d-…`
//!   (fractions 0..1) plus reset timestamps, and per-model 7-day
//!   utilization for Opus/Sonnet.
//! - **Gemini OAuth / Antigravity**: Cloud Code exposes
//!   `POST v1internal:retrieveUserQuota` → per-model buckets with a
//!   `remainingFraction` and `resetTime`. Fetched on demand.
//!
//! Snapshots persist at `$BOOM_HOME/plan_usage.json` (0600) so the
//! Usage screen survives restarts. An API-key provider has no plan
//! quota — it simply never appears here (the token/cost ledger covers
//! it). Nothing is estimated or faked: no headers seen → no entry.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::ProviderError;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanWindow {
    /// Stable key: "session_5h" | "week_7d" | "week_opus" | "week_sonnet"
    pub key: String,
    /// Percent of the window already used (0..100).
    pub used_percent: f64,
    /// Unix seconds when the window resets, when the provider says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<i64>,
    /// Window length in minutes, when known (300 = 5h, 10080 = 7d).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_minutes: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelQuota {
    pub model: String,
    /// Percent still remaining (0..100) — the quota API's native unit.
    pub remaining_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanSnapshot {
    pub provider_id: String,
    /// "headers" (captured from a real reply) or "quota-api" (fetched).
    pub source: String,
    /// Unix seconds of the last capture/fetch.
    pub updated_at: i64,
    #[serde(default)]
    pub windows: Vec<PlanWindow>,
    #[serde(default)]
    pub models: Vec<ModelQuota>,
}

fn store_path() -> PathBuf {
    crate::server::state::boom_home_dir().join("plan_usage.json")
}

fn now_unix() -> i64 {
    chrono::Utc::now().timestamp()
}

fn load_store() -> HashMap<String, PlanSnapshot> {
    let raw = match std::fs::read_to_string(store_path()) {
        Ok(r) => r,
        Err(_) => return HashMap::new(),
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

fn save_store(map: &HashMap<String, PlanSnapshot>) {
    let path = store_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(raw) = serde_json::to_string_pretty(map) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, raw).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
            }
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

/// Persist a fresh snapshot for a provider (best-effort; never fails
/// the LLM call that produced it).
pub fn record(snapshot: PlanSnapshot) {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let _guard = LOCK.get_or_init(|| Mutex::new(())).lock();
    if _guard.is_err() {
        return;
    }
    let mut map = load_store();
    map.insert(snapshot.provider_id.clone(), snapshot);
    save_store(&map);
}

/// All stored snapshots (header-captured providers).
pub fn snapshots() -> Vec<PlanSnapshot> {
    let mut out: Vec<PlanSnapshot> = load_store().into_values().collect();
    out.sort_by(|a, b| a.provider_id.cmp(&b.provider_id));
    out
}

// ---------------------------------------------------------------------------
// Quota signals → call decisions
//
// The snapshots above used to be display-only. These helpers let the
// proxy/combo layers ask "is this provider/model already known to be
// exhausted?" BEFORE burning a call: a window at ≥98% used, or a
// per-model bucket at ≤2% remaining, blocks until its reset. Nothing
// here probes the provider — it only reads signals real replies and
// the on-demand quota fetch already produced.
// ---------------------------------------------------------------------------

/// A provider/model is known-exhausted until `resets_at` (unix secs,
/// when the provider named one).
#[derive(Debug, Clone, PartialEq)]
pub struct QuotaBlock {
    pub resets_at: Option<i64>,
    pub detail: String,
}

/// The freshest known snapshot for one provider: the persisted store
/// (header-captured providers) first, then the in-memory Cloud Code
/// quota cache.
pub fn snapshot_for(provider_id: &str) -> Option<PlanSnapshot> {
    if let Some(snap) = load_store().remove(provider_id) {
        return Some(snap);
    }
    if let Ok(map) = quota_cache().lock() {
        if let Some((_, snap)) = map.get(provider_id) {
            return Some(snap.clone());
        }
    }
    None
}

fn model_matches(bucket: &str, model: &str) -> bool {
    let b = bucket.to_lowercase();
    let m = model.to_lowercase();
    !m.is_empty() && (b == m || b.starts_with(&m) || m.starts_with(&b))
}

fn parse_reset_str(s: &str) -> Option<i64> {
    if let Ok(v) = s.trim().parse::<i64>() {
        return Some(v);
    }
    chrono::DateTime::parse_from_rfc3339(s.trim())
        .ok()
        .map(|dt| dt.timestamp())
}

/// Pure decision: does this snapshot say `model` is exhausted at
/// `now`? A window blocks at ≥98% used — with a future reset it blocks
/// until then; with NO reset time it only blocks while the snapshot
/// is fresh (<1h), so a stale header capture can't wedge a provider
/// forever. A matching model bucket blocks at ≤2% remaining.
pub fn evaluate_quota_block(snap: &PlanSnapshot, model: &str, now: i64) -> Option<QuotaBlock> {
    for w in &snap.windows {
        if w.used_percent < 98.0 {
            continue;
        }
        match w.resets_at {
            Some(reset) if reset > now => {
                return Some(QuotaBlock {
                    resets_at: Some(reset),
                    detail: format!(
                        "plan window '{}' at {:.0}% used, resets at {reset}",
                        w.key, w.used_percent
                    ),
                });
            }
            Some(_) => {} // reset already passed — window has rolled over
            None => {
                if now - snap.updated_at < 3600 {
                    return Some(QuotaBlock {
                        resets_at: None,
                        detail: format!(
                            "plan window '{}' at {:.0}% used (fresh snapshot, no reset time given)",
                            w.key, w.used_percent
                        ),
                    });
                }
            }
        }
    }
    for mq in &snap.models {
        if mq.remaining_percent <= 2.0 && model_matches(&mq.model, model) {
            let reset = mq.resets_at.as_deref().and_then(parse_reset_str);
            if let Some(r) = reset {
                if r <= now {
                    continue; // bucket already reset
                }
            }
            return Some(QuotaBlock {
                resets_at: reset,
                detail: format!(
                    "model '{}' quota at {:.0}% remaining",
                    mq.model, mq.remaining_percent
                ),
            });
        }
    }
    None
}

/// Live convenience wrapper over [`snapshot_for`] +
/// [`evaluate_quota_block`] at the current time.
pub fn quota_block(provider_id: &str, model: &str) -> Option<QuotaBlock> {
    let snap = snapshot_for(provider_id)?;
    evaluate_quota_block(&snap, model, now_unix())
}

// ---------------------------------------------------------------------------
// Header parsers (pure — unit-tested in plan_usage_tests.rs)
// ---------------------------------------------------------------------------

fn header_f64(headers: &HeaderMap, name: &str) -> Option<f64> {
    headers
        .get(name)?
        .to_str()
        .ok()?
        .trim()
        .parse::<f64>()
        .ok()
}

fn header_i64(headers: &HeaderMap, name: &str) -> Option<i64> {
    headers
        .get(name)?
        .to_str()
        .ok()?
        .trim()
        .parse::<i64>()
        .ok()
}

/// Codex plan windows from a Codex backend response's headers.
pub fn codex_windows(headers: &HeaderMap, now: i64) -> Vec<PlanWindow> {
    let mut out = Vec::new();
    for (prefix, key) in [
        ("primary", "session_5h"),
        ("secondary", "week_7d"),
    ] {
        if let Some(used) = header_f64(headers, &format!("x-codex-{prefix}-used-percent")) {
            out.push(PlanWindow {
                key: key.to_string(),
                used_percent: used.clamp(0.0, 100.0),
                resets_at: header_i64(headers, &format!("x-codex-{prefix}-reset-after-seconds"))
                    .map(|secs| now + secs),
                window_minutes: header_i64(
                    headers,
                    &format!("x-codex-{prefix}-window-minutes"),
                ),
            });
        }
    }
    out
}

/// Claude unified-plan windows from an Anthropic response's headers.
/// Utilizations arrive as fractions (0..1) → stored as percents.
pub fn claude_windows(headers: &HeaderMap) -> Vec<PlanWindow> {
    fn reset_ts(headers: &HeaderMap, name: &str) -> Option<i64> {
        let raw = headers.get(name)?.to_str().ok()?.trim().to_string();
        if let Ok(v) = raw.parse::<i64>() {
            return Some(v);
        }
        chrono::DateTime::parse_from_rfc3339(&raw)
            .ok()
            .map(|dt| dt.timestamp())
    }
    let mut out = Vec::new();
    for (suffix, key, minutes) in [
        ("5h", "session_5h", 300),
        ("7d", "week_7d", 10080),
    ] {
        if let Some(frac) =
            header_f64(headers, &format!("anthropic-ratelimit-unified-{suffix}-utilization"))
        {
            out.push(PlanWindow {
                key: key.to_string(),
                used_percent: (frac * 100.0).clamp(0.0, 100.0),
                resets_at: reset_ts(
                    headers,
                    &format!("anthropic-ratelimit-unified-{suffix}-reset"),
                ),
                window_minutes: Some(minutes),
            });
        }
    }
    for (suffix, key) in [("7d-opus", "week_opus"), ("7d-sonnet", "week_sonnet")] {
        if let Some(frac) =
            header_f64(headers, &format!("anthropic-ratelimit-unified-{suffix}-utilization"))
        {
            out.push(PlanWindow {
                key: key.to_string(),
                used_percent: (frac * 100.0).clamp(0.0, 100.0),
                resets_at: None,
                window_minutes: Some(10080),
            });
        }
    }
    out
}

/// Capture hooks called by the OAuth clients on every real response.
pub fn record_codex(headers: &HeaderMap) {
    let windows = codex_windows(headers, now_unix());
    if windows.is_empty() {
        return;
    }
    record(PlanSnapshot {
        provider_id: "codex-oauth".to_string(),
        source: "headers".to_string(),
        updated_at: now_unix(),
        windows,
        models: Vec::new(),
    });
}

pub fn record_claude(headers: &HeaderMap) {
    let windows = claude_windows(headers);
    if windows.is_empty() {
        return;
    }
    record(PlanSnapshot {
        provider_id: "claude-oauth".to_string(),
        source: "headers".to_string(),
        updated_at: now_unix(),
        windows,
        models: Vec::new(),
    });
}

// ---------------------------------------------------------------------------
// Cloud Code quota (Gemini OAuth + Antigravity) — fetched on demand
// ---------------------------------------------------------------------------

/// Cloud Code `retrieveUserQuota` buckets → per-model remaining quota.
pub fn parse_quota_buckets(v: &Value) -> Vec<ModelQuota> {
    let buckets = v
        .get("buckets")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for b in buckets {
        let model = match b.get("modelId").and_then(Value::as_str) {
            Some(m) if !m.is_empty() => m.to_string(),
            _ => continue,
        };
        let frac = b
            .get("remainingFraction")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        out.push(ModelQuota {
            model,
            remaining_percent: (frac * 100.0).clamp(0.0, 100.0),
            resets_at: b
                .get("resetTime")
                .and_then(Value::as_str)
                .map(str::to_string),
        });
    }
    out
}

fn quota_cache() -> &'static Mutex<HashMap<String, (Instant, PlanSnapshot)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, PlanSnapshot)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

const QUOTA_TTL: Duration = Duration::from_secs(120);

/// Fetch the live quota for a Cloud Code provider ("gemini-oauth" or
/// "antigravity"). Cached for 2 minutes. Errors when not connected.
pub async fn fetch_cloud_quota(provider_id: &str) -> Result<PlanSnapshot, ProviderError> {
    if let Ok(map) = quota_cache().lock() {
        if let Some((at, snap)) = map.get(provider_id) {
            if at.elapsed() < QUOTA_TTL {
                return Ok(snap.clone());
            }
        }
    }
    let (host, token, project) = match provider_id {
        "gemini-oauth" => (
            "https://cloudcode-pa.googleapis.com",
            super::oauth::access_token(&super::gemini_oauth::GEMINI_OAUTH_CONFIG).await?,
            String::new(),
        ),
        "antigravity" => {
            let (token, project) = super::antigravity::valid_access().await?;
            ("https://daily-cloudcode-pa.googleapis.com", token, project)
        }
        _ => {
            return Err(ProviderError::UnknownProvider(format!(
                "no quota API for '{provider_id}'"
            )))
        }
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(ProviderError::from_reqwest)?;
    let res = client
        .post(format!("{host}/v1internal:retrieveUserQuota"))
        .bearer_auth(token)
        .header(
            "User-Agent",
            if provider_id == "antigravity" {
                "antigravity"
            } else {
                "gemini-cli"
            },
        )
        .json(&serde_json::json!({ "project": project }))
        .send()
        .await
        .map_err(ProviderError::from_reqwest)?;
    if !res.status().is_success() {
        let status = res.status().as_u16();
        let body = res.text().await.unwrap_or_default();
        return Err(ProviderError::Api {
            retry_after: None,
            status,
            message: format!("quota fetch failed: {}", body.chars().take(200).collect::<String>()),
        });
    }
    let v: Value = res
        .json()
        .await
        .map_err(|e| ProviderError::Parse(format!("bad quota response: {e}")))?;
    let snap = PlanSnapshot {
        provider_id: provider_id.to_string(),
        source: "quota-api".to_string(),
        updated_at: now_unix(),
        windows: Vec::new(),
        models: parse_quota_buckets(&v),
    };
    if let Ok(mut map) = quota_cache().lock() {
        map.insert(provider_id.to_string(), (Instant::now(), snap.clone()));
    }
    Ok(snap)
}
