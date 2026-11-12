//! Attention economy policy for background work (IDEA 3).
//! Design: `~/workspace/boom-ts-bridges/attention/DESIGN.md`.
//!
//! ONE pure evaluator ([`decide`]) classifies every candidate
//! outbound item on background paths:
//!
//! - `Result` deliveries are the ONLY things that may speak on a
//!   channel, and they speak at most once per ticket, bounded by
//!   the effective attention ceiling (DESIGN §5 rows 1/2/13).
//! - `Ack` / `Progress` are SILENT, unconditionally (rows 10/11):
//!   Boom sends no "started / working / finished" narration on
//!   background paths, and this module makes that structural.
//! - `DecisionNeeded` / `NeedsHuman` return the unit
//!   [`AttentionDecision::MustSurface`] — there is NO silent
//!   variant for them in the type, under any config (DESIGN §6.1).
//!   Their surfacing itself lives outside this module entirely
//!   (broker pendings + the ApprovalCard pull surfaces); the
//!   policy can neither gate nor swallow it.
//!
//! The evaluator is pure (config + capability are passed in), so
//! the whole §5 decision table is unit-testable without a server
//! — the `admission.rs` pattern. The single production caller is
//! the delivery seam, `channel_runner::deliver_ticket_reply`,
//! which classifies only `Result` (a ticket's persisted reply).
//! Direct chat never reaches the seam (DESIGN §3.4).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Default global attention cap, in chars (DESIGN §2.E / §4).
pub const DEFAULT_MAX_CHARS: usize = 2_000;
/// Validation bounds for `max_chars` and per-channel overrides
/// (DESIGN §4): the upper bound is the ticket store's reply cap —
/// a stored reply can never exceed it, so a higher cap is
/// meaningless.
pub const MIN_MAX_CHARS: usize = 100;
pub const MAX_MAX_CHARS: usize = 8_000;

/// Every channel the attention policy knows, in the DESIGN §2.D
/// capability-table order. Per-channel config overrides naming
/// anything outside this list are rejected on write (DESIGN §4).
pub const KNOWN_ATTENTION_CHANNELS: &[&str] = &[
    "telegram",
    "discord",
    "slack",
    "whatsapp",
    "messenger",
    "line",
    "feishu",
    "zalo",
    "zalo-personal",
    "facebook-personal",
    "whatsapp-personal",
];

/// The pinned policy config, stored as JSON under the kv key
/// `settings.attention_economy` (DESIGN §2.E / §4). Absent key =
/// [`AttentionConfig::default`]: enabled, 2 000-char cap, no
/// per-channel overrides.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttentionConfig {
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default = "default_max_chars")]
    pub max_chars: usize,
    #[serde(default)]
    pub channels: BTreeMap<String, usize>,
}

fn default_enabled() -> bool {
    true
}

fn default_max_chars() -> usize {
    DEFAULT_MAX_CHARS
}

impl Default for AttentionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_chars: DEFAULT_MAX_CHARS,
            channels: BTreeMap::new(),
        }
    }
}

impl AttentionConfig {
    /// The cap configured for `channel` before the platform
    /// capability is applied: the per-channel override when one
    /// exists, else the global `max_chars`.
    pub fn configured_cap(&self, channel: &str) -> usize {
        self.channels
            .get(channel)
            .copied()
            .unwrap_or(self.max_chars)
    }
}

/// Validate a config about to be stored (DESIGN §4): `max_chars`
/// and every override must lie in [100, 8000], and every override
/// must name a known channel.
pub fn validate_config(config: &AttentionConfig) -> Result<(), String> {
    if !(MIN_MAX_CHARS..=MAX_MAX_CHARS).contains(&config.max_chars) {
        return Err(format!(
            "max_chars must be between {MIN_MAX_CHARS} and {MAX_MAX_CHARS}"
        ));
    }
    for (channel, cap) in &config.channels {
        if !KNOWN_ATTENTION_CHANNELS.contains(&channel.as_str()) {
            return Err(format!("unknown channel '{channel}'"));
        }
        if !(MIN_MAX_CHARS..=MAX_MAX_CHARS).contains(cap) {
            return Err(format!(
                "channels.{channel} must be between {MIN_MAX_CHARS} and {MAX_MAX_CHARS}"
            ));
        }
    }
    Ok(())
}

/// Parse the stored kv value. Returns the config plus whether the
/// stored value was present-but-unusable (bad JSON or an
/// out-of-range value a bot turn could never write — the key is
/// owner-API only — but a hand-edited store could hold one):
/// unusable values are treated as absent (defaults), per DESIGN
/// §2.E, and the caller logs the fact once via `api_log`.
pub fn config_from_raw(raw: Option<&str>) -> (AttentionConfig, bool) {
    let Some(raw) = raw else {
        return (AttentionConfig::default(), false);
    };
    match serde_json::from_str::<AttentionConfig>(raw) {
        Ok(config) if validate_config(&config).is_ok() => (config, false),
        _ => (AttentionConfig::default(), true),
    }
}

/// The pinned effective-ceiling formula (DESIGN §2.E):
/// `min(override(channel) ?? max_chars, capability_max ?? ∞)`.
/// The attention cap can only ever LOWER a delivery below the
/// platform's own single-message cap, never raise it (raising
/// would silently re-introduce chunking). `None` when the policy
/// is disabled — no ceiling is applied at all.
pub fn effective_ceiling(
    config: &AttentionConfig,
    channel: &str,
    capability_max: Option<u32>,
) -> Option<usize> {
    if !config.enabled {
        return None;
    }
    let cap = config.configured_cap(channel);
    let effective = match capability_max {
        Some(platform) => cap.min(platform as usize),
        None => cap,
    };
    Some(effective)
}

/// What kind of outbound item is being classified (DESIGN §3.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryKind {
    /// A ticket's final persisted reply — the only speaking kind.
    Result,
    /// A human decision is required (broker / consent park).
    DecisionNeeded,
    /// A ticket reached `needs_human`.
    NeedsHuman,
    /// "Received / working on it" — never sent (row 10).
    Ack,
    /// Started / milestone / finished narration — never sent
    /// (row 11).
    Progress,
}

/// Everything the evaluator needs (DESIGN §3.1, plus `session_id`,
/// which the pinned truncation tail of §5 names alongside the
/// ticket id).
pub struct AttentionInput<'a> {
    pub kind: DeliveryKind,
    pub channel: &'a str,
    pub ticket_id: &'a str,
    pub session_id: &'a str,
    /// The candidate outbound text (`Result` only; ignored for
    /// every other kind).
    pub text: &'a str,
    /// `resolve_capabilities()` at the seam.
    pub capability_max: Option<u32>,
    pub config: &'a AttentionConfig,
}

/// Per-delivery evidence stamped on the ticket record (DESIGN
/// §3.3): what the gate decided and what was actually handed to
/// `send_reply`. Additive + serde-default on the ticket, so old
/// `tickets.json` files load unchanged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttentionStamp {
    /// Effective ceiling applied; `None` when the policy is off.
    pub ceiling: Option<usize>,
    /// Reply length (chars) before the gate.
    pub original_chars: usize,
    /// What was actually handed to `send_reply` (chars).
    pub sent_chars: usize,
    pub truncated: bool,
    /// When the (latest) gated send was stamped, unix seconds.
    /// `decide` is pure and stamps 0; the seam overwrites this
    /// with `now_epoch()` when it persists the stamp.
    pub at: i64,
}

/// The evaluator's verdict (DESIGN §3.1). Note what is NOT here:
/// there is no silent variant reachable from `DecisionNeeded` /
/// `NeedsHuman` — those kinds can only ever produce
/// `MustSurface`, under every config including `enabled = false`
/// (DESIGN §6.1: the guarantee does not depend on the policy
/// being on).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttentionDecision {
    /// `Result` only; `text` already has the ceiling applied.
    Send { text: String, stamp: AttentionStamp },
    /// `Ack` / `Progress` — no send, ever.
    Silent,
    /// `DecisionNeeded` / `NeedsHuman` — must surface on their
    /// pinned owner surfaces; never silenceable.
    MustSurface,
}

/// The one shared evaluator (DESIGN §5 decision table).
pub fn decide(input: &AttentionInput) -> AttentionDecision {
    match input.kind {
        DeliveryKind::DecisionNeeded | DeliveryKind::NeedsHuman => {
            AttentionDecision::MustSurface
        }
        DeliveryKind::Ack | DeliveryKind::Progress => AttentionDecision::Silent,
        DeliveryKind::Result => decide_result(input),
    }
}

fn decide_result(input: &AttentionInput) -> AttentionDecision {
    let original_chars = input.text.chars().count();
    let Some(ceiling) = effective_ceiling(input.config, input.channel, input.capability_max)
    else {
        // Policy off: the reply passes through byte-identical
        // (chunking included — `send_reply` is untouched), and
        // the stamp records that no ceiling was applied.
        return AttentionDecision::Send {
            text: input.text.to_string(),
            stamp: AttentionStamp {
                ceiling: None,
                original_chars,
                sent_chars: original_chars,
                truncated: false,
                at: 0,
            },
        };
    };
    if original_chars <= ceiling {
        return AttentionDecision::Send {
            text: input.text.to_string(),
            stamp: AttentionStamp {
                ceiling: Some(ceiling),
                original_chars,
                sent_chars: original_chars,
                truncated: false,
                at: 0,
            },
        };
    }
    let (text, sent_chars) = truncate_to_ceiling(
        input.text,
        ceiling,
        input.ticket_id,
        input.session_id,
    );
    AttentionDecision::Send {
        text,
        stamp: AttentionStamp {
            ceiling: Some(ceiling),
            original_chars,
            sent_chars,
            truncated: true,
            at: 0,
        },
    }
}

/// Apply the ceiling with the pinned truncation tail (DESIGN §5):
/// the reply is cut at the last whitespace boundary at or before
/// `ceiling − tail_len` (the `chunk_text` boundary rule — never a
/// mid-word cut when a boundary exists), followed by the fixed
/// tail naming the ticket + session so the full text is one
/// lookup away on the two existing surfaces (session messages
/// API + ticket API). The omitted count is
/// `original_chars − kept_chars`, and the digits of that count
/// are part of the tail — so the cut is iterated to a fixed
/// point where the tail's own length matches the count it
/// carries. Total sent length is always ≤ `ceiling`.
///
/// Degenerate case: when the tail alone cannot fit inside the
/// ceiling (only possible with a very long session id at the
/// minimum ceiling), the text is hard-cut to the ceiling with no
/// tail — the length bound is the invariant that wins.
pub fn truncate_to_ceiling(
    text: &str,
    ceiling: usize,
    ticket_id: &str,
    session_id: &str,
) -> (String, usize) {
    let original_chars = text.chars().count();
    if original_chars <= ceiling {
        return (text.to_string(), original_chars);
    }
    let mut omitted = original_chars; // first guess; converges in ≤2 passes
    loop {
        let tail = format!(
            "\n\n[… {omitted} more chars — full text: ticket {ticket_id} · session {session_id}]"
        );
        let tail_chars = tail.chars().count();
        if tail_chars >= ceiling {
            let cut: String = text.chars().take(ceiling).collect();
            return (cut.clone(), cut.chars().count());
        }
        let budget = ceiling - tail_chars;
        let kept = cut_at_boundary(text, budget);
        let kept_chars = kept.chars().count();
        let actual_omitted = original_chars - kept_chars;
        if actual_omitted == omitted {
            let sent = format!("{kept}{tail}");
            let sent_chars = sent.chars().count();
            debug_assert!(sent_chars <= ceiling);
            return (sent, sent_chars);
        }
        omitted = actual_omitted;
    }
}

/// The first `budget` chars of `text`, cut back to the last
/// whitespace boundary inside that window when a usable one
/// exists (the `chunk_text` rule: a boundary at offset 0, or one
/// preceded only by whitespace, does not count). The boundary
/// whitespace itself is not kept.
fn cut_at_boundary(text: &str, budget: usize) -> String {
    if text.chars().count() <= budget {
        return text.to_string();
    }
    let window_end = text
        .char_indices()
        .nth(budget)
        .map(|(byte, _)| byte)
        .unwrap_or(text.len());
    let window = &text[..window_end];
    let boundary = window
        .char_indices()
        .rev()
        .find(|(_, ch)| ch.is_whitespace())
        .map(|(byte, _)| byte)
        .filter(|byte| *byte > 0 && !window[..*byte].trim().is_empty());
    match boundary {
        Some(byte) => window[..byte].trim_end().to_string(),
        None => window.to_string(),
    }
}

#[cfg(test)]
#[path = "attention_tests.rs"]
mod attention_tests;
