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
/// - Vietnamese diacritics (ă â đ ê ô ơ ư + tone marks) → "vi"
/// - Cyrillic → "ru"
/// - Latin without diacritics → None (ambiguous, could be en/fr/de/...)
///
/// This is intentionally conservative: false positives are worse than
/// falling back to metadata.
pub fn detect_language(text: &str) -> Option<String> {
    let mut cjk = 0;
    let mut hiragana_katakana = 0;
    let mut hangul = 0;
    let mut thai = 0;
    let mut vietnamese_diacritic = 0;
    let mut cyrillic = 0;
    let mut latin_letters = 0;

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
            // Vietnamese-specific characters: ă â đ ê ô ơ ư + all tone variants
            // à á ạ ả ã â ầ ấ ậ ẩ ẫ ă ằ ắ ặ ẳ ẵ
            // è é ẹ ẻ ẽ ê ề ế ệ ể ễ
            // ì í ị ỉ ĩ
            // ò ó ọ ỏ õ ô ồ ố ộ ổ ỗ ơ ờ ớ ợ ở ỡ
            // ù ú ụ ủ ũ ư ừ ứ ự ử ữ
            // ỳ ý ỵ ỷ ỹ
            // đ
            'ă' | 'â' | 'đ' | 'ê' | 'ô' | 'ơ' | 'ư' | 'Ă' | 'Â' | 'Đ' | 'Ê' | 'Ô' | 'Ơ' | 'Ư'
            | 'à' | 'á' | 'ạ' | 'ả' | 'ã' | 'ầ' | 'ấ' | 'ậ' | 'ẩ' | 'ẫ' | 'ằ' | 'ắ' | 'ặ' | 'ẳ' | 'ẵ'
            | 'è' | 'é' | 'ẹ' | 'ẻ' | 'ẽ' | 'ề' | 'ế' | 'ệ' | 'ể' | 'ễ'
            | 'ì' | 'í' | 'ị' | 'ỉ' | 'ĩ'
            | 'ò' | 'ó' | 'ọ' | 'ỏ' | 'õ' | 'ồ' | 'ố' | 'ộ' | 'ổ' | 'ỗ' | 'ờ' | 'ớ' | 'ợ' | 'ở' | 'ỡ'
            | 'ù' | 'ú' | 'ụ' | 'ủ' | 'ũ' | 'ừ' | 'ứ' | 'ự' | 'ử' | 'ữ'
            | 'ỳ' | 'ý' | 'ỵ' | 'ỷ' | 'ỹ'
            | 'À' | 'Á' | 'Ạ' | 'Ả' | 'Ã' | 'Ằ' | 'Ắ' | 'Ặ' | 'Ẳ' | 'Ẵ'
            | 'È' | 'É' | 'Ẹ' | 'Ẻ' | 'Ẽ' | 'Ề' | 'Ế' | 'Ệ' | 'Ể' | 'Ễ'
            | 'Ì' | 'Í' | 'Ị' | 'Ỉ' | 'Ĩ'
            | 'Ò' | 'Ó' | 'Ọ' | 'Ỏ' | 'Õ' | 'Ồ' | 'Ố' | 'Ộ' | 'Ổ' | 'Ỗ' | 'Ờ' | 'Ớ' | 'Ợ' | 'Ở' | 'Ỡ'
            | 'Ù' | 'Ú' | 'Ụ' | 'Ủ' | 'Ũ' | 'Ừ' | 'Ứ' | 'Ự' | 'Ử' | 'Ữ'
            | 'Ỳ' | 'Ý' | 'Ỵ' | 'Ỷ' | 'Ỹ' => {
                vietnamese_diacritic += 1
            }
            // Combining tone marks often used in Vietnamese
            '\u{0300}'..='\u{036F}' => vietnamese_diacritic += 1,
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
    if vietnamese_diacritic >= 1 {
        return Some("vi".to_string());
    }
    if cyrillic >= 3 {
        return Some("ru".to_string());
    }
    // CJK without kana is likely Chinese (could be refined by metadata)
    if cjk >= 2 {
        return Some("zh".to_string());
    }
    // Pure Latin without diacritics: ambiguous (en/fr/de/es/...)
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
