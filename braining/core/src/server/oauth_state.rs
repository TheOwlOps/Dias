//! Server-side single-use OAuth2 `state` store (login-CSRF protection).
//!
//! The one-click browser OAuth flows (`GET /api/connectors/{id}/oauth/url`
//! → `GET /api/connectors/{id}/oauth/callback`) work like this:
//!
//! 1. `oauth_url` mints a fresh [`mint`] state bound to the connector id and
//!    appends `&state=<state>` to the provider consent URL.
//! 2. The provider redirects back to the callback with `?code=…&state=…`.
//! 3. The callback consumes the state with [`take`]: it must exist, be
//!    unexpired, and be bound to the same connector id. Anything else →
//!    `400 invalid oauth state` and the code is never exchanged.
//!
//! States are 128-bit CSPRNG values (`getrandom`), stored only in memory
//! (never logged, never persisted), single-use, and expire after
//! [`STATE_TTL`]. Without this, an attacker could authorize with their own
//! provider account and trick the victim into opening the callback URL with
//! the attacker's code, binding the attacker's account to the victim's Dias.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// How long a minted OAuth `state` stays valid.
pub const STATE_TTL: Duration = Duration::from_secs(600);

/// In-memory map: `state` → `(connector_id, minted_at)`. Single-use.
static STATES: LazyLock<Mutex<HashMap<String, (String, Instant)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 128-bit CSPRNG, lowercase hex (32 chars).
fn random_state() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes)
        .map_err(|e| format!("CSPRNG failure while minting OAuth state: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn prune_expired_locked(map: &mut HashMap<String, (String, Instant)>) {
    map.retain(|_, (_, minted)| minted.elapsed() < STATE_TTL);
}

/// Mint a fresh single-use `state` bound to `connector_id`.
/// Returns `Err` only when the OS CSPRNG fails.
pub fn mint(connector_id: &str) -> Result<String, String> {
    let state = random_state()?;
    let mut map = STATES.lock().expect("oauth state lock poisoned");
    prune_expired_locked(&mut map);
    map.insert(state.clone(), (connector_id.to_string(), Instant::now()));
    Ok(state)
}

/// Consume a `state`: returns the bound connector id iff the state exists
/// and has not expired. Unknown, expired, or already-used states → `None`
/// (single-use: the entry is removed either way).
pub fn take(state: &str) -> Option<String> {
    let mut map = STATES.lock().expect("oauth state lock poisoned");
    let (connector_id, minted) = map.remove(state)?;
    prune_expired_locked(&mut map);
    (minted.elapsed() < STATE_TTL).then_some(connector_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test-only helper: insert a state minted at an arbitrary instant
    /// (lets tests simulate expiry without waiting 10 minutes).
    fn mint_at(connector_id: &str, minted: Instant) -> String {
        let state = random_state().expect("CSPRNG must work in tests");
        let mut map = STATES.lock().expect("lock");
        map.insert(state.clone(), (connector_id.to_string(), minted));
        state
    }

    #[test]
    fn state_is_128_bit_hex() {
        let s = mint("gmail").expect("mint");
        assert_eq!(s.len(), 32, "128-bit hex = 32 chars");
        assert!(s.chars().all(|c| c.is_ascii_hexdigit()), "hex only: {s}");
        // Clean up so other tests see a tidy map.
        assert_eq!(take(&s).as_deref(), Some("gmail"));
    }

    #[test]
    fn minted_states_are_unique() {
        let a = mint("gmail").expect("mint a");
        let b = mint("gmail").expect("mint b");
        assert_ne!(a, b, "CSPRNG collision");
        take(&a);
        take(&b);
    }

    #[test]
    fn take_is_single_use() {
        let s = mint("gdrive").expect("mint");
        assert_eq!(take(&s).as_deref(), Some("gdrive"));
        assert_eq!(take(&s), None, "second take must fail (single-use)");
    }

    #[test]
    fn take_unknown_state_is_none() {
        assert_eq!(take("deadbeefdeadbeefdeadbeefdeadbeef"), None);
    }

    #[test]
    fn take_binds_connector_id() {
        let s = mint("gmail").expect("mint");
        // The caller compares this against the `{id}` path segment; a
        // state minted for gmail must not validate a gdrive callback.
        let bound = take(&s).expect("take");
        assert_ne!(bound, "gdrive");
        assert_eq!(bound, "gmail");
    }

    #[test]
    fn expired_state_is_rejected() {
        let old = Instant::now() - STATE_TTL - Duration::from_secs(1);
        let s = mint_at("health", old);
        assert_eq!(take(&s), None, "expired state must be rejected");
    }

    #[test]
    fn fresh_state_survives_prune() {
        let s = mint("gmail").expect("mint");
        // Minting a second state prunes expired entries; the fresh one
        // must survive.
        let _ = mint("gdrive").expect("mint 2");
        assert!(take(&s).is_some(), "fresh state must survive pruning");
    }
}
