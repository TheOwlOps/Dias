//! Plan-usage parser tests — header names/values mirror what the
//! Codex backend and Anthropic's unified rate limiter actually send.

use super::plan_usage::*;
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::json;

fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
    let mut h = HeaderMap::new();
    for (k, v) in pairs {
        h.insert(
            reqwest::header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
            HeaderValue::from_str(v).unwrap(),
        );
    }
    h
}

#[test]
fn codex_windows_from_headers() {
    let h = headers(&[
        ("x-codex-primary-used-percent", "42.5"),
        ("x-codex-primary-reset-after-seconds", "3600"),
        ("x-codex-primary-window-minutes", "300"),
        ("x-codex-secondary-used-percent", "7"),
        ("x-codex-secondary-reset-after-seconds", "86400"),
        ("x-codex-secondary-window-minutes", "10080"),
    ]);
    let w = codex_windows(&h, 1_000_000);
    assert_eq!(w.len(), 2);
    assert_eq!(w[0].key, "session_5h");
    assert_eq!(w[0].used_percent, 42.5);
    assert_eq!(w[0].resets_at, Some(1_003_600));
    assert_eq!(w[1].key, "week_7d");
    assert_eq!(w[1].used_percent, 7.0);
}

#[test]
fn codex_no_headers_no_windows() {
    assert!(codex_windows(&HeaderMap::new(), 0).is_empty());
}

#[test]
fn claude_unified_fractions_become_percents() {
    let h = headers(&[
        ("anthropic-ratelimit-unified-5h-utilization", "0.31"),
        ("anthropic-ratelimit-unified-5h-reset", "1760000000"),
        ("anthropic-ratelimit-unified-7d-utilization", "0.12"),
        ("anthropic-ratelimit-unified-7d-opus-utilization", "0.55"),
    ]);
    let w = claude_windows(&h);
    assert_eq!(w.len(), 3);
    assert_eq!(w[0].key, "session_5h");
    assert!((w[0].used_percent - 31.0).abs() < 0.01);
    assert_eq!(w[0].resets_at, Some(1_760_000_000));
    assert_eq!(w[2].key, "week_opus");
    assert!((w[2].used_percent - 55.0).abs() < 0.01);
}

#[test]
fn quota_buckets_parse_remaining_fraction() {
    let v = json!({
        "buckets": [
            { "modelId": "gemini-3.8-flash", "remainingFraction": 0.83, "resetTime": "2026-10-21T00:00:00Z" },
            { "modelId": "gemini-3.1-pro", "remainingFraction": 0.5 },
            { "remainingFraction": 0.1 }
        ]
    });
    let q = parse_quota_buckets(&v);
    assert_eq!(q.len(), 2);
    assert!((q[0].remaining_percent - 83.0).abs() < 0.01);
    assert_eq!(q[0].resets_at.as_deref(), Some("2026-10-21T00:00:00Z"));
}

fn snap(windows: Vec<PlanWindow>, models: Vec<ModelQuota>, updated_at: i64) -> PlanSnapshot {
    PlanSnapshot {
        provider_id: "antigravity".to_string(),
        source: "headers".to_string(),
        updated_at,
        windows,
        models,
    }
}

#[test]
fn quota_block_window_at_limit_with_future_reset() {
    let s = snap(
        vec![PlanWindow {
            key: "session_5h".to_string(),
            used_percent: 99.5,
            resets_at: Some(2_000),
            window_minutes: Some(300),
        }],
        vec![],
        1_000,
    );
    let b = evaluate_quota_block(&s, "any-model", 1_500).expect("blocked");
    assert_eq!(b.resets_at, Some(2_000));
}

#[test]
fn quota_block_window_below_limit_or_reset_passed() {
    let s = snap(
        vec![PlanWindow {
            key: "session_5h".to_string(),
            used_percent: 97.9,
            resets_at: Some(2_000),
            window_minutes: Some(300),
        }],
        vec![],
        1_000,
    );
    assert!(evaluate_quota_block(&s, "m", 1_500).is_none());
    let s2 = snap(
        vec![PlanWindow {
            key: "session_5h".to_string(),
            used_percent: 100.0,
            resets_at: Some(1_200),
            window_minutes: Some(300),
        }],
        vec![],
        1_000,
    );
    assert!(evaluate_quota_block(&s2, "m", 1_500).is_none(), "reset passed → window rolled over");
}

#[test]
fn quota_block_no_reset_only_when_fresh() {
    let s = snap(
        vec![PlanWindow {
            key: "week_7d".to_string(),
            used_percent: 100.0,
            resets_at: None,
            window_minutes: Some(10080),
        }],
        vec![],
        1_000,
    );
    assert!(evaluate_quota_block(&s, "m", 1_000 + 1800).is_some(), "fresh snapshot blocks");
    assert!(evaluate_quota_block(&s, "m", 1_000 + 7200).is_none(), "stale snapshot must not wedge the provider");
}

#[test]
fn quota_block_model_bucket_prefix_match() {
    let s = snap(
        vec![],
        vec![ModelQuota {
            model: "gemini-3.8-flash".to_string(),
            remaining_percent: 1.0,
            resets_at: Some("2999-01-01T00:00:00Z".to_string()),
        }],
        1_000,
    );
    // Configured name carries a tier suffix the bucket id lacks.
    let b = evaluate_quota_block(&s, "gemini-3.8-flash-tiered", 1_500).expect("blocked");
    assert!(b.resets_at.is_some());
    assert!(evaluate_quota_block(&s, "claude-opus-4", 1_500).is_none(), "other model unaffected");
    let s2 = snap(
        vec![],
        vec![ModelQuota {
            model: "gemini-3.8-flash".to_string(),
            remaining_percent: 25.0,
            resets_at: None,
        }],
        1_000,
    );
    assert!(evaluate_quota_block(&s2, "gemini-3.8-flash-tiered", 1_500).is_none());
}
