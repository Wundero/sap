//! Versioned text normalization and language scoring profiles.

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

/// Version of the normalization rules used in reports.
pub const NORMALIZATION_VERSION: &str = "3";

/// Unit used to score a language.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScoringUnit {
    /// Space-separated word tokens.
    #[default]
    Word,
    /// Individually scored characters for languages written without spaces.
    Character,
}

impl ScoringUnit {
    /// Human-readable singular label used in reports.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Word => "word",
            Self::Character => "character",
        }
    }
}

/// Returns the lower-case primary language subtag of a BCP 47-style tag.
#[must_use]
pub fn base_language(language: &str) -> String {
    language
        .split(['-', '_'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// Compares two language tags after normalizing aliases and region suffixes.
#[must_use]
pub fn same_language(left: &str, right: &str) -> bool {
    let left = base_language(left);
    let right = base_language(right);
    left == right
        || matches!(
            (left.as_str(), right.as_str()),
            ("zh", "cmn") | ("cmn", "zh") | ("fil", "tl") | ("tl", "fil")
        )
}

/// Returns whether a language is scored by word or character tokens.
#[must_use]
pub fn scoring_unit(language: &str) -> ScoringUnit {
    match base_language(language).as_str() {
        "zh" | "cmn" | "yue" | "ja" | "th" | "lo" | "km" | "my" | "bo" => ScoringUnit::Character,
        _ => ScoringUnit::Word,
    }
}

/// Normalizes text into comparable word or character tokens.
///
/// Unicode is composed and lowercased before punctuation is replaced by spaces.
/// Apostrophes join surrounding letters. Languages written without spaces are
/// tokenized per character. Language-specific rules fold or retain diacritics and
/// normalize common script variants; unknown languages use the generic profile.
#[must_use]
pub fn normalize(text: &str, language: &str) -> Vec<String> {
    let base = base_language(language);
    let composed = collapse_dotted_initialisms(&text.nfkc().collect::<String>().to_lowercase());
    let processed = apply_language_rules(&composed, &base);
    if scoring_unit(&base) == ScoringUnit::Character {
        character_tokens(&processed)
    } else {
        word_tokens(&processed)
    }
}

/// Normalizes code-switched text without a single language tag.
///
/// Spaced scripts become word tokens while scripts written without spaces
/// (CJK, Thai, Lao, Khmer, Myanmar, Tibetan) become character tokens, matching
/// how mixed-language reference segments are tokenized.
#[must_use]
pub fn normalize_mixed(text: &str) -> Vec<String> {
    let composed = collapse_dotted_initialisms(&text.nfkc().collect::<String>().to_lowercase());
    mixed_tokens(&composed)
}

/// Normalizes code-switched text with the combined rules of its reference languages.
///
/// Reference segments use their own language rules, so the hypothesis applies the
/// union of those rules to keep both sides comparable across diacritic folding and
/// script variants.
#[must_use]
pub fn normalize_mixed_for_languages(text: &str, languages: &[String]) -> Vec<String> {
    let composed = collapse_dotted_initialisms(&text.nfkc().collect::<String>().to_lowercase());
    let mut rules: Vec<String> = languages
        .iter()
        .map(|language| base_language(language))
        .collect();
    rules.sort();
    rules.dedup();
    let processed = rules.iter().fold(composed, |text, language| {
        apply_language_rules(&text, language)
    });
    mixed_tokens(&processed)
}

fn apply_language_rules(text: &str, language: &str) -> String {
    match language {
        "en" => strip_combining(text),
        "de" => text
            .replace('ß', "ss")
            .replace('ä', "ae")
            .replace('ö', "oe")
            .replace('ü', "ue"),
        "el" => strip_combining(text).replace('ς', "σ"),
        "tr" => text.replace('\u{0307}', ""),
        "ru" => text.replace('ё', "е"),
        "ar" => strip_combining(text)
            .chars()
            .map(|character| match character {
                'أ' | 'إ' | 'آ' | 'ٱ' => 'ا',
                'ة' => 'ه',
                'ى' => 'ي',
                other => other,
            })
            .collect(),
        "fa" => strip_combining(&text.replace('\u{200c}', ""))
            .chars()
            .map(|character| match character {
                'أ' | 'إ' | 'آ' | 'ٱ' => 'ا',
                'ة' => 'ه',
                'ي' | 'ى' | 'ی' => 'ی',
                'ك' | 'ک' => 'ک',
                other => other,
            })
            .collect(),
        _ => text.to_owned(),
    }
}

fn strip_combining(text: &str) -> String {
    text.nfd()
        .filter(|character| !unicode_normalization::char::is_combining_mark(*character))
        .collect()
}

fn collapse_dotted_initialisms(text: &str) -> String {
    let characters: Vec<char> = text.chars().collect();
    let mut output = String::with_capacity(text.len());
    let mut index = 0;
    while index < characters.len() {
        if characters[index].is_alphabetic() && characters.get(index + 1) == Some(&'.') {
            let mut cursor = index;
            let mut letters = 0;
            while cursor + 1 < characters.len()
                && characters[cursor].is_alphabetic()
                && characters[cursor + 1] == '.'
            {
                letters += 1;
                cursor += 2;
            }
            if letters >= 2 {
                for letter in (index..cursor).step_by(2) {
                    output.push(characters[letter]);
                }
                index = cursor;
                continue;
            }
        }
        output.push(characters[index]);
        index += 1;
    }
    output
}

fn is_apostrophe(character: char) -> bool {
    matches!(character, '\'' | '\u{2019}' | '\u{02bc}')
}

fn word_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for character in text.chars() {
        if character.is_alphanumeric() || unicode_normalization::char::is_combining_mark(character)
        {
            current.push(character);
        } else if is_apostrophe(character) {
            // Joining keeps "don't" and "l'école" comparable without a space.
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn character_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for character in text.chars() {
        if character.is_alphanumeric() {
            tokens.push(character.to_string());
        } else if unicode_normalization::char::is_combining_mark(character)
            && let Some(last) = tokens.last_mut()
        {
            last.push(character);
        }
    }
    tokens
}

fn is_character_scored_script(character: char) -> bool {
    matches!(
        u32::from(character),
        0x0E00..=0x0E7F
            | 0x0E80..=0x0EFF
            | 0x0F00..=0x0FFF
            | 0x1000..=0x109F
            | 0x1780..=0x17FF
            | 0x3040..=0x30FF
            | 0x3100..=0x312F
            | 0x31A0..=0x31BF
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0xFF66..=0xFF9F
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2EBEF
            | 0x2F800..=0x2FA1F
            | 0x30000..=0x323AF
    )
}

fn mixed_tokens(text: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    for character in text.chars() {
        if is_character_scored_script(character) {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            if character.is_alphanumeric() {
                tokens.push(character.to_string());
            } else if unicode_normalization::char::is_combining_mark(character)
                && let Some(last) = tokens.last_mut()
            {
                last.push(character);
            }
        } else if character.is_alphanumeric()
            || unicode_normalization::char::is_combining_mark(character)
        {
            current.push(character);
        } else if is_apostrophe(character) {
            // Joining keeps "don't" and "l'école" comparable without a space.
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_folds_diacritics_and_joins_apostrophes() {
        assert_eq!(
            normalize("Café, don't STOP!", "en"),
            vec!["cafe", "dont", "stop"]
        );
        assert_eq!(normalize("naïve", "en"), vec!["naive"]);
        assert_eq!(
            normalize("The U.N. and U.S. e.g. examples.", "en"),
            vec!["the", "un", "and", "us", "eg", "examples"]
        );
    }

    #[test]
    fn french_keeps_diacritics_and_elisions_together() {
        assert_eq!(
            normalize("L'école, s'il vous plaît.", "fr"),
            vec!["lécole", "sil", "vous", "plaît"]
        );
    }

    #[test]
    fn spanish_keeps_diacritics_and_drops_inverted_punctuation() {
        assert_eq!(normalize("¿Sí, mañana?", "es-MX"), vec!["sí", "mañana"]);
    }

    #[test]
    fn unknown_languages_keep_diacritics() {
        assert_eq!(normalize("Köşk", "tr"), vec!["köşk"]);
    }

    #[test]
    fn german_expands_eszett_and_umlauts() {
        assert_eq!(
            normalize("Straße, Mädchen und Öl?", "de-DE"),
            vec!["strasse", "maedchen", "und", "oel"]
        );
    }

    #[test]
    fn greek_strips_tonos_and_normalizes_final_sigma() {
        assert_eq!(
            normalize("Καλημέρα, κόσμος!", "el"),
            vec!["καλημερα", "κοσμοσ"]
        );
    }

    #[test]
    fn russian_folds_yo() {
        assert_eq!(normalize("Ёлка, ещё.", "ru"), vec!["елка", "еще"]);
    }

    #[test]
    fn arabic_and_persian_normalize_letters_and_diacritics() {
        assert_eq!(normalize("أَهْلًا، وَسَهْلًا", "ar"), vec!["اهلا", "وسهلا"]);
        assert_eq!(normalize("می‌خواهم كتاب", "fa"), vec!["میخواهم", "کتاب"]);
    }

    #[test]
    fn turkish_lowercases_dotted_i_without_combining_mark() {
        assert_eq!(
            normalize("İstanbul, güzel!", "tr"),
            vec!["istanbul", "güzel"]
        );
    }

    #[test]
    fn hindi_keeps_combining_marks_and_drops_danda() {
        assert_eq!(normalize("नमस्ते दुनिया।", "hi"), vec!["नमस्ते", "दुनिया"]);
    }

    #[test]
    fn korean_scores_by_words() {
        assert_eq!(
            normalize("안녕하세요 세계", "ko"),
            vec!["안녕하세요", "세계"]
        );
    }

    #[test]
    fn languages_without_spaces_score_by_character() {
        assert_eq!(
            normalize("你好，世界！", "zh-CN"),
            vec!["你", "好", "世", "界"]
        );
        assert_eq!(
            normalize("你好，世界！", "yue"),
            vec!["你", "好", "世", "界"]
        );
        assert_eq!(
            normalize("こんにちは、世界！", "ja"),
            vec!["こ", "ん", "に", "ち", "は", "世", "界"]
        );
        assert_eq!(normalize("ไทย", "th"), vec!["ไ", "ท", "ย"]);
    }

    #[test]
    fn every_supported_language_has_a_normalization_profile() {
        let samples: [(&str, &str, Vec<&str>); 39] = [
            ("en", "Hello, world!", vec!["hello", "world"]),
            ("fr", "Bonjour le monde !", vec!["bonjour", "le", "monde"]),
            ("es", "¡Hola, mundo!", vec!["hola", "mundo"]),
            ("de", "Hallo, Welt!", vec!["hallo", "welt"]),
            ("it", "Ciao, mondo!", vec!["ciao", "mondo"]),
            ("pt", "Olá, mundo!", vec!["olá", "mundo"]),
            ("nl", "Hallo, wereld!", vec!["hallo", "wereld"]),
            ("pl", "Witaj, świecie!", vec!["witaj", "świecie"]),
            ("ru", "Привет, мир!", vec!["привет", "мир"]),
            ("sv", "Hej, världen!", vec!["hej", "världen"]),
            ("da", "Hej, verden!", vec!["hej", "verden"]),
            ("fi", "Hei, maailma!", vec!["hei", "maailma"]),
            ("cs", "Ahoj, světe!", vec!["ahoj", "světe"]),
            ("el", "Γεια σου, κόσμε!", vec!["γεια", "σου", "κοσμε"]),
            ("hu", "Helló, világ!", vec!["helló", "világ"]),
            ("ro", "Salut, lume!", vec!["salut", "lume"]),
            ("zh", "你好，世界！", vec!["你", "好", "世", "界"]),
            ("yue", "你好，世界！", vec!["你", "好", "世", "界"]),
            (
                "ja",
                "こんにちは、世界！",
                vec!["こ", "ん", "に", "ち", "は", "世", "界"],
            ),
            ("ko", "안녕하세요 세계", vec!["안녕하세요", "세계"]),
            ("hi", "नमस्ते दुनिया", vec!["नमस्ते", "दुनिया"]),
            ("ar", "مرحبا بالعالم", vec!["مرحبا", "بالعالم"]),
            ("tr", "Merhaba dünya!", vec!["merhaba", "dünya"]),
            (
                "vi",
                "Xin chào thế giới!",
                vec!["xin", "chào", "thế", "giới"],
            ),
            (
                "th",
                "สวัสดีชาวโลก",
                vec!["ส", "ว", "ั", "ส", "ด", "ี", "ช", "า", "ว", "โ", "ล", "ก"],
            ),
            ("id", "Halo dunia!", vec!["halo", "dunia"]),
            ("ms", "Helo dunia!", vec!["helo", "dunia"]),
            ("fil", "Kumusta, mundo!", vec!["kumusta", "mundo"]),
            ("fa", "سلام دنیا", vec!["سلام", "دنیا"]),
            ("mk", "Здраво, свету!", vec!["здраво", "свету"]),
            ("bg", "Здравей, свят!", vec!["здравей", "свят"]),
            ("hr", "Bok, svijete!", vec!["bok", "svijete"]),
            ("et", "Tere, maailm!", vec!["tere", "maailm"]),
            ("lv", "Sveika, pasaule!", vec!["sveika", "pasaule"]),
            ("lt", "Labas, pasauli!", vec!["labas", "pasauli"]),
            ("mt", "Bongu, dinja!", vec!["bongu", "dinja"]),
            ("sk", "Ahoj, svet!", vec!["ahoj", "svet"]),
            ("sl", "Pozdravljen, svet!", vec!["pozdravljen", "svet"]),
            ("uk", "Привіт, світе!", vec!["привіт", "світе"]),
        ];
        for (language, text, expected) in samples {
            assert_eq!(normalize(text, language), expected, "{language}");
        }
    }
}
