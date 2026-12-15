//! Core security primitives that cut across subsystems.
//!
//! Currently this is just the secret-egress shield ([`secret_shield`]):
//! the known-value SecretSet of design §3.2 Lớp 1 in
//! `research_notes/dias-secret-egress-study-20261101.md`.

pub mod pattern_scrub;
pub mod secret_shield;

pub use pattern_scrub::{scrub_text, ScrubKind};
pub use secret_shield::{refresh_shield, shield, SecretHit, SecretShield, StoreClass};
