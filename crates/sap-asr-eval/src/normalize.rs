//! Versioned text normalization for word-error scoring.

use unicode_normalization::UnicodeNormalization;

/// Version of the normalization rules used in reports.
pub const NORMALIZATION_VERSION: &str = "2";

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

    let composed = collapse_dotted_initialisms(&text.nfkc().collect::<String>().to_lowercase());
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
}
