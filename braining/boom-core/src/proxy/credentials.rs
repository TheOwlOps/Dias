//! OAuth credential state and refresh-policy predicates.
//!
//! [`CredentialState`] carries one provider's tokens and answers the
//! policy questions: should the access token be refreshed now
//! (proactive refresh, 5-min lead by default), and is the refresh
//! token itself stale (unused too long).
//!
//! Mirrors 9Router (`open-sse/services/oauthCredentialManager.js`).
//! The per-provider refresh HTTP lives in `providers/oauth.rs`.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Lead time before expiry to trigger proactive refresh.
pub const REFRESH_LEAD: Duration = Duration::from_secs(300);

/// Max age for a refresh token before it's considered stale (8 days, like 9Router's Codex).
pub const MAX_REFRESH_AGE: Duration = Duration::from_secs(8 * 24 * 3600);

/// Per-provider credential state.
#[derive(Debug, Clone, Default)]
pub struct CredentialState {
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    /// Unix timestamp when the access token expires.
    pub expires_at: Option<u64>,
    /// Unix timestamp of the last successful refresh.
    pub last_refresh_at: Option<u64>,
    pub email: Option<String>,
}

impl CredentialState {
    fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    /// True if the access token should be refreshed now.
    pub fn should_refresh(&self) -> bool {
        let now = Self::now_secs();
        // No expiry info but has refresh token → refresh to get expiry.
        if self.expires_at.is_none() {
            return self.refresh_token.is_some() && self.access_token.is_some();
        }
        let expires = self.expires_at.unwrap_or(0);
        let lead = REFRESH_LEAD.as_secs();
        // Expired or within lead window.
        expires <= now + lead
    }

    /// True if the refresh token itself is stale (unused too long).
    pub fn is_refresh_stale(&self) -> bool {
        match self.last_refresh_at {
            None => self.refresh_token.is_some(),
            Some(last) => Self::now_secs().saturating_sub(last) >= MAX_REFRESH_AGE.as_secs(),
        }
    }

    pub fn clear(&mut self) {
        self.access_token = None;
        self.refresh_token = None;
        self.expires_at = None;
        self.last_refresh_at = None;
        self.email = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_refresh_when_expiring_soon() {
        let mut s = CredentialState::default();
        let now = CredentialState::now_secs();
        s.expires_at = Some(now + 60); // 1 min left
        s.refresh_token = Some("rt".to_string());
        assert!(s.should_refresh());
    }

    #[test]
    fn no_refresh_when_fresh() {
        let mut s = CredentialState::default();
        let now = CredentialState::now_secs();
        s.expires_at = Some(now + 3600); // 1 hour left
        assert!(!s.should_refresh());
    }

    #[test]
    fn stale_refresh_detection() {
        let mut s = CredentialState::default();
        s.refresh_token = Some("rt".to_string());
        s.last_refresh_at = Some(0); // ancient
        assert!(s.is_refresh_stale());
    }
}
