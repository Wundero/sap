//! Validation and model-support metadata for expected language lists.

/// Maximum number of language codes accepted in `expected_languages`.
pub const MAX_EXPECTED_LANGUAGES: usize = 100;

/// Maximum characters accepted for one language code.
pub const MAX_LANGUAGE_CODE_CHARS: usize = 32;

/// Canonical ISO 639-1/BCP 47 primary subtags understood by the supported models.
///
/// This is the union of the Whisper, Qwen3, Parakeet, and Cohere code sets plus
/// the writing-system table carried by the pinned `transcribe-cpp` fork.
pub const KNOWN_LANGUAGE_CODES: &[&str] = &[
    "af", "am", "ar", "as", "az", "ba", "be", "bg", "bn", "bo", "br", "bs", "ca", "ceb", "ckb",
    "co", "cs", "cy", "da", "de", "dv", "el", "en", "eo", "es", "et", "eu", "fa", "fi", "fo", "fr",
    "fy", "ga", "gd", "gl", "gu", "ha", "haw", "he", "hi", "hr", "ht", "hu", "hy", "id", "ig",
    "is", "it", "ja", "jv", "ka", "kk", "km", "kn", "ko", "ku", "ky", "la", "lb", "ln", "lo", "lt",
    "lv", "mg", "mi", "mk", "ml", "mn", "mr", "ms", "mt", "my", "ne", "nl", "nn", "no", "ny", "oc",
    "or", "pa", "pl", "ps", "pt", "ro", "ru", "sa", "sd", "si", "sk", "sl", "sn", "so", "sq", "sr",
    "su", "sv", "sw", "ta", "te", "tg", "th", "ti", "tk", "tl", "tr", "tt", "ug", "uk", "ur", "uz",
    "vi", "wo", "xh", "yi", "yo", "yue", "zh", "zu",
];

fn canonical_primary(raw: &str) -> Option<String> {
    let normalized = raw.trim().to_ascii_lowercase().replace('_', "-");
    let primary = normalized.split('-').next().unwrap_or_default();
    let canonical = match primary {
        "cmn" => "zh",
        "fil" => "tl",
        "in" => "id",
        "iw" => "he",
        "ji" => "yi",
        "jw" => "jv",
        "nb" => "no",
        other => other,
    };
    (!canonical.is_empty()).then(|| canonical.to_owned())
}

fn format_is_valid(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && trimmed.len() <= MAX_LANGUAGE_CODE_CHARS
        && trimmed
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_alphanumeric())
        && trimmed
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
}

/// Validates an optional `expected_languages` list.
///
/// # Errors
///
/// Returns a clear message naming the invalid or unknown code, or the list limit.
pub fn validate_expected_languages(languages: Option<&[String]>) -> Result<(), String> {
    let Some(languages) = languages else {
        return Ok(());
    };
    if languages.is_empty() {
        return Err("expected_languages must contain at least one language code".into());
    }
    if languages.len() > MAX_EXPECTED_LANGUAGES {
        return Err(format!(
            "expected_languages must contain at most {MAX_EXPECTED_LANGUAGES} entries"
        ));
    }
    for raw in languages {
        let trimmed = raw.trim();
        if trimmed.len() > MAX_LANGUAGE_CODE_CHARS {
            return Err(format!(
                "expected_languages code exceeds {MAX_LANGUAGE_CODE_CHARS} characters"
            ));
        }
        if !format_is_valid(trimmed) {
            return Err(format!(
                "invalid language code '{trimmed}' in expected_languages; expected a BCP 47 tag such as en or es-MX"
            ));
        }
        let Some(primary) = canonical_primary(trimmed) else {
            return Err(format!(
                "invalid language code '{trimmed}' in expected_languages"
            ));
        };
        if !KNOWN_LANGUAGE_CODES.contains(&primary.as_str()) {
            return Err(format!(
                "unknown language code '{trimmed}' in expected_languages; use a known ISO 639-1 or BCP 47 code"
            ));
        }
    }
    Ok(())
}
