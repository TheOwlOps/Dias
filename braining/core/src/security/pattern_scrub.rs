//! Pattern-based card scrubbing — Lớp 2 of the secret-egress shield
//! (design §3.2, pattern/entropy layer).
//!
//! Lớp 1 ([`crate::security::secret_shield`]) only matches values it
//! already knows. A card number the user types in chat is not in any
//! store, so Lớp 1 cannot see it — yet the number would still land in
//! `bot_memory.json` if a bot saved the fact verbatim. This module
//! catches that shape by *pattern* instead of by value: a Luhn-valid
//! 13–19 digit run starting with 3–6, plus (only when such a number
//! is present in the same text) its expiry and CVV.
//!
//! This module is pure: no I/O, no logging of values, no
//! serialization of values. Callers log only the [`ScrubKind`] and a
//! count, never the matched text. The replacement markers contain no
//! digits, so scrubbing is idempotent — a second pass changes
//! nothing.
//!
//! # False-positive discipline
//!
//! - A digit run is only a card when it is 13–19 digits, starts with
//!   3–6, passes Luhn, and is not part of a longer digit run (a
//!   maximal run of digits joined by single spaces/hyphens). Phone
//!   numbers (10–11 digits), non-Luhn order codes and longer runs
//!   pass through untouched.
//! - An expiry (`MM/YY`, `MM/YYYY`) is only scrubbed when the same
//!   text also contains a card number — a bare `12/28` (a birthday,
//!   a date) is left alone.
//! - A CVV (3–4 digits) is only scrubbed when the same text contains
//!   a card number AND the digits sit within ~20 characters of a CVV
//!   keyword (`cvv`, `cvc`, `security code`, `mã bảo mật`, `mã cvv`).
//!   A bare 3-digit number with no card context is left alone.

use std::sync::OnceLock;

/// What kind of card material was scrubbed out of a text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScrubKind {
    CardNumber,
    CardExpiry,
    CardCvv,
}

impl ScrubKind {
    /// Stable short label, used in redaction markers.
    pub fn label(self) -> &'static str {
        match self {
            ScrubKind::CardNumber => "card_number",
            ScrubKind::CardExpiry => "card_expiry",
            ScrubKind::CardCvv => "card_cvv",
        }
    }

    /// The marker substituted for matched material:
    /// `[REDACTED:<label>]`. Contains no digits, so a second scrub
    /// pass finds nothing to do (idempotent).
    pub fn marker(self) -> String {
        format!("[REDACTED:{}]", self.label())
    }
}

/// Expiry shape: `MM/YY` or `MM/YYYY`, month 01–12. Rust `regex`
/// has no look-around, so the digit/`/` boundaries are checked by
/// hand at each match (see [`scrub_text`]): the match must not be
/// part of a longer date (`12/28/2026`) or a longer digit run.
fn expiry_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"(0[1-9]|1[0-2])/(?:[0-9]{4}|[0-9]{2})").expect("hardcoded expiry regex")
    })
}

/// CVV keywords, longest first so `mã cvv` wins over bare `cvv`.
/// Case-insensitive (Unicode-aware: `MÃ BẢO MẬT` matches).
fn cvv_keyword_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"(?i)security code|mã bảo mật|mã cvv|cvv|cvc")
            .expect("hardcoded CVV keyword regex")
    })
}

/// A standalone 3–4 digit run. Boundaries are checked by hand:
/// the digits must not sit inside a longer digit run.
fn cvv_digits_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"[0-9]{3,4}").expect("hardcoded CVV digits regex"))
}

/// Luhn checksum over ASCII digit bytes: true when the number is a
/// structurally valid card number.
fn luhn_valid(digits: &[u8]) -> bool {
    let mut sum = 0u32;
    let mut double = false;
    for &b in digits.iter().rev() {
        let mut d = (b - b'0') as u32;
        if double {
            d *= 2;
            if d > 9 {
                d -= 9;
            }
        }
        sum += d;
        double = !double;
    }
    !digits.is_empty() && sum % 10 == 0
}

/// One matched span (byte range) plus what it is.
struct Span {
    start: usize,
    end: usize,
    kind: ScrubKind,
}

/// Scan for card-number spans: maximal runs of digits joined by
/// single spaces/hyphens (a separator only counts when a digit
/// follows it), 13–19 digits, first digit 3–6, Luhn-valid. A run
/// longer than 19 digits is a longer number, not a card — the whole
/// run is skipped, never partially scrubbed.
fn card_spans(text: &str) -> Vec<Span> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        // Collect one maximal run starting at `i`.
        let start = i;
        let mut digits: Vec<u8> = Vec::new();
        let mut j = i;
        while j < bytes.len() {
            if bytes[j].is_ascii_digit() {
                digits.push(bytes[j]);
                j += 1;
            } else if (bytes[j] == b' ' || bytes[j] == b'-')
                && j + 1 < bytes.len()
                && bytes[j + 1].is_ascii_digit()
            {
                // Separator inside the run: consumed as part of the
                // span (the whole span, separators included, is
                // replaced), but not counted as a digit.
                j += 1;
            } else {
                break;
            }
        }
        let end = j;
        i = end.max(start + 1);
        if (13..=19).contains(&digits.len())
            && matches!(digits.first(), Some(b'3'..=b'6'))
            && luhn_valid(&digits)
        {
            spans.push(Span {
                start,
                end,
                kind: ScrubKind::CardNumber,
            });
        }
    }
    spans
}

/// Byte offset of the char boundary `chars` characters before
/// `byte_idx` (clamped to the start of the text).
fn back_chars(text: &str, byte_idx: usize, chars: usize) -> usize {
    let mut idx = byte_idx;
    for _ in 0..chars {
        if idx == 0 {
            break;
        }
        idx = text[..idx]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0);
    }
    idx
}

/// Byte offset of the char boundary `chars` characters after
/// `byte_idx` (clamped to the end of the text).
fn forward_chars(text: &str, byte_idx: usize, chars: usize) -> usize {
    let mut idx = byte_idx;
    for _ in 0..chars {
        if idx >= text.len() {
            break;
        }
        idx = text[idx..]
            .char_indices()
            .nth(1)
            .map(|(o, _)| idx + o)
            .unwrap_or(text.len());
    }
    idx
}

fn overlaps(spans: &[Span], start: usize, end: usize) -> bool {
    spans.iter().any(|s| start < s.end && end > s.start)
}

/// Char at a byte position is an ASCII digit (byte-indexed helpers
/// only run on ASCII positions, so byte checks are exact).
fn byte_is_digit(text: &str, idx: usize) -> bool {
    text.as_bytes().get(idx).is_some_and(|b| b.is_ascii_digit())
}

/// Scrub card material out of `text`: card numbers always; expiry
/// and CVV only when the same text also contains a card number (see
/// the module docs for the exact gates).
///
/// Returns the scrubbed text plus the kinds that were scrubbed,
/// each kind at most once, in order of first appearance in the
/// text. Pure: no I/O, no logging, no values in the output beyond
/// the fixed markers.
pub fn scrub_text(text: &str) -> (String, Vec<ScrubKind>) {
    if text.is_empty() {
        return (String::new(), Vec::new());
    }
    let mut spans = card_spans(text);
    let has_card = !spans.is_empty();

    if has_card {
        // Expiry: only with a card in the same text. Boundaries are
        // checked by hand (no look-around in Rust regex): the char
        // before must not be a digit or `/` and the char after must
        // not be a digit or `/`, so `12/28/2026` and `2026/12/28`
        // are full dates, not expiries.
        for m in expiry_re().find_iter(text) {
            let (start, end) = (m.start(), m.end());
            let before_ok = start == 0
                || (!byte_is_digit(text, start - 1) && text.as_bytes()[start - 1] != b'/');
            let after_ok =
                end >= text.len() || (!byte_is_digit(text, end) && text.as_bytes()[end] != b'/');
            if before_ok && after_ok && !overlaps(&spans, start, end) {
                spans.push(Span {
                    start,
                    end,
                    kind: ScrubKind::CardExpiry,
                });
            }
        }

        // CVV: 3–4 standalone digits within ~20 characters of a CVV
        // keyword, on either side of it. Standalone means bounded by
        // non-digits, and the digits must not overlap a card or
        // expiry span already claimed.
        for kw in cvv_keyword_re().find_iter(text) {
            // Keyword boundaries: not part of a larger word.
            let before = text[..kw.start()].chars().last();
            let after = text[kw.end()..].chars().next();
            if before.is_some_and(|c| c.is_alphanumeric())
                || after.is_some_and(|c| c.is_alphanumeric())
            {
                continue;
            }
            let win_start = back_chars(text, kw.start(), 20);
            let win_end = forward_chars(text, kw.end(), 20);
            let window = &text[win_start..win_end];
            for dm in cvv_digits_re().find_iter(window) {
                let (start, end) = (win_start + dm.start(), win_start + dm.end());
                let before_ok =
                    start == 0 || !byte_is_digit(text, start - 1);
                let after_ok = end >= text.len() || !byte_is_digit(text, end);
                if before_ok && after_ok && !overlaps(&spans, start, end) {
                    spans.push(Span {
                        start,
                        end,
                        kind: ScrubKind::CardCvv,
                    });
                }
            }
        }
    }

    if spans.is_empty() {
        return (text.to_string(), Vec::new());
    }
    // Earliest start first; spans never overlap by construction
    // (expiry/CVV skip claimed spans), so one left-to-right pass
    // replaces each exactly once.
    spans.sort_by_key(|s| s.start);
    let mut kinds: Vec<(usize, ScrubKind)> = Vec::new();
    for s in &spans {
        if !kinds.iter().any(|(_, k)| *k == s.kind) {
            kinds.push((s.start, s.kind));
        }
    }
    kinds.sort_by_key(|(pos, _)| *pos);
    let kinds: Vec<ScrubKind> = kinds.into_iter().map(|(_, k)| k).collect();

    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for span in &spans {
        out.push_str(&text[cursor..span.start]);
        out.push_str(&span.kind.marker());
        cursor = span.end;
    }
    out.push_str(&text[cursor..]);
    (out, kinds)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Standard test card numbers (public, Luhn-valid, from the
    // card networks' own test suites — never real cards).
    const VISA: &str = "4111111111111111";
    const MASTERCARD: &str = "5555555555554444";
    const AMEX: &str = "378282246310005";
    // Luhn-valid 16-digit run starting with 9 (check digit computed
    // by hand: "912345678901234" + 8) — not a card by the first-digit
    // rule, must survive.
    const NINE_START: &str = "9123456789012348";
    // 16 digits, fails Luhn (sum 64) — an order code, not a card.
    const NON_LUHN_16: &str = "1234567890123456";

    #[test]
    fn scrubs_standard_test_cards_plain_spaced_and_hyphenated() {
        for (card, digits) in [
            (VISA, 16),
            (MASTERCARD, 16),
            (AMEX, 15),
        ] {
            let (out, kinds) = scrub_text(&format!("thẻ của tôi là {card}"));
            assert_eq!(out, "thẻ của tôi là [REDACTED:card_number]");
            assert_eq!(kinds, vec![ScrubKind::CardNumber]);
            assert!(!out.contains(card), "card digits leaked");
            let _ = digits;
        }
        // Spaced groups (4-4-4-4) and hyphenated groups.
        let (out, _) = scrub_text("thẻ 4111 1111 1111 1111 hết hạn");
        assert_eq!(out, "thẻ [REDACTED:card_number] hết hạn");
        let (out, _) = scrub_text("thẻ 4111-1111-1111-1111 hết hạn");
        assert_eq!(out, "thẻ [REDACTED:card_number] hết hạn");
        // Amex 4-6-5 grouping.
        let (out, _) = scrub_text("amex 3782 822463 10005 ok");
        assert_eq!(out, "amex [REDACTED:card_number] ok");
        // Two cards in one text: both go, kind listed once.
        let (out, kinds) =
            scrub_text(&format!("visa {VISA} và master {MASTERCARD}"));
        assert_eq!(
            out,
            "visa [REDACTED:card_number] và master [REDACTED:card_number]"
        );
        assert_eq!(kinds, vec![ScrubKind::CardNumber]);
    }

    #[test]
    fn leaves_non_card_numbers_alone() {
        // Phone numbers (10–11 digits).
        for plain in [
            "gọi tôi 0901234567 nhé",
            "sđt 09123456789 đây",
            "mã đơn 1234567890123456",   // 16 digits, fails Luhn
            NON_LUHN_16,
            "vận đơn 123456789012",      // 12 digits
            "số tài khoản 1234567890",   // 10 digits
        ] {
            let (out, kinds) = scrub_text(plain);
            assert_eq!(out, plain, "non-card text changed: {plain}");
            assert!(kinds.is_empty(), "kinds for {plain}: {kinds:?}");
        }
        // A Luhn-valid 16-digit run starting with 9 is not a card.
        let text = format!("mã {NINE_START} đây");
        let (out, kinds) = scrub_text(&text);
        assert_eq!(out, text);
        assert!(kinds.is_empty());
        // A 20-digit run is a longer number, not a card — never
        // partially scrubbed.
        let text = "mã 41111111111111111111 đây";
        let (out, kinds) = scrub_text(text);
        assert_eq!(out, text);
        assert!(kinds.is_empty());
        // 16 digits failing Luhn, with separators, still survives.
        let (out, kinds) = scrub_text("mã 1234 5678 9012 3456 đây");
        assert_eq!(out, "mã 1234 5678 9012 3456 đây");
        assert!(kinds.is_empty());
        // Plain prose, and a marker-shaped string with no digits.
        let (out, kinds) = scrub_text("User thích cà phê đen");
        assert_eq!(out, "User thích cà phê đen");
        assert!(kinds.is_empty());
    }

    #[test]
    fn expiry_only_with_a_card_in_the_same_text() {
        // Expiry next to a card: scrubbed, both kinds in order.
        let (out, kinds) = scrub_text(&format!("thẻ {VISA} hết hạn 12/28"));
        assert_eq!(
            out,
            "thẻ [REDACTED:card_number] hết hạn [REDACTED:card_expiry]"
        );
        assert_eq!(kinds, vec![ScrubKind::CardNumber, ScrubKind::CardExpiry]);
        let (out, kinds) = scrub_text(&format!("thẻ {VISA} hết hạn 12/2028"));
        assert_eq!(
            out,
            "thẻ [REDACTED:card_number] hết hạn [REDACTED:card_expiry]"
        );
        assert_eq!(kinds, vec![ScrubKind::CardNumber, ScrubKind::CardExpiry]);
        // Expiry BEFORE the card in the same text: still scrubbed
        // (the gate is text-wide, not positional).
        let (out, kinds) = scrub_text(&format!("hết hạn 12/28, thẻ {VISA}"));
        assert_eq!(
            out,
            "hết hạn [REDACTED:card_expiry], thẻ [REDACTED:card_number]"
        );
        assert_eq!(kinds, vec![ScrubKind::CardExpiry, ScrubKind::CardNumber]);
        // Expiry alone: a birthday, not a card expiry.
        let (out, kinds) = scrub_text("sinh nhật 12/28 nhé");
        assert_eq!(out, "sinh nhật 12/28 nhé");
        assert!(kinds.is_empty());
        // Invalid month is not an expiry, even with a card present.
        let (out, kinds) = scrub_text(&format!("thẻ {VISA} hết hạn 13/28"));
        assert_eq!(out, format!("thẻ [REDACTED:card_number] hết hạn 13/28"));
        assert_eq!(kinds, vec![ScrubKind::CardNumber]);
        // A full date is not an expiry, even with a card present.
        let (out, kinds) = scrub_text(&format!("thẻ {VISA} ngày 12/28/2026"));
        assert_eq!(out, format!("thẻ [REDACTED:card_number] ngày 12/28/2026"));
        assert_eq!(kinds, vec![ScrubKind::CardNumber]);
    }

    #[test]
    fn cvv_only_with_card_and_keyword() {
        // Keyword + card: scrubbed.
        let (out, kinds) = scrub_text(&format!("thẻ {VISA} cvv 123"));
        assert_eq!(
            out,
            "thẻ [REDACTED:card_number] cvv [REDACTED:card_cvv]"
        );
        assert_eq!(
            kinds,
            vec![ScrubKind::CardNumber, ScrubKind::CardCvv]
        );
        // Amex 4-digit CVV, uppercase keyword.
        let (out, kinds) = scrub_text(&format!("amex {AMEX} CVV: 1234"));
        assert_eq!(out, "amex [REDACTED:card_number] CVV: [REDACTED:card_cvv]");
        assert_eq!(
            kinds,
            vec![ScrubKind::CardNumber, ScrubKind::CardCvv]
        );
        // Vietnamese keyword, mixed case.
        let (out, kinds) =
            scrub_text(&format!("thẻ {VISA} Mã bảo mật 456"));
        assert_eq!(
            out,
            "thẻ [REDACTED:card_number] Mã bảo mật [REDACTED:card_cvv]"
        );
        assert_eq!(
            kinds,
            vec![ScrubKind::CardNumber, ScrubKind::CardCvv]
        );
        // "security code" keyword.
        let (out, kinds) =
            scrub_text(&format!("card {MASTERCARD} security code 789"));
        assert_eq!(
            out,
            "card [REDACTED:card_number] security code [REDACTED:card_cvv]"
        );
        assert!(kinds.contains(&ScrubKind::CardCvv));
        // CVV digits BEFORE the keyword (within 20 chars) also count.
        let (out, kinds) = scrub_text(&format!("123 là mã cvv của thẻ {VISA}"));
        assert_eq!(
            out,
            "[REDACTED:card_cvv] là mã cvv của thẻ [REDACTED:card_number]"
        );
        assert!(kinds.contains(&ScrubKind::CardCvv));
        // Bare 123 with no card context: untouched.
        let (out, kinds) = scrub_text("mã phòng 123 nhé");
        assert_eq!(out, "mã phòng 123 nhé");
        assert!(kinds.is_empty());
        // Keyword + digits but NO card in the text: untouched.
        let (out, kinds) = scrub_text("cvv của tôi là 123");
        assert_eq!(out, "cvv của tôi là 123");
        assert!(kinds.is_empty());
        // Keyword too far from the digits (>20 chars): untouched.
        let (out, kinds) = scrub_text(&format!(
            "thẻ {VISA} cvv ở mặt sau của chiếc thẻ này là 123"
        ));
        assert!(
            out.contains(" 123"),
            "far CVV must survive: {out}"
        );
        assert_eq!(kinds, vec![ScrubKind::CardNumber]);
        // 5 digits next to the keyword: not a CVV, untouched.
        let (out, kinds) = scrub_text(&format!("thẻ {VISA} cvv 12345"));
        assert_eq!(out, format!("thẻ [REDACTED:card_number] cvv 12345"));
        assert_eq!(kinds, vec![ScrubKind::CardNumber]);
    }

    #[test]
    fn scrub_is_idempotent() {
        let text = format!(
            "thẻ {VISA} hết hạn 12/28 cvv 123, master {MASTERCARD} hết hạn 01/2030"
        );
        let (once, kinds_once) = scrub_text(&text);
        assert_eq!(
            kinds_once,
            vec![
                ScrubKind::CardNumber,
                ScrubKind::CardExpiry,
                ScrubKind::CardCvv
            ]
        );
        assert!(!once.contains(VISA));
        assert!(!once.contains(MASTERCARD));
        let (twice, kinds_twice) = scrub_text(&once);
        assert_eq!(twice, once, "second scrub must change nothing");
        assert!(kinds_twice.is_empty(), "second scrub must find nothing");
    }

    #[test]
    fn kinds_reported_once_in_order_of_appearance() {
        // Expiry first, card second, CVV third — kinds follow the
        // text, not the enum order.
        let (out, kinds) = scrub_text(&format!(
            "hết hạn 12/28 của thẻ {VISA} cvv 123"
        ));
        assert_eq!(
            out,
            "hết hạn [REDACTED:card_expiry] của thẻ [REDACTED:card_number] cvv [REDACTED:card_cvv]"
        );
        assert_eq!(
            kinds,
            vec![
                ScrubKind::CardExpiry,
                ScrubKind::CardNumber,
                ScrubKind::CardCvv
            ]
        );
        // Markers carry the exact labels from the design.
        assert_eq!(ScrubKind::CardNumber.label(), "card_number");
        assert_eq!(ScrubKind::CardExpiry.label(), "card_expiry");
        assert_eq!(ScrubKind::CardCvv.label(), "card_cvv");
        assert_eq!(ScrubKind::CardNumber.marker(), "[REDACTED:card_number]");
        assert_eq!(ScrubKind::CardExpiry.marker(), "[REDACTED:card_expiry]");
        assert_eq!(ScrubKind::CardCvv.marker(), "[REDACTED:card_cvv]");
    }

    #[test]
    fn empty_and_clean_text_pass_through() {
        let (out, kinds) = scrub_text("");
        assert_eq!(out, "");
        assert!(kinds.is_empty());
        let (out, kinds) = scrub_text("không có gì nhạy cảm ở đây");
        assert_eq!(out, "không có gì nhạy cảm ở đây");
        assert!(kinds.is_empty());
    }
}
