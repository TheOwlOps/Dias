//! Account fallback — 9Router-style error classification and cooldown.
//!
//! When a provider call fails, this decides:
//! - Should we try the next account/credential? (`should_fallback`)
//! - How long is this account cooled down? (`cooldown_ms`)
//! - Should the backoff level increase? (exponential for 429s)
//!
//! Mirrors 9Router (`open-sse/services/accountFallback.js` +
//! `open-sse/config/errorConfig.js`). Text rules are checked before status
//! rules; a 400 caused by the request itself (bad body, context overflow)
//! does NOT cool the account — it's not the credential's fault.

use std::time::{Duration, Instant};

/// Backoff config for rate limits (mirrors 9Router).
pub const BACKOFF_BASE_MS: u64 = 2000;
pub const BACKOFF_MAX_MS: u64 = 5 * 60 * 1000;
pub const BACKOFF_MAX_LEVEL: u32 = 15;

/// Cooldown durations.
pub const COOLDOWN_SHORT_MS: u64 = 30_000;
pub const COOLDOWN_LONG_MS: u64 = 10 * 60 * 1000;
pub const TRANSIENT_COOLDOWN_MS: u64 = 30_000;

/// Decision after classifying a failure.
#[derive(Debug, Clone)]
pub struct FallbackDecision {
    pub should_fallback: bool,
    pub cooldown: Duration,
    /// New backoff level (for 429 exponential backoff).
    pub new_backoff_level: Option<u32>,
}

/// Exponential backoff cooldown: 2s, 4s, 8s… capped at 5 min.
pub fn quota_cooldown(backoff_level: u32) -> Duration {
    let level = backoff_level.saturating_sub(1);
    let ms = BACKOFF_BASE_MS.saturating_mul(1 << level.min(20));
    Duration::from_millis(ms.min(BACKOFF_MAX_MS))
}

/// Classify a failure. Mirrors 9Router's `checkFallbackError`.
pub fn check_fallback_error(
    status: Option<u16>,
    error_text: &str,
    backoff_level: u32,
) -> FallbackDecision {
    let lower = error_text.to_lowercase();

    // Text rules first (priority order).
    let text_rules: &[(&str, bool, u64)] = &[
        ("no credentials", false, COOLDOWN_LONG_MS),
        ("request not allowed", false, COOLDOWN_SHORT_MS),
        ("improperly formed request", false, COOLDOWN_LONG_MS),
        ("rate limit", true, 0),
        ("too many requests", true, 0),
        ("quota exceeded", true, 0),
        ("capacity", true, 0),
        ("overloaded", true, 0),
    ];
    for (text, backoff, cooldown_ms) in text_rules {
        if lower.contains(text) {
            if *backoff {
                let new_level = (backoff_level + 1).min(BACKOFF_MAX_LEVEL);
                return FallbackDecision {
                    should_fallback: true,
                    cooldown: quota_cooldown(new_level),
                    new_backoff_level: Some(new_level),
                };
            }
            return FallbackDecision {
                should_fallback: true,
                cooldown: Duration::from_millis(*cooldown_ms),
                new_backoff_level: None,
            };
        }
    }

    // Status rules.
    if let Some(s) = status {
        match s {
            401 | 402 | 403 | 404 => {
                return FallbackDecision {
                    should_fallback: true,
                    cooldown: Duration::from_millis(COOLDOWN_LONG_MS),
                    new_backoff_level: None,
                };
            }
            429 => {
                let new_level = (backoff_level + 1).min(BACKOFF_MAX_LEVEL);
                return FallbackDecision {
                    should_fallback: true,
                    cooldown: quota_cooldown(new_level),
                    new_backoff_level: Some(new_level),
                };
            }
            // 400 from the request itself: don't punish the account.
            400 | 405..=499 => {
                return FallbackDecision {
                    should_fallback: false,
                    cooldown: Duration::ZERO,
                    new_backoff_level: None,
                };
            }
            500..=599 => {
                return FallbackDecision {
                    should_fallback: true,
                    cooldown: Duration::from_millis(TRANSIENT_COOLDOWN_MS),
                    new_backoff_level: None,
                };
            }
            _ => {}
        }
    }

    // Unknown: transient cooldown, try next.
    FallbackDecision {
        should_fallback: true,
        cooldown: Duration::from_millis(TRANSIENT_COOLDOWN_MS),
        new_backoff_level: None,
    }
}

/// Tracks per-account cooldown state.
#[derive(Debug, Default)]
pub struct AccountCooldown {
    /// provider_id → when the cooldown expires.
    cooled: std::collections::HashMap<String, Instant>,
    /// provider_id → current backoff level.
    backoff_levels: std::collections::HashMap<String, u32>,
}

impl AccountCooldown {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a failure; returns the fallback decision.
    pub fn record_failure(
        &mut self,
        provider_id: &str,
        status: Option<u16>,
        error_text: &str,
    ) -> FallbackDecision {
        let level = self.backoff_levels.get(provider_id).copied().unwrap_or(0);
        let decision = check_fallback_error(status, error_text, level);
        if decision.should_fallback {
            self.cooled
                .insert(provider_id.to_string(), Instant::now() + decision.cooldown);
        }
        if let Some(new_level) = decision.new_backoff_level {
            self.backoff_levels.insert(provider_id.to_string(), new_level);
        }
        decision
    }

    /// True if the account is currently cooled down.
    pub fn is_cooled(&self, provider_id: &str) -> bool {
        self.cooled
            .get(provider_id)
            .map(|until| Instant::now() < *until)
            .unwrap_or(false)
    }

    /// Clear cooldown (on success).
    pub fn record_success(&mut self, provider_id: &str) {
        self.cooled.remove(provider_id);
        self.backoff_levels.remove(provider_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limit_triggers_backoff() {
        let d = check_fallback_error(Some(429), "rate limit exceeded", 0);
        assert!(d.should_fallback);
        assert_eq!(d.new_backoff_level, Some(1));
    }

    #[test]
    fn bad_request_does_not_cool_account() {
        let d = check_fallback_error(Some(400), "invalid parameter", 0);
        assert!(!d.should_fallback);
    }

    #[test]
    fn unauthorized_cools_long() {
        let d = check_fallback_error(Some(401), "invalid key", 0);
        assert!(d.should_fallback);
        assert!(d.cooldown >= Duration::from_millis(COOLDOWN_LONG_MS));
    }
}
