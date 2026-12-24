//! Versioned text normalization for word-error scoring.

use unicode_normalization::UnicodeNormalization;

/// Version of the normalization rules used in reports.
pub const NORMALIZATION_VERSION: &str = "1";

/// Normalizes text into comparable word tokens.
///
/// Unicode is composed and lowercased before punctuation is replaced by spaces.
/// Apostrophes join the surrounding letters. English folds diacritics; other languages
/// retain them.
#[must_use]
pub fn normalize(text: &str, language: &str) -> Vec<String> {
    let language = language
        .split(['-', '_'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let fold_diacritics = language == "en";

    let composed: String = text.nfkc().collect::<String>().to_lowercase();
    if fold_diacritics {
        let mut tokens = Vec::new();
        let mut current = String::new();
        for character in composed.nfd() {
            if unicode_normalization::char::is_combining_mark(character) {
                continue;
            }
            if character.is_alphanumeric() {
                current.push(character);
            } else if is_apostrophe(character) {
                // Joining keeps "don't" and "dont" comparable.
            } else if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        }
        if !current.is_empty() {
            tokens.push(current);
        }
        return tokens;
    }

    let mut tokens = Vec::new();
    let mut current = String::new();
    for character in composed.chars() {
        if character.is_alphanumeric() || unicode_normalization::char::is_combining_mark(character)
        {
            current.push(character);
        } else if is_apostrophe(character) {
            // Joining keeps "l'école" as one token without introducing a space.
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn is_apostrophe(character: char) -> bool {
    matches!(character, '\'' | '\u{2019}' | '\u{02bc}')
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
}
