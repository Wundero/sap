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

/// Normalizes a known language tag to its canonical primary subtag.
///
/// Lowercases, converts underscores, takes the primary subtag, folds aliases
/// (`cmn`→`zh`, `fil`→`tl`, `in`→`id`, `iw`→`he`, `ji`→`yi`, `jw`→`jv`,
/// `nb`→`no`), and returns `None` for malformed or unknown codes. This matches
/// the pinned `transcribe-cpp` fork's `canonical()` semantics (plus `cmn`→`zh`).
#[must_use]
pub fn normalize_language_code(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if !format_is_valid(trimmed) || trimmed.len() > MAX_LANGUAGE_CODE_CHARS {
        return None;
    }
    let normalized = trimmed.to_ascii_lowercase().replace('_', "-");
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
    KNOWN_LANGUAGE_CODES
        .iter()
        .copied()
        .find(|known| *known == canonical)
}

fn format_is_valid(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && trimmed
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_alphanumeric())
        && trimmed
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
}

/// How a model family applies an expected-languages list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpectedLanguagesMode {
    /// The model restricts its own language choice to the list (Whisper, Qwen3, Cohere 2).
    Pick,
    /// The model blocks output letters from writing systems the listed languages do not use
    /// (Parakeet and Granite Speech 5 CTC).
    Script,
    /// The model ignores expected languages.
    Unsupported,
}

/// Model-family support for expected languages and its initial review threshold.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExpectedLanguagesSupport {
    /// How the family applies the list.
    pub mode: ExpectedLanguagesMode,
    /// Allowed-mass score below which the result is flagged for review.
    ///
    /// These are the upstream fork defaults, not own-corpus tuned thresholds.
    pub review_threshold: f32,
}

/// Default initial review threshold for Whisper and script-only families.
pub const DEFAULT_EXPECTED_LANGUAGES_REVIEW_THRESHOLD: f32 = 0.7;

/// Initial review threshold for Qwen3-ASR and Cohere 2.
pub const PICK_EXPECTED_LANGUAGES_REVIEW_THRESHOLD: f32 = 0.9;

/// Maps a model architecture to its expected-languages support.
#[must_use]
pub fn expected_languages_support(architecture: Option<&str>) -> ExpectedLanguagesSupport {
    let normalized = architecture.unwrap_or_default().trim().to_ascii_lowercase();
    let mut support = ExpectedLanguagesSupport {
        mode: ExpectedLanguagesMode::Unsupported,
        review_threshold: DEFAULT_EXPECTED_LANGUAGES_REVIEW_THRESHOLD,
    };
    match normalized.as_str() {
        "whisper" => support.mode = ExpectedLanguagesMode::Pick,
        "qwen3_asr" | "qwen3-asr" | "cohere_asr" | "cohere-asr" | "cohere_v2" | "cohere-v2"
        | "cohere" => {
            support.mode = ExpectedLanguagesMode::Pick;
            support.review_threshold = PICK_EXPECTED_LANGUAGES_REVIEW_THRESHOLD;
        }
        "parakeet"
        | "granite"
        | "granite_speech"
        | "granite_speech_nar"
        | "granite_speech5_ctc"
        | "granite_speech_5_ctc" => {
            support.mode = ExpectedLanguagesMode::Script;
        }
        _ => {}
    }
    support
}

/// Merges language evidence into an optional accumulator, keeping the worst score and any flag.
pub fn merge_language_evidence(
    target: &mut Option<sap_domain::LanguageEvidence>,
    source: Option<sap_domain::LanguageEvidence>,
) {
    let Some(source) = source else {
        return;
    };
    *target = Some(match target.take() {
        Some(existing) => existing.merge(source),
        None => source,
    });
}

/// Feeds a low expected-language score into the existing review flag.
///
/// #135's richer per-utterance reason/confidence fields are not on this branch; when
/// they land, map `LanguageEvidence::low_score` to its uncertain-language reason.
pub fn apply_language_review_flag(transcript: &mut sap_domain::Transcript) {
    if transcript
        .language_evidence
        .as_ref()
        .is_some_and(|evidence| evidence.low_score)
    {
        for utterance in &mut transcript.utterances {
            utterance.flagged_for_review = true;
        }
    }
}

fn validated_language_code(raw: &str) -> Result<&'static str, String> {
    let trimmed = raw.trim();
    if trimmed.len() > MAX_LANGUAGE_CODE_CHARS {
        return Err(format!(
            "expected_languages code exceeds {MAX_LANGUAGE_CODE_CHARS} characters"
        ));
    }
    if raw != trimmed || !format_is_valid(trimmed) {
        return Err(format!(
            "invalid language code '{trimmed}' in expected_languages; expected a BCP 47 tag such as en or es-MX"
        ));
    }
    let Some(primary) = normalize_language_code(trimmed) else {
        return Err(format!(
            "unknown language code '{trimmed}' in expected_languages; use a known ISO 639-1 or BCP 47 code"
        ));
    };
    Ok(primary)
}

/// Validates, normalizes, and deduplicates an `expected_languages` list while preserving order.
///
/// The returned codes are canonical primary subtags compatible with the pinned
/// `transcribe-cpp` fork's primary-subtag matching.
///
/// # Errors
///
/// Returns a clear message naming the invalid or unknown code, or the list limit.
pub fn normalize_expected_languages(languages: &[String]) -> Result<Vec<String>, String> {
    if languages.is_empty() {
        return Err("expected_languages must contain at least one language code".into());
    }
    if languages.len() > MAX_EXPECTED_LANGUAGES {
        return Err(format!(
            "expected_languages must contain at most {MAX_EXPECTED_LANGUAGES} entries"
        ));
    }
    let mut normalized: Vec<String> = Vec::with_capacity(languages.len());
    for raw in languages {
        let code = validated_language_code(raw)?;
        if !normalized.iter().any(|existing| existing == code) {
            normalized.push(code.to_owned());
        }
    }
    Ok(normalized)
}

/// Canonicalizes an already-validated language list, dropping unknown entries and duplicates.
#[must_use]
pub fn canonical_language_list(languages: &[String]) -> Vec<String> {
    let mut normalized = Vec::with_capacity(languages.len());
    for raw in languages {
        let Some(code) = normalize_language_code(raw) else {
            continue;
        };
        if !normalized.iter().any(|existing| existing == code) {
            normalized.push(code.to_owned());
        }
    }
    normalized
}

/// Validates an optional `expected_languages` list.
///
/// # Errors
///
/// Returns a clear message naming the invalid or unknown code, or the list limit.
pub fn validate_expected_languages(languages: Option<&[String]>) -> Result<(), String> {
    languages.map_or(Ok(()), |languages| {
        normalize_expected_languages(languages).map(|_| ())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_evidence_and_flags_low_score_utterances() {
        use sap_domain::{LanguageEvidence, Transcript, TranscriptStatus, Utterance};

        let mut transcript = Transcript {
            language_evidence: None,
            status: TranscriptStatus::Final,
            language: Some("en".into()),
            languages: Vec::new(),
            utterances: vec![Utterance {
                id: uuid::Uuid::new_v4(),
                start_ms: 0,
                end_ms: 100,
                text: "hello".into(),
                speaker: None,
                words: Vec::new(),
                agreement_score: None,
                confidence_score: None,
                flagged_for_review: false,
                flag_reasons: Vec::new(),
                contested_spans: Vec::new(),
                keyterms: Vec::new(),
                echo: None,
                language: None,
                language_confidence: None,
                language_source: None,
            }],
            model_provenance: Vec::new(),
            skipped_speaker_ids: Vec::new(),
            warnings: Vec::new(),
            skipped_audio_ms: 0,
            speech_disagreements: Vec::new(),
            second_check_model_ms: None,
            invented_text_removed: Default::default(),
        };
        merge_language_evidence(
            &mut transcript.language_evidence,
            Some(LanguageEvidence {
                allowed_mass: Some(0.95),
                fallback_used: false,
                low_score: false,
            }),
        );
        merge_language_evidence(
            &mut transcript.language_evidence,
            Some(LanguageEvidence {
                allowed_mass: Some(0.4),
                fallback_used: true,
                low_score: true,
            }),
        );
        let evidence = transcript.language_evidence.as_ref().unwrap();
        assert_eq!(evidence.allowed_mass, Some(0.4));
        assert!(evidence.fallback_used);
        assert!(evidence.low_score);
        apply_language_review_flag(&mut transcript);
        assert!(transcript.utterances[0].flagged_for_review);

        let mut clean = transcript.clone();
        clean.language_evidence = Some(LanguageEvidence {
            allowed_mass: Some(0.95),
            fallback_used: false,
            low_score: false,
        });
        clean.utterances[0].flagged_for_review = false;
        apply_language_review_flag(&mut clean);
        assert!(!clean.utterances[0].flagged_for_review);
    }

    #[test]
    fn normalizes_aliases_subtags_and_duplicates_to_canonical_primaries() {
        let raw = vec![
            "iw", "he", "EN-us", "es_MX", "fil", "tl", "fr", "FR", "jv", "nb", "in", "ji", "cmn",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
        assert_eq!(
            normalize_expected_languages(&raw).unwrap(),
            vec!["he", "en", "es", "tl", "fr", "jv", "no", "id", "yi", "zh"]
        );
        assert_eq!(normalize_language_code("iw"), Some("he"));
        assert_eq!(normalize_language_code("FIL"), Some("tl"));
        assert_eq!(normalize_language_code("nb-NO"), Some("no"));
        assert_eq!(normalize_language_code("es_MX"), Some("es"));
        assert_eq!(normalize_language_code("xx"), None);
        assert_eq!(
            canonical_language_list(&["iw".into(), "EN-us".into(), "he".into()]),
            vec!["he", "en"]
        );
    }

    #[test]
    fn support_map_matches_model_families() {
        assert_eq!(
            expected_languages_support(Some("whisper")).mode,
            ExpectedLanguagesMode::Pick
        );
        assert_eq!(
            expected_languages_support(Some("qwen3_asr")).mode,
            ExpectedLanguagesMode::Pick
        );
        assert_eq!(
            expected_languages_support(Some("cohere_v2")).mode,
            ExpectedLanguagesMode::Pick
        );
        assert_eq!(
            expected_languages_support(Some("parakeet")).mode,
            ExpectedLanguagesMode::Script
        );
        for alias in [
            "granite_speech5_ctc",
            "granite",
            "granite_speech",
            "granite_speech_nar",
        ] {
            assert_eq!(
                expected_languages_support(Some(alias)).mode,
                ExpectedLanguagesMode::Script,
                "{alias}"
            );
        }
        assert_eq!(
            expected_languages_support(Some("canary")).mode,
            ExpectedLanguagesMode::Unsupported
        );
        assert_eq!(
            expected_languages_support(None).mode,
            ExpectedLanguagesMode::Unsupported
        );
        assert_eq!(
            expected_languages_support(Some("whisper")).review_threshold,
            0.7
        );
        assert_eq!(
            expected_languages_support(Some("qwen3_asr")).review_threshold,
            0.9
        );
        assert_eq!(
            expected_languages_support(Some("cohere_v2")).review_threshold,
            0.9
        );
    }
}
