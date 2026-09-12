//! Tiered model routing: select primary vs fallback, or hard-error.

pub use crate::voices::Tier;

/// Languages covered by the primary tier (Qwen3-TTS CustomVoice set).
pub const PRIMARY_LANGUAGES: &[&str] =
    &["en", "zh", "ja", "ko", "de", "fr", "ru", "pt", "es", "it"];

/// Languages covered by the fallback tier (Chatterbox set).
pub const FALLBACK_LANGUAGES: &[&str] = &[
    "ar", "da", "de", "el", "en", "es", "fi", "fr", "he", "hi", "it", "ja", "ko", "ms", "nl", "no",
    "pl", "pt", "ru", "sv", "sw", "tr", "zh",
];

/// Error returned when neither tier covers a language.
#[derive(Debug, thiserror::Error)]
pub enum RouteError {
    /// The language is unsupported by both configured model tiers.
    #[error("language not supported by either configured model: {0}")]
    UnsupportedLanguage(String),
}

/// Select the model tier for `language`.
///
/// Primary wins on overlap. The input is normalized via
/// [`crate::lid::normalize_language`]; finetune tags (e.g. `pt-br`, `zh-cmn`)
/// are matched on their primary subtag.
///
/// # Errors
///
/// Returns [`RouteError::UnsupportedLanguage`] when neither tier covers the
/// language.
pub fn select_tier(language: &str) -> Result<Tier, RouteError> {
    let normalized = crate::lid::normalize_language(language);
    let primary = normalized.split('-').next().unwrap_or(&normalized);
    if PRIMARY_LANGUAGES.contains(&primary) {
        return Ok(Tier::Primary);
    }
    if FALLBACK_LANGUAGES.contains(&primary) {
        return Ok(Tier::Fallback);
    }
    Err(RouteError::UnsupportedLanguage(language.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_languages() {
        for lang in ["en", "zh", "de", "fr", "ja", "ko", "ru", "pt", "es", "it"] {
            assert_eq!(select_tier(lang).unwrap(), Tier::Primary, "{lang}");
        }
    }

    #[test]
    fn fallback_languages() {
        for lang in ["ar", "tr", "he", "el", "hi", "ms", "nl", "sv", "sw", "da"] {
            assert_eq!(select_tier(lang).unwrap(), Tier::Fallback, "{lang}");
        }
    }

    #[test]
    fn finetune_matches_primary_subtag() {
        assert_eq!(select_tier("pt-br").unwrap(), Tier::Primary);
        assert_eq!(select_tier("zh-cmn").unwrap(), Tier::Primary);
        assert_eq!(select_tier("es-mx-latam").unwrap(), Tier::Primary);
    }

    #[test]
    fn unsupported_language_errors() {
        assert!(matches!(
            select_tier("xx"),
            Err(RouteError::UnsupportedLanguage(_))
        ));
        assert!(matches!(
            select_tier("ka"),
            Err(RouteError::UnsupportedLanguage(_))
        ));
    }
}
