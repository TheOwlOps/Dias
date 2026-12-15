//! Unit tests for the attention evaluator (IDEA 3, DESIGN §5
//! decision table + §7 scenario 6). Every table row's `decide`
//! branch is covered, including the structural guarantee:
//! `DecisionNeeded` / `NeedsHuman` have NO silent path, under
//! every config — including `enabled = false`.

use super::*;

fn config(enabled: bool, max_chars: usize, channels: &[(&str, usize)]) -> AttentionConfig {
    AttentionConfig {
        enabled,
        max_chars,
        channels: channels
            .iter()
            .map(|(c, n)| (c.to_string(), *n))
            .collect(),
    }
}

fn input<'a>(
    kind: DeliveryKind,
    text: &'a str,
    capability_max: Option<u32>,
    cfg: &'a AttentionConfig,
) -> AttentionInput<'a> {
    AttentionInput {
        kind,
        channel: "discord",
        ticket_id: "tkt_abc123",
        session_id: "chan_discord_chat-1",
        text,
        capability_max,
        config: cfg,
    }
}

fn send(decision: AttentionDecision) -> (String, AttentionStamp) {
    match decision {
        AttentionDecision::Send { text, stamp } => (text, stamp),
        other => panic!("expected Send, got {other:?}"),
    }
}

// --- Rows 5/6/7/8: must-surface kinds can never be silenced ---

#[test]
fn decision_needed_and_needs_human_always_must_surface() {
    let configs = [
        AttentionConfig::default(),
        config(false, 2000, &[]), // policy OFF — the guarantee holds anyway
        config(true, 100, &[]),
        config(true, 8000, &[("discord", 100)]),
    ];
    for cfg in &configs {
        for kind in [DeliveryKind::DecisionNeeded, DeliveryKind::NeedsHuman] {
            let d = decide(&input(kind, "anything", Some(2000), cfg));
            assert_eq!(d, AttentionDecision::MustSurface, "{kind:?} under {cfg:?}");
            assert_ne!(d, AttentionDecision::Silent);
        }
    }
}

// --- Rows 10/11: ack / progress are silent under every config ---

#[test]
fn ack_and_progress_are_always_silent() {
    let configs = [
        AttentionConfig::default(),
        config(false, 2000, &[]),
        config(true, 8000, &[]),
    ];
    for cfg in &configs {
        for kind in [DeliveryKind::Ack, DeliveryKind::Progress] {
            assert_eq!(
                decide(&input(kind, "working on it…", Some(2000), cfg)),
                AttentionDecision::Silent,
                "{kind:?} under {cfg:?}"
            );
        }
    }
}

// --- Rows 1/2: result delivery under the ceiling passes through ---

#[test]
fn short_result_is_sent_unchanged_with_ceiling_stamp() {
    let cfg = AttentionConfig::default();
    let (text, stamp) = send(decide(&input(
        DeliveryKind::Result,
        "all done",
        Some(2000),
        &cfg,
    )));
    assert_eq!(text, "all done");
    assert_eq!(stamp.ceiling, Some(2000));
    assert_eq!(stamp.original_chars, 8);
    assert_eq!(stamp.sent_chars, 8);
    assert!(!stamp.truncated);
}

#[test]
fn result_exactly_at_ceiling_is_untruncated_without_tail() {
    let cfg = config(true, 100, &[]);
    let text = "a".repeat(100);
    let (sent, stamp) = send(decide(&input(DeliveryKind::Result, &text, None, &cfg)));
    assert_eq!(sent, text);
    assert!(!stamp.truncated);
    assert_eq!(stamp.sent_chars, 100);
}

// --- Ceiling formula edges (DESIGN §2.E / §7 scenario 6) ---

#[test]
fn ceiling_formula_min_of_config_and_capability() {
    let cfg = AttentionConfig::default(); // max_chars 2000
    // Capability above the cap: the attention cap wins.
    assert_eq!(effective_ceiling(&cfg, "telegram", Some(4096)), Some(2000));
    // Capability below the cap: the platform cap wins.
    assert_eq!(effective_ceiling(&cfg, "discord", Some(2000)), Some(2000));
    // No known capability: the cap alone applies.
    assert_eq!(effective_ceiling(&cfg, "zalo", None), Some(2000));
    // Raised global cap: capability becomes the binding bound.
    let raised = config(true, 6000, &[]);
    assert_eq!(effective_ceiling(&raised, "telegram", Some(4096)), Some(4096));
    assert_eq!(effective_ceiling(&raised, "discord", Some(2000)), Some(2000));
    assert_eq!(effective_ceiling(&raised, "line", Some(5000)), Some(5000));
    assert_eq!(effective_ceiling(&raised, "zalo", None), Some(6000));
}

#[test]
fn override_above_capability_still_loses_to_capability() {
    // An override can lower a channel below the global cap, but
    // can never raise a delivery above one platform message.
    let cfg = config(true, 2000, &[("telegram", 7000)]);
    assert_eq!(effective_ceiling(&cfg, "telegram", Some(4096)), Some(4096));
    let cfg = config(true, 2000, &[("discord", 1000)]);
    assert_eq!(effective_ceiling(&cfg, "discord", Some(2000)), Some(1000));
}

#[test]
fn disabled_policy_has_no_ceiling() {
    let cfg = config(false, 2000, &[]);
    assert_eq!(effective_ceiling(&cfg, "discord", Some(2000)), None);
}

// --- Policy off: byte-identical passthrough (DESIGN §5 note) ---

#[test]
fn disabled_policy_sends_long_result_unchanged() {
    let cfg = config(false, 2000, &[]);
    let text = "x".repeat(9000);
    let (sent, stamp) = send(decide(&input(DeliveryKind::Result, &text, Some(2000), &cfg)));
    assert_eq!(sent, text, "policy off must be byte-identical");
    assert_eq!(stamp.ceiling, None);
    assert!(!stamp.truncated);
    assert_eq!(stamp.original_chars, 9000);
    assert_eq!(stamp.sent_chars, 9000);
}

// --- Truncation: pinned tail, boundary cut, total ≤ ceiling ---

#[test]
fn long_result_is_truncated_with_the_pinned_tail() {
    let cfg = AttentionConfig::default(); // ceiling 2000 on discord
    // 250 words of 29 chars + spaces = 7500 chars, all boundaries.
    let word = "w".repeat(29);
    let text = std::iter::repeat_n(word.as_str(), 250)
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(text.chars().count(), 7499);
    let (sent, stamp) = send(decide(&input(DeliveryKind::Result, &text, Some(2000), &cfg)));
    assert!(stamp.truncated);
    assert_eq!(stamp.original_chars, 7499);
    assert_eq!(stamp.ceiling, Some(2000));
    let sent_chars = sent.chars().count();
    assert!(sent_chars <= 2000, "sent {sent_chars} chars exceeds the ceiling");
    assert_eq!(stamp.sent_chars, sent_chars);
    // The tail is verbatim, with the true omitted count.
    let tail_start = sent.find("\n\n[…").expect("tail present");
    let kept = &sent[..tail_start];
    let omitted = 7499 - kept.chars().count();
    assert!(
        sent.ends_with(&format!(
            "\n\n[… {omitted} more chars — full text: ticket tkt_abc123 · session chan_discord_chat-1]"
        )),
        "tail mismatch in: {sent:?}"
    );
    // Boundary cut: the kept prefix ends at a whole word, never
    // mid-word, and is a prefix of the original.
    assert!(text.starts_with(kept), "kept text must be a prefix of the reply");
    assert!(kept.ends_with(&word), "cut must land on a word boundary: …{kept:?}");
}

#[test]
fn truncation_without_any_boundary_hard_cuts_but_stays_within_ceiling() {
    let cfg = config(true, 500, &[]);
    let text = "a".repeat(3000); // no whitespace at all
    let (sent, stamp) = send(decide(&input(DeliveryKind::Result, &text, None, &cfg)));
    assert!(stamp.truncated);
    assert!(sent.chars().count() <= 500);
    assert!(sent.contains("more chars — full text: ticket tkt_abc123"));
    let kept = &sent[..sent.find("\n\n[…").unwrap()];
    assert!(kept.chars().all(|c| c == 'a'));
}

#[test]
fn truncation_tail_omitted_count_is_exact_for_small_ceiling() {
    let cfg = config(true, 200, &[]);
    let text = format!("{} tail-words-here", "word ".repeat(100)); // 517 chars
    let original = text.chars().count();
    let (sent, stamp) = send(decide(&input(DeliveryKind::Result, &text, None, &cfg)));
    assert!(stamp.truncated);
    assert!(sent.chars().count() <= 200);
    let tail_start = sent.find("\n\n[…").unwrap();
    let kept_chars = sent[..tail_start].chars().count();
    let omitted = original - kept_chars;
    assert!(sent.contains(&format!("[… {omitted} more chars — ")));
}

#[test]
fn unicode_is_counted_in_chars_not_bytes() {
    let cfg = config(true, 100, &[]);
    let text = "é".repeat(150); // 150 chars, 300 bytes
    let (sent, stamp) = send(decide(&input(DeliveryKind::Result, &text, None, &cfg)));
    assert_eq!(stamp.original_chars, 150);
    assert!(sent.chars().count() <= 100, "char ceiling, not byte ceiling");
}

// --- Config parsing / validation (DESIGN §2.E / §4) ---

#[test]
fn absent_config_is_the_pinned_default() {
    let (cfg, bad) = config_from_raw(None);
    assert!(!bad);
    assert_eq!(cfg, AttentionConfig::default());
    assert!(cfg.enabled);
    assert_eq!(cfg.max_chars, 2000);
    assert!(cfg.channels.is_empty());
}

#[test]
fn stored_config_round_trips_and_partial_json_gets_defaults() {
    let (cfg, bad) = config_from_raw(Some(r#"{"enabled":false}"#));
    assert!(!bad);
    assert!(!cfg.enabled);
    assert_eq!(cfg.max_chars, 2000, "absent fields fall back to defaults");
    let (cfg, bad) = config_from_raw(Some(
        r#"{"enabled":true,"max_chars":6000,"channels":{"discord":1000}}"#,
    ));
    assert!(!bad);
    assert_eq!(cfg.max_chars, 6000);
    assert_eq!(cfg.channels.get("discord"), Some(&1000));
}

#[test]
fn bad_stored_config_falls_back_to_defaults_and_flags_it() {
    for raw in [
        "not json",
        r#"{"max_chars": 5}"#,          // below the 100 floor
        r#"{"max_chars": 99999}"#,      // above the 8000 cap
        r#"{"channels": {"nope": 100}}"#, // unknown channel
    ] {
        let (cfg, bad) = config_from_raw(Some(raw));
        assert!(bad, "{raw} must be flagged unusable");
        assert_eq!(cfg, AttentionConfig::default(), "{raw} → defaults");
    }
}

#[test]
fn validation_rejects_out_of_range_and_unknown_channels() {
    assert!(validate_config(&AttentionConfig::default()).is_ok());
    assert!(validate_config(&config(true, 99, &[])).is_err());
    assert!(validate_config(&config(true, 8001, &[])).is_err());
    assert!(validate_config(&config(true, 2000, &[("discord", 99)])).is_err());
    assert!(validate_config(&config(true, 2000, &[("myspace", 500)])).is_err());
    assert!(validate_config(&config(true, 2000, &[("discord", 500)])).is_ok());
}
