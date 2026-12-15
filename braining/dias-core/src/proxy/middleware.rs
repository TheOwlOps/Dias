//! Proxy middleware primitives: retry classification and per-provider
//! rate limiting.
//!
//! These are pure, unit-testable pieces; the orchestration (sleeping,
//! calling the inner client) lives in [`super::ProxyClient`] so the
//! middleware itself never touches the network or the clock beyond
//! [`std::time::Instant`].

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use crate::providers::ProviderError;

// ---------------------------------------------------------------------------
// Retry classification
// ---------------------------------------------------------------------------

/// True when a failed call is worth retrying: transport-level failures,
/// timeouts, HTTP 429 (rate limited) and 5xx (server-side). Client errors
/// (400/401/403/404/...) and configuration problems are returned
/// immediately — retrying them can only burn quota.
pub fn is_retryable(err: &ProviderError) -> bool {
    match err {
        ProviderError::Http(_) => true,
        ProviderError::Timeout => true,
        ProviderError::StreamError(_) => true,
        ProviderError::Api { status, .. } => *status == 429 || *status >= 500,
        ProviderError::Parse(_)
        | ProviderError::MissingKey(_)
        | ProviderError::UnknownProvider(_) => false,
    }
}

// ---------------------------------------------------------------------------
// Retry delay: exponential backoff + jitter, floored by Retry-After
// ---------------------------------------------------------------------------

/// Hard cap on any single retry delay. A provider asking for a longer
/// wait is effectively saying "not this turn" — the per-call retry
/// budget in the proxy makes the final stop decision.
pub const RETRY_DELAY_CAP: Duration = Duration::from_secs(120);

/// Delay before the retry that follows failed attempt `attempt`
/// (1-based). The exponential part (`base * 2^(attempt-1)`) is scaled
/// by `jitter_factor` (clamped to [0.75, 1.25]) so parallel callers
/// that hit the same 429 don't retry in lockstep. The provider's own
/// `Retry-After`, when present, is a hard floor: we never knock again
/// sooner than the provider asked. The result is capped at
/// [`RETRY_DELAY_CAP`].
pub fn compute_retry_delay(
    base_backoff_ms: u64,
    attempt: u32,
    retry_after: Option<Duration>,
    jitter_factor: f64,
) -> Duration {
    let exp = base_backoff_ms.saturating_mul(1u64 << attempt.saturating_sub(1).min(10));
    let jittered = (exp as f64 * jitter_factor.clamp(0.75, 1.25)) as u64;
    let floor = retry_after.unwrap_or(Duration::ZERO);
    Duration::from_millis(jittered)
        .max(floor)
        .min(RETRY_DELAY_CAP)
}

// ---------------------------------------------------------------------------
// Rate limiting
// ---------------------------------------------------------------------------

/// Per-provider last-call clocks. `ProxyClient` holds this behind the
/// shared-state mutex; [`rate_wait`] computes how long the caller must wait
/// to respect the configured minimum interval.
#[derive(Debug, Default)]
pub struct ProxyRateState {
    last_call: HashMap<String, Instant>,
}

impl ProxyRateState {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Compute the sleep duration needed before the next call to `provider_id`,
/// given a minimum `interval` between calls. Updates the clock to the
/// scheduled (not actual) call time so bursts are spread evenly.
///
/// Returns `None` when the call may proceed immediately.
pub fn rate_wait(
    state: &mut ProxyRateState,
    provider_id: &str,
    interval: Duration,
) -> Option<Duration> {
    if interval.is_zero() {
        return None;
    }
    let now = Instant::now();
    match state.last_call.get(provider_id) {
        Some(&last) => {
            let next_allowed = last + interval;
            if now >= next_allowed {
                state.last_call.insert(provider_id.to_string(), now);
                None
            } else {
                // Reserve the slot: the next call after this one waits
                // from the *scheduled* time, keeping the cadence steady.
                state
                    .last_call
                    .insert(provider_id.to_string(), next_allowed);
                Some(next_allowed - now)
            }
        }
        None => {
            state.last_call.insert(provider_id.to_string(), now);
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// Truncate to `max_chars` characters on char boundaries.
pub fn trunc_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retryable_classification() {
        assert!(is_retryable(&ProviderError::Timeout));
        assert!(is_retryable(&ProviderError::StreamError("x".into())));
        assert!(is_retryable(&ProviderError::Api {
            retry_after: None,
            status: 429,
            message: "slow down".into()
        }));
        assert!(is_retryable(&ProviderError::Api {
            retry_after: None,
            status: 500,
            message: "oops".into()
        }));
        assert!(is_retryable(&ProviderError::Api {
            retry_after: None,
            status: 503,
            message: "oops".into()
        }));
        assert!(!is_retryable(&ProviderError::Api {
            retry_after: None,
            status: 400,
            message: "bad".into()
        }));
        assert!(!is_retryable(&ProviderError::Api {
            retry_after: None,
            status: 401,
            message: "bad key".into()
        }));
        assert!(!is_retryable(&ProviderError::Api {
            retry_after: None,
            status: 404,
            message: "nope".into()
        }));
        assert!(!is_retryable(&ProviderError::MissingKey("x".into())));
        assert!(!is_retryable(&ProviderError::UnknownProvider("x".into())));
        assert!(!is_retryable(&ProviderError::Parse("x".into())));
    }

    #[test]
    fn retry_delay_grows_exponentially_without_guidance() {
        // No Retry-After, neutral jitter: 0.5s → 1s → 2s.
        assert_eq!(
            compute_retry_delay(500, 1, None, 1.0),
            Duration::from_millis(500)
        );
        assert_eq!(
            compute_retry_delay(500, 2, None, 1.0),
            Duration::from_millis(1000)
        );
        assert_eq!(
            compute_retry_delay(500, 3, None, 1.0),
            Duration::from_millis(2000)
        );
    }

    #[test]
    fn retry_delay_honours_retry_after_as_floor() {
        // Provider said "wait 90s": the 0.5s backoff must not win.
        assert_eq!(
            compute_retry_delay(500, 1, Some(Duration::from_secs(90)), 1.0),
            Duration::from_secs(90)
        );
        // Jitter never shrinks below the floor either.
        assert_eq!(
            compute_retry_delay(500, 1, Some(Duration::from_secs(90)), 0.75),
            Duration::from_secs(90)
        );
        // A short Retry-After under the backoff keeps the backoff.
        assert_eq!(
            compute_retry_delay(500, 3, Some(Duration::from_millis(100)), 1.0),
            Duration::from_millis(2000)
        );
    }

    #[test]
    fn retry_delay_is_capped() {
        assert_eq!(
            compute_retry_delay(500, 1, Some(Duration::from_secs(600)), 1.0),
            RETRY_DELAY_CAP
        );
    }

    #[test]
    fn retry_delay_jitter_scales_the_exponential_part() {
        assert_eq!(
            compute_retry_delay(1000, 1, None, 0.75),
            Duration::from_millis(750)
        );
        assert_eq!(
            compute_retry_delay(1000, 1, None, 1.25),
            Duration::from_millis(1250)
        );
        // Out-of-range factors are clamped, not trusted.
        assert_eq!(
            compute_retry_delay(1000, 1, None, 0.1),
            Duration::from_millis(750)
        );
        assert_eq!(
            compute_retry_delay(1000, 1, None, 3.0),
            Duration::from_millis(1250)
        );
    }

    #[test]
    fn rate_wait_first_call_is_immediate() {
        let mut st = ProxyRateState::new();
        assert_eq!(
            rate_wait(&mut st, "openai", Duration::from_secs(1)),
            None
        );
    }

    #[test]
    fn rate_wait_zero_interval_never_blocks() {
        let mut st = ProxyRateState::new();
        assert_eq!(rate_wait(&mut st, "openai", Duration::ZERO), None);
        assert_eq!(rate_wait(&mut st, "openai", Duration::ZERO), None);
    }

    #[test]
    fn rate_wait_throttles_second_call() {
        let mut st = ProxyRateState::new();
        let interval = Duration::from_secs(60);
        assert_eq!(rate_wait(&mut st, "openai", interval), None);
        let wait = rate_wait(&mut st, "openai", interval).unwrap();
        // Just under the full interval (a few ms elapsed between calls).
        assert!(wait > Duration::from_secs(59));
        assert!(wait <= interval);
    }

    #[test]
    fn rate_wait_is_per_provider() {
        let mut st = ProxyRateState::new();
        let interval = Duration::from_secs(60);
        assert_eq!(rate_wait(&mut st, "openai", interval), None);
        // A different provider is unaffected.
        assert_eq!(rate_wait(&mut st, "anthropic", interval), None);
    }

    #[test]
    fn trunc_chars_is_char_boundary_safe() {
        assert_eq!(trunc_chars("héllo", 2), "hé");
        assert_eq!(trunc_chars("short", 100), "short");
    }
}
