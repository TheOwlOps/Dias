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
    /// Hard-dead: the account itself is dead (provider disabled the
    /// service / invalid licence). The member is PARKED — out of
    /// rotation with no timed expiry — until the owner re-tests or
    /// reconnects the provider (see `AccountCooldown::unpark_provider`)
    /// or a call through it succeeds. Retrying a hard-dead account can
    /// never succeed, so unlike a transient 403/429 it must not come
    /// back on a timer.
    pub parked: bool,
}

/// Error-text fragments that mean the ACCOUNT is dead, not the request
/// or the moment: the provider disabled the service for this account
/// (e.g. a Terms-of-Service disable on an OAuth path), or the licence /
/// grant behind the credential is invalid. Matched case-insensitively
/// against the provider's error text. Deliberately narrow: a generic
/// 403 ("forbidden", "permission denied") is NOT hard-dead.
pub const HARD_DEAD_PATTERNS: &[&str] = &[
    "service has been disabled",
    "has been disabled in this account",
    "account has been disabled",
    "account disabled",
    "service disabled",
    "disabled in this account for violation",
    "violation of terms of service",
    "invalid license",
    "do not have a valid license",
    "valid license of this product",
    "invalid_grant",
];

/// True when the error text marks the account hard-dead (park it).
/// Text-only on purpose: the status alone (403) cannot distinguish a
/// dead account from a transient permission failure.
pub fn is_hard_dead(error_text: &str) -> bool {
    let lower = error_text.to_lowercase();
    HARD_DEAD_PATTERNS.iter().any(|p| lower.contains(p))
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

    // Hard-dead first: a disabled account / invalid licence never
    // recovers on a timer, so park it regardless of the generic rules
    // below. (The "no credentials" rule cannot collide: none of the
    // hard-dead patterns match that text.)
    if is_hard_dead(error_text) {
        return FallbackDecision {
            should_fallback: true,
            cooldown: Duration::ZERO,
            new_backoff_level: None,
            parked: true,
        };
    }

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
                    parked: false,
                };
            }
            return FallbackDecision {
                should_fallback: true,
                cooldown: Duration::from_millis(*cooldown_ms),
                new_backoff_level: None,
                parked: false,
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
                    parked: false,
                };
            }
            429 => {
                let new_level = (backoff_level + 1).min(BACKOFF_MAX_LEVEL);
                return FallbackDecision {
                    should_fallback: true,
                    cooldown: quota_cooldown(new_level),
                    new_backoff_level: Some(new_level),
                    parked: false,
                };
            }
            // 400 from the request itself: don't punish the account.
            400 | 405..=499 => {
                return FallbackDecision {
                    should_fallback: false,
                    cooldown: Duration::ZERO,
                    new_backoff_level: None,
                    parked: false,
                };
            }
            500..=599 => {
                return FallbackDecision {
                    should_fallback: true,
                    cooldown: Duration::from_millis(TRANSIENT_COOLDOWN_MS),
                    new_backoff_level: None,
                    parked: false,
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
        parked: false,
    }
}

/// Tracks per-account cooldown state.
#[derive(Debug, Default)]
pub struct AccountCooldown {
    /// provider_id → when the cooldown expires.
    cooled: std::collections::HashMap<String, Instant>,
    /// provider_id → current backoff level.
    backoff_levels: std::collections::HashMap<String, u32>,
    /// Hard-dead members (key → when parked). No expiry: a parked
    /// member leaves rotation until explicitly revived (owner
    /// re-tests/reconnects the provider) or a call succeeds.
    parked: std::collections::HashMap<String, Instant>,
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
        if decision.parked {
            self.parked.insert(provider_id.to_string(), Instant::now());
            self.cooled.remove(provider_id);
        } else if decision.should_fallback {
            self.cooled
                .insert(provider_id.to_string(), Instant::now() + decision.cooldown);
        }
        if let Some(new_level) = decision.new_backoff_level {
            self.backoff_levels.insert(provider_id.to_string(), new_level);
        }
        decision
    }

    /// True if the account is currently cooled down OR parked.
    pub fn is_cooled(&self, provider_id: &str) -> bool {
        if self.parked.contains_key(provider_id) {
            return true;
        }
        self.cooled
            .get(provider_id)
            .map(|until| Instant::now() < *until)
            .unwrap_or(false)
    }

    /// True if this exact key is parked (hard-dead).
    pub fn is_parked(&self, provider_id: &str) -> bool {
        self.parked.contains_key(provider_id)
    }

    /// All parked keys (member keys are `"{provider}/{model}"`).
    pub fn parked_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.parked.keys().cloned().collect();
        keys.sort();
        keys
    }

    /// Revive one exact key.
    pub fn unpark_member(&mut self, provider_id: &str) {
        self.parked.remove(provider_id);
    }

    /// Revive every member of a provider: keys equal to the provider
    /// id or starting with `"{provider}/"`. Called when the owner
    /// successfully re-tests/reconnects that provider.
    pub fn unpark_provider(&mut self, provider_id: &str) {
        let prefix = format!("{provider_id}/");
        self.parked
            .retain(|k, _| k != provider_id && !k.starts_with(&prefix));
    }

    /// Clear cooldown (on success). A success also revives a parked
    /// member — the account demonstrably works again.
    pub fn record_success(&mut self, provider_id: &str) {
        self.cooled.remove(provider_id);
        self.backoff_levels.remove(provider_id);
        self.parked.remove(provider_id);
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

    #[test]
    fn hard_dead_text_parks() {
        let d = check_fallback_error(
            Some(403),
            "This service has been disabled in this account for violation of Terms of Service",
            0,
        );
        assert!(d.should_fallback);
        assert!(d.parked);
        assert!(is_hard_dead("invalid_grant: token revoked"));
        assert!(is_hard_dead("You do not have a valid license of this product"));
    }

    #[test]
    fn generic_403_does_not_park() {
        let d = check_fallback_error(Some(403), "forbidden: permission denied", 0);
        assert!(d.should_fallback);
        assert!(!d.parked);
        assert!(!is_hard_dead("forbidden"));
        assert!(!is_hard_dead("no credentials configured"));
    }

    #[test]
    fn parked_member_stays_out_and_revives_by_provider() {
        let mut cd = AccountCooldown::new();
        let d = cd.record_failure(
            "antigravity/gemini-3-pro",
            Some(403),
            "service has been disabled in this account",
        );
        assert!(d.parked);
        assert!(cd.is_cooled("antigravity/gemini-3-pro"));
        assert!(cd.is_parked("antigravity/gemini-3-pro"));
        // No timed expiry concept: still parked on a later check.
        assert_eq!(cd.parked_keys(), vec!["antigravity/gemini-3-pro".to_string()]);
        // Unparking a different provider must not revive it.
        cd.unpark_provider("openai");
        assert!(cd.is_parked("antigravity/gemini-3-pro"));
        cd.unpark_provider("antigravity");
        assert!(!cd.is_parked("antigravity/gemini-3-pro"));
        assert!(!cd.is_cooled("antigravity/gemini-3-pro"));
    }

    #[test]
    fn record_success_clears_park() {
        let mut cd = AccountCooldown::new();
        cd.record_failure("p/m", Some(403), "account has been disabled");
        assert!(cd.is_parked("p/m"));
        cd.record_success("p/m");
        assert!(!cd.is_parked("p/m"));
    }
}
