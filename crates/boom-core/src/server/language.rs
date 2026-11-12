/// Language detection and resolution for multilingual bot replies.
///
/// Three-layer approach:
/// 1. **Inherent Multilingual Attention**: The LLM's tokenizer (BPE) and attention
///    mechanism naturally detect the input language distribution. No code needed —
///    the model does this inherently via next-token prediction.
/// 2. **Language Preservation Directive**: The system prompt carries an explicit
///    routing rule (see [`language_directive`]). The bot MUST reply in the user's
///    language and never translate to English unprompted.
/// 3. **Metadata Fallback**: When the message text is too short or ambiguous
///    (numbers, emojis only), fall back to the platform's `language_code`
///    (e.g. Telegram's `from.language_code`).

/// ISO 639-1 language names for prompt construction.
const LANGUAGE_NAMES: &[(&str, &str)] = &[
    ("vi", "Vietnamese"),
    ("en", "English"),
    ("zh", "Chinese"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("fr", "French"),
    ("de", "German"),
    ("es", "Spanish"),
    ("pt", "Portuguese"),
    ("ru", "Russian"),
    ("th", "Thai"),
    ("id", "Indonesian"),
    ("ms", "Malay"),
];

/// Distinctively Vietnamese whole words whose letters carry only
/// SHARED Latin marks (or none), so the character-level rules cannot
/// claim them: "chào", "không", "gì"… None of these is a word in
/// fr/de/es/pt, so a whole-token match is high-precision. (Carefully
/// excludes collisions like "là", which is also a French word.)
const VI_WORDS: &[&str] = &[
    "chào", "không", "này", "gì", "nhé", "vâng", "mà", "thì", "và", "có", "cho", "sao",
];

/// Returns the English name for an ISO 639-1 code, or the code itself.
pub fn language_name(code: &str) -> &str {
    let base = code.split(['-', '_']).next().unwrap_or(code).to_lowercase();
    for (c, name) in LANGUAGE_NAMES {
        if *c == base {
            return name;
        }
    }
    Box::leak(base.into_boxed_str())
}

/// Heuristic language detection from message text.
///
/// Returns `Some(code)` when confident, `None` when the text is too short
/// or ambiguous (numbers, emojis, single words). Uses script blocks:
/// - CJK Unified Ideographs → "zh" (may be ja/ko, refined by metadata)
/// - Hiragana/Katakana → "ja"
/// - Hangul → "ko"
/// - Thai block → "th"
/// - Vietnamese-ONLY marks → "vi": the double-diacritic precomposed
///   block (U+1EA0–U+1EF9), ơ/ư, ă/đ and combining tone marks. Plain
///   single-diacritic vowels (à á â è é ê í ó ô õ ú…) are shared with
///   French/Spanish/Portuguese, so they must NOT count as Vietnamese —
///   "você" or "café" is not Vietnamese.
/// - Cyrillic → "ru"
/// - Latin scripts are then separated by characteristic-mark scoring
///   (ß → de, ñ/¿/¡ → es, ã/õ → pt, è/ê/ç clusters → fr); a language
///   must score >= 2 with a unique maximum, else the text stays
///   ambiguous.
/// - Latin without any marks → "en" only for substantial text.
///
/// This is intentionally conservative: false positives are worse than
/// falling back to metadata.
pub fn detect_language(text: &str) -> Option<String> {
    let mut cjk = 0;
    let mut hiragana_katakana = 0;
    let mut hangul = 0;
    let mut thai = 0;
    let mut vietnamese_unique = 0;
    let mut cyrillic = 0;
    let mut latin_letters = 0;
    // Characteristic-mark scores for the Latin-script languages that
    // share the same base alphabet.
    let mut score_fr = 0;
    let mut score_de = 0;
    let mut score_es = 0;
    let mut score_pt = 0;

    for ch in text.chars() {
        match ch {
            // CJK Unified Ideographs + extensions
            '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' => cjk += 1,
            // Hiragana + Katakana
            '\u{3040}'..='\u{309F}' | '\u{30A0}'..='\u{30FF}' => hiragana_katakana += 1,
            // Hangul syllables + jamo
            '\u{AC00}'..='\u{D7AF}' | '\u{1100}'..='\u{11FF}' => hangul += 1,
            // Thai
            '\u{0E00}'..='\u{0E7F}' => thai += 1,
            // Cyrillic
            '\u{0400}'..='\u{04FF}' => cyrillic += 1,
            // Vietnamese-only: precomposed double-diacritic block
            // (ạ ả ấ ầ … ự ỳ ỵ ỷ ỹ) — no other language uses these.
            '\u{1EA0}'..='\u{1EF9}' => vietnamese_unique += 1,
            // Vietnamese-only letters (ă/đ also exist in Romanian and
            // Croatian Latin, neither of which is a supported reply
            // language here; ơ/ư are Vietnamese-exclusive).
            'ơ' | 'Ơ' | 'ư' | 'Ư' | 'ă' | 'Ă' | 'đ' | 'Đ' => vietnamese_unique += 1,
            // Combining marks: in Latin text these are overwhelmingly
            // Vietnamese tone marks written in decomposed form.
            '\u{0300}'..='\u{036F}' => vietnamese_unique += 1,
            // --- Latin-script separation marks ---
            'ß' | 'ẞ' => score_de += 3,
            'ñ' | 'Ñ' => score_es += 3,
            '¿' | '¡' => score_es += 2,
            'ã' | 'Ã' | 'õ' | 'Õ' => score_pt += 2,
            'ä' | 'Ä' | 'ö' | 'Ö' | 'ü' | 'Ü' => score_de += 1,
            'à' | 'À' | 'è' | 'È' | 'ù' | 'Ù' | 'ë' | 'Ë' | 'ï' | 'Ï' | 'î' | 'Î' => {
                score_fr += 1
            }
            'ê' | 'Ê' | 'â' | 'Â' | 'ô' | 'Ô' => {
                score_fr += 1;
                score_pt += 1;
            }
            'ç' | 'Ç' => {
                score_fr += 1;
                score_pt += 1;
            }
            'á' | 'Á' | 'é' | 'É' | 'í' | 'Í' | 'ó' | 'Ó' | 'ú' | 'Ú' => {
                score_es += 1;
                score_pt += 1;
            }
            'a'..='z' | 'A'..='Z' => latin_letters += 1,
            _ => {}
        }
    }

    // Need enough signal to be confident
    if hiragana_katakana > 0 {
        return Some("ja".to_string());
    }
    if hangul >= 2 {
        return Some("ko".to_string());
    }
    if thai >= 2 {
        return Some("th".to_string());
    }
    if vietnamese_unique >= 1 {
        return Some("vi".to_string());
    }
    // Vietnamese function words: catches natural Vietnamese written
    // with only shared marks ("Xin chào", "Không sao") before the
    // Latin-language scoring below can claim its vowels.
    let has_vi_word = text
        .to_lowercase()
        .split(|c: char| !c.is_alphabetic())
        .any(|w| VI_WORDS.contains(&w));
    if has_vi_word {
        return Some("vi".to_string());
    }
    if cyrillic >= 3 {
        return Some("ru".to_string());
    }
    // CJK without kana is likely Chinese (could be refined by metadata)
    if cjk >= 2 {
        return Some("zh".to_string());
    }
    // Latin-script separation: the strongest characteristic-mark score
    // wins, but only when it is confident (>= 2) and unambiguous.
    let latin_scores = [
        ("fr", score_fr),
        ("de", score_de),
        ("es", score_es),
        ("pt", score_pt),
    ];
    let best = latin_scores.iter().map(|(_, s)| *s).max().unwrap_or(0);
    if best >= 2 {
        let winners: Vec<&str> = latin_scores
            .iter()
            .filter(|(_, s)| *s == best)
            .map(|(c, _)| *c)
            .collect();
        if winners.len() == 1 {
            return Some(winners[0].to_string());
        }
    }
    // Pure Latin without diacritics: ambiguous (en/fr/de/...)
    // Require substantial text before guessing English
    if latin_letters >= 20 && cjk == 0 && hiragana_katakana == 0 {
        return Some("en".to_string());
    }
    None
}

/// Resolve the reply language: text detection first, platform metadata as fallback.
///
/// Returns the ISO 639-1 code to reply in, or `None` if neither source
/// provides a confident answer (bot then uses its default behavior).
pub fn resolve_language(text: &str, metadata_code: Option<&str>) -> Option<String> {
    // Layer 1+2: detect from text (LLM also does this inherently)
    if let Some(code) = detect_language(text) {
        return Some(code);
    }
    // Layer 3: fallback to platform metadata (e.g. Telegram language_code)
    // for short/ambiguous messages (numbers, emojis, "ok", "👍")
    if let Some(code) = metadata_code {
        let base = code.split(['-', '_']).next().unwrap_or(code).to_lowercase();
        if !base.is_empty() && base.len() == 2 {
            return Some(base);
        }
    }
    None
}

/// Build the Language Preservation Directive for the system prompt.
///
/// This is Layer 2 of the multilingual stack: an explicit routing rule that
/// prevents the bot from translating to English unprompted.
pub fn language_directive(resolved: Option<&str>) -> String {
    match resolved {
        Some(code) => {
            let name = language_name(code);
            format!(
                "LANGUAGE RULE (strict): The user is communicating in {name}. \
                You MUST reply entirely in {name}. \
                Do NOT translate to English or any other language unless the user explicitly asks for a translation. \
                If the user's message mixes languages, reply in the dominant one."
            )
        }
        None => {
            "LANGUAGE RULE (strict): Detect the language the user is writing in \
            and ALWAYS reply in that same language. \
            Do NOT translate to English or any other language unless the user explicitly asks for a translation."
                .to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_vietnamese_diacritics() {
        assert_eq!(detect_language("Xin chào bạn"), Some("vi".to_string()));
        assert_eq!(detect_language("Cảm ơn nhiều"), Some("vi".to_string()));
    }

    #[test]
    fn detects_japanese_kana() {
        assert_eq!(detect_language("こんにちは"), Some("ja".to_string()));
    }

    #[test]
    fn detects_chinese() {
        assert_eq!(detect_language("你好世界"), Some("zh".to_string()));
    }

    #[test]
    fn detects_korean() {
        assert_eq!(detect_language("안녕하세요"), Some("ko".to_string()));
    }

    #[test]
    fn detects_portuguese_not_vietnamese() {
        // ê/ã/á are shared marks: the old heuristic called this
        // Vietnamese. ã (pt +2) and the shared vowels make pt win.
        assert_eq!(
            detect_language("Você não está bem hoje"),
            Some("pt".to_string())
        );
    }

    #[test]
    fn detects_spanish_strong_marks() {
        // ¿ (es +2) plus shared acute vowels.
        assert_eq!(
            detect_language("¿Cómo estás hoy? Muy bien, gracias"),
            Some("es".to_string())
        );
    }

    #[test]
    fn detects_german_strong_marks() {
        // ß (de +3) plus ü.
        assert_eq!(
            detect_language("Grüße aus München, wie geht es dir?"),
            Some("de".to_string())
        );
    }

    #[test]
    fn detects_french_mark_cluster() {
        // è/à are fr-only marks; ê/ô/ç are shared with pt but the
        // fr-only marks tip the unique maximum to fr.
        assert_eq!(
            detect_language("La fenêtre est à côté de l'hôtel, très bien"),
            Some("fr".to_string())
        );
    }

    #[test]
    fn vietnamese_function_words_still_detect() {
        // Only shared marks (à, ô) — the function-word signal claims it.
        assert_eq!(detect_language("Xin chào"), Some("vi".to_string()));
        assert_eq!(detect_language("Không sao đâu"), Some("vi".to_string()));
    }

    #[test]
    fn single_shared_mark_stays_ambiguous() {
        // One é is used by fr/es/pt alike — not enough to claim any.
        assert_eq!(detect_language("Café"), None);
    }

    #[test]
    fn ambiguous_short_text_returns_none() {
        assert_eq!(detect_language("ok"), None);
        assert_eq!(detect_language("123"), None);
        assert_eq!(detect_language("👍"), None);
        assert_eq!(detect_language("hi"), None);
    }

    #[test]
    fn metadata_fallback_for_ambiguous() {
        assert_eq!(
            resolve_language("👍", Some("vi")),
            Some("vi".to_string())
        );
        assert_eq!(
            resolve_language("ok", Some("en")),
            Some("en".to_string())
        );
        // Text detection wins over metadata
        assert_eq!(
            resolve_language("Xin chào", Some("en")),
            Some("vi".to_string())
        );
        // Neither source
        assert_eq!(resolve_language("👍", None), None);
    }

    #[test]
    fn directive_mentions_language() {
        let d = language_directive(Some("vi"));
        assert!(d.contains("Vietnamese"));
        assert!(d.contains("MUST reply"));
        let d2 = language_directive(None);
        assert!(d2.contains("Detect the language"));
    }
}
