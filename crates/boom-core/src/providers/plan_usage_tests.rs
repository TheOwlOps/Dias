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
