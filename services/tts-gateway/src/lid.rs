//! Lightweight text language detection with an explicit override.
//!
//! Detection is self-contained: no external crates, no network. Non-Latin text
//! is classified by Unicode script; Latin text is scored against compact
//! per-language stopword sets.

/// Language tags the fallback model serves as dedicated single-language
/// finetunes. These are preserved in full by [`normalize_language`] rather than
/// being truncated to their primary subtag.
const FINETUNE_LANGUAGES: &[&str] = &["es-mx-latam", "pt-br", "es-es", "pt-pt", "zh-cmn"];

/// Normalize a language tag to its canonical form.
///
/// Lowercases and trims the input, normalizes underscores to hyphens, and
/// reduces it to its primary subtag (the segment before the first `-` or `_`).
/// Finetune-style tags (`es-mx-latam`, `pt-br`, `es-es`, `pt-pt`, `zh-cmn`) are
/// preserved in full because the fallback model serves dedicated checkpoints
/// for them.
///
/// # Examples
///
/// ```
/// use tts_gateway::lid::normalize_language;
/// assert_eq!(normalize_language("en-US"), "en");
/// assert_eq!(normalize_language("pt-BR"), "pt-br");
/// assert_eq!(normalize_language("ES-MX-LATAM"), "es-mx-latam");
/// ```
#[must_use]
pub fn normalize_language(raw: &str) -> String {
    let canonical = raw.trim().to_ascii_lowercase().replace('_', "-");
    if FINETUNE_LANGUAGES.contains(&canonical.as_str()) {
        return canonical;
    }
    canonical.split('-').next().unwrap_or("").to_string()
}

/// Detect the language of `text`.
///
/// Phase 1 tallies non-Latin Unicode scripts (CJK, Hiragana/Katakana, Hangul,
/// Arabic, Hebrew, Greek, Cyrillic, Devanagari) and returns the dominant
/// script's language. Phase 2 scores Latin text against per-language stopword
/// sets. Returns `None` when no script is present and no language scores
/// positively.
#[must_use]
pub fn detect(text: &str) -> Option<String> {
    if let Some(script_lang) = detect_script(text) {
        return Some(script_lang);
    }
    detect_latin(text)
}

/// Resolve the language for `text`, preferring `override_lang` when present.
///
/// An explicit override wins and skips detection entirely (its value is
/// normalized). When the override is absent, or normalizes to an empty string,
/// detection runs on `text`.
#[must_use]
pub fn resolve_language(text: &str, override_lang: Option<&str>) -> Option<String> {
    if let Some(raw) = override_lang {
        let normalized = normalize_language(raw);
        if !normalized.is_empty() {
            return Some(normalized);
        }
    }
    detect(text)
}

/// Tally non-Latin Unicode scripts and return the dominant one's language.
fn detect_script(text: &str) -> Option<String> {
    let mut zh = 0usize;
    let mut ja = 0usize;
    let mut ko = 0usize;
    let mut ar = 0usize;
    let mut he = 0usize;
    let mut el = 0usize;
    let mut ru = 0usize;
    let mut hi = 0usize;

    for ch in text.chars() {
        match ch {
            '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' | '\u{F900}'..='\u{FAFF}' => zh += 1,
            '\u{3040}'..='\u{30FF}' => ja += 1, // Hiragana + Katakana
            '\u{AC00}'..='\u{D7AF}' | '\u{1100}'..='\u{11FF}' => ko += 1,
            '\u{0600}'..='\u{06FF}' | '\u{0750}'..='\u{077F}' => ar += 1,
            '\u{0590}'..='\u{05FF}' => he += 1,
            '\u{0370}'..='\u{03FF}' | '\u{1F00}'..='\u{1FFF}' => el += 1,
            '\u{0400}'..='\u{04FF}' | '\u{0500}'..='\u{052F}' => ru += 1,
            '\u{0900}'..='\u{097F}' => hi += 1,
            _ => {}
        }
    }

    let scores = [
        (zh, "zh"),
        (ja, "ja"),
        (ko, "ko"),
        (ar, "ar"),
        (he, "he"),
        (el, "el"),
        (ru, "ru"),
        (hi, "hi"),
    ];
    let (best_count, best_lang) = scores.iter().copied().max_by_key(|&(count, _)| count)?;
    if best_count > 0 {
        Some(best_lang.to_string())
    } else {
        None
    }
}

/// Languages scored for Latin text.
const LATIN_LANGUAGES: &[&str] = &[
    "en", "es", "fr", "de", "pt", "it", "nl", "pl", "sv", "no", "da", "fi", "tr", "ms", "sw",
];

/// Compact per-language stopword sets used to score Latin text.
fn latin_stopwords(lang: &str) -> &'static [&'static str] {
    match lang {
        "en" => &[
            "the", "and", "is", "are", "of", "to", "in", "you", "this", "that", "hello", "how",
            "what", "for", "with", "have",
        ],
        "es" => &[
            "el", "la", "los", "las", "de", "y", "es", "en", "un", "una", "que", "por", "para",
            "hola", "con", "como",
        ],
        "fr" => &[
            "le", "la", "les", "des", "de", "et", "est", "en", "un", "une", "que", "pour",
            "bonjour", "vous", "avec", "dans", "tout", "monde",
        ],
        "de" => &[
            "der", "die", "das", "und", "ist", "in", "ein", "eine", "nicht", "mit", "für", "hallo",
            "wie", "was", "ich", "du", "sie",
        ],
        "pt" => &[
            "o", "a", "os", "as", "de", "e", "em", "um", "uma", "que", "para", "ola", "como",
            "com", "voce", "nao",
        ],
        "it" => &[
            "il", "la", "le", "di", "e", "in", "un", "una", "che", "per", "ciao", "come", "con",
            "sei", "non",
        ],
        "nl" => &[
            "de", "het", "een", "en", "is", "in", "niet", "met", "voor", "hallo", "hoe", "wat",
            "ik", "je", "dit",
        ],
        "pl" => &[
            "i", "w", "na", "do", "jest", "to", "nie", "jak", "co", "dla", "czesc", "dzien",
        ],
        "sv" => &[
            "och", "det", "ar", "i", "en", "ett", "inte", "med", "for", "hej", "hur", "vad", "jag",
            "du",
        ],
        "no" => &[
            "og", "det", "er", "i", "en", "et", "ikke", "med", "for", "hei", "hvordan", "hva",
            "jeg", "du",
        ],
        "da" => &[
            "og", "det", "er", "i", "en", "et", "ikke", "med", "for", "hej", "hvordan", "hvad",
            "jeg", "du",
        ],
        "fi" => &[
            "ja", "on", "ei", "se", "mita", "miten", "hei", "sina", "mina", "etta", "olla", "tama",
        ],
        "tr" => &[
            "ve", "bir", "bu", "degil", "icin", "merhaba", "nasil", "ne", "ben", "sen", "ile",
        ],
        "ms" => &[
            "dan",
            "yang",
            "adalah",
            "ini",
            "itu",
            "tidak",
            "untuk",
            "apa",
            "bagaimana",
            "saya",
            "awak",
        ],
        "sw" => &[
            "na", "ni", "ya", "si", "kwa", "hello", "habari", "jinsi", "nini", "mimi", "wewe",
        ],
        _ => &[],
    }
}

/// Score Latin text against per-language stopword sets and return the best match.
fn detect_latin(text: &str) -> Option<String> {
    let words: Vec<String> = text
        .to_lowercase()
        .split(|c: char| !c.is_alphabetic())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();

    let mut best: Option<(usize, &str)> = None;
    for lang in LATIN_LANGUAGES {
        let stopwords = latin_stopwords(lang);
        let score = words
            .iter()
            .filter(|w| stopwords.contains(&w.as_str()))
            .count();
        if score > 0 && best.is_none_or(|(s, _)| score > s) {
            best = Some((score, lang));
        }
    }
    best.map(|(_, lang)| lang.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_takes_primary_subtag() {
        assert_eq!(normalize_language("en-US"), "en");
        assert_eq!(normalize_language("ZH_cn"), "zh");
        assert_eq!(normalize_language("  fr-CA  "), "fr");
    }

    #[test]
    fn normalize_preserves_finetunes() {
        assert_eq!(normalize_language("pt-BR"), "pt-br");
        assert_eq!(normalize_language("ES-MX-LATAM"), "es-mx-latam");
        assert_eq!(normalize_language("zh-cmn"), "zh-cmn");
        assert_eq!(normalize_language("es-es"), "es-es");
        assert_eq!(normalize_language("pt-pt"), "pt-pt");
    }

    #[test]
    fn normalize_empty_is_empty() {
        assert_eq!(normalize_language(""), "");
        assert_eq!(normalize_language("   "), "");
    }

    #[test]
    fn detect_english() {
        assert_eq!(detect("Hello, how are you today?"), Some("en".into()));
    }

    #[test]
    fn detect_chinese() {
        assert_eq!(detect("你好，世界"), Some("zh".into()));
    }

    #[test]
    fn detect_russian() {
        assert_eq!(detect("Привет мир"), Some("ru".into()));
    }

    #[test]
    fn detect_arabic() {
        assert_eq!(detect("مرحبا بالعالم"), Some("ar".into()));
    }

    #[test]
    fn detect_japanese() {
        assert_eq!(detect("こんにちは"), Some("ja".into()));
    }

    #[test]
    fn detect_korean() {
        assert_eq!(detect("안녕하세요"), Some("ko".into()));
    }

    #[test]
    fn detect_french() {
        assert_eq!(detect("Bonjour tout le monde"), Some("fr".into()));
    }

    #[test]
    fn resolve_override_wins_over_detection() {
        assert_eq!(
            resolve_language("Bonjour tout le monde", Some("ar")),
            Some("ar".into())
        );
    }

    #[test]
    fn resolve_override_normalized() {
        assert_eq!(
            resolve_language("Hello there", Some("EN-US")),
            Some("en".into())
        );
    }

    #[test]
    fn resolve_empty_override_falls_back_to_detection() {
        assert_eq!(
            resolve_language("Hello, how are you?", Some("")),
            Some("en".into())
        );
    }

    #[test]
    fn detect_empty_returns_none() {
        assert_eq!(detect(""), None);
        assert_eq!(detect("   "), None);
        assert_eq!(detect("12345 !!!"), None);
    }
}
