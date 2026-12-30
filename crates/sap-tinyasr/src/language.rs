//! Language and script selection across configured tinyasr packs.

use std::collections::BTreeSet;

use crate::catalog::PackCatalog;

/// Resolved pack and the language/script to report for a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageMatch {
    /// Pack identifier selected for this request.
    pub pack_id: String,
    /// Language code passed to tinyasr for this pack.
    pub model_code: String,
    /// Language tag returned on the transcript (preserves an explicitly requested script).
    pub transcript_language: String,
}

/// Resolves one requested language/script to an available configured pack.
///
/// # Errors
///
/// Returns a clear message when the language is missing, names several languages,
/// or is not supported by any configured pack.
pub fn resolve_language(
    catalog: &PackCatalog,
    available: &BTreeSet<String>,
    requested: Option<&str>,
) -> Result<LanguageMatch, String> {
    let supported = supported_languages(catalog, available);
    let Some(raw) = requested.map(str::trim).filter(|value| !value.is_empty()) else {
        return Err(format!(
            "tinyasr requires an explicit language; supported languages: {supported}"
        ));
    };
    if raw.contains([',', ';', ' ', '|', '+']) {
        return Err(format!(
            "tinyasr accepts exactly one language per request, got '{raw}'; supported languages: {supported}"
        ));
    }
    let normalized = normalize(raw);
    let resolved = catalog
        .aliases
        .iter()
        .find_map(|(alias, target)| (normalize(alias) == normalized).then_some(target.as_str()));
    let wanted = resolved.unwrap_or(raw);
    let wanted_normalized = normalize(wanted);

    for pack in catalog
        .packs
        .iter()
        .filter(|pack| available.contains(&pack.id))
    {
        if let Some(language) = pack
            .languages
            .iter()
            .find(|language| normalize(language) == wanted_normalized)
        {
            let raw_tag = raw.replace('_', "-");
            let transcript = if resolved.is_some()
                && raw_tag.contains('-')
                && raw_tag
                    .split('-')
                    .any(|part| part.len() == 4 && part.chars().all(|c| c.is_ascii_alphabetic()))
            {
                canonical_tag(raw)
            } else {
                language.clone()
            };
            return Ok(LanguageMatch {
                pack_id: pack.id.clone(),
                model_code: language.clone(),
                transcript_language: transcript,
            });
        }
    }

    if !wanted.contains('-') {
        for pack in catalog
            .packs
            .iter()
            .filter(|pack| available.contains(&pack.id))
        {
            if let Some(language) = pack.languages.iter().find(|language| {
                normalize(language).split('-').next() == Some(wanted_normalized.as_str())
            }) {
                return Ok(LanguageMatch {
                    pack_id: pack.id.clone(),
                    model_code: language.clone(),
                    transcript_language: language.clone(),
                });
            }
        }
    }

    Err(format!(
        "tinyasr does not support language '{raw}'; supported languages: {supported}"
    ))
}

fn supported_languages(catalog: &PackCatalog, available: &BTreeSet<String>) -> String {
    let mut codes = Vec::new();
    for pack in catalog
        .packs
        .iter()
        .filter(|pack| available.contains(&pack.id))
    {
        for language in &pack.languages {
            if !codes.contains(language) {
                codes.push(language.clone());
            }
        }
    }
    codes.join(", ")
}

fn normalize(value: &str) -> String {
    value.trim().to_ascii_lowercase().replace('_', "-")
}

fn canonical_tag(value: &str) -> String {
    value
        .trim()
        .replace('_', "-")
        .split('-')
        .enumerate()
        .map(|(index, part)| match index {
            0 => part.to_ascii_lowercase(),
            _ if part.len() == 4 && part.chars().all(|c| c.is_ascii_alphabetic()) => {
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) => {
                        first.to_ascii_uppercase().to_string()
                            + &chars.as_str().to_ascii_lowercase()
                    }
                    None => String::new(),
                }
            }
            _ => part.to_ascii_lowercase(),
        })
        .collect::<Vec<_>>()
        .join("-")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::resolve_language;
    use crate::catalog::PackCatalog;

    fn available(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn missing_or_multi_language_errors_are_clear() {
        let catalog = PackCatalog::bundled().unwrap();
        let packs = available(&["kk-ky", "bg-sr-hr-bs-sl-mk"]);
        for requested in [None, Some(""), Some("   "), Some("kk, ru")] {
            let error = resolve_language(&catalog, &packs, requested).unwrap_err();
            assert!(
                error.contains("explicit") || error.contains("exactly one"),
                "{requested:?}: {error}"
            );
            assert!(error.contains("kk"), "{error}");
            assert!(error.contains("sr-Latn"), "{error}");
            assert!(!error.contains("az"), "unconfigured packs leaked: {error}");
        }
    }

    #[test]
    fn script_codes_select_and_report_the_requested_script() {
        let catalog = PackCatalog::bundled().unwrap();
        let packs = available(&["bg-sr-hr-bs-sl-mk", "uz", "nl-sv-no-da-is-af", "kk-ky"]);
        let match_ = resolve_language(&catalog, &packs, Some("sr-Latn")).unwrap();
        assert_eq!(match_.pack_id, "bg-sr-hr-bs-sl-mk");
        assert_eq!(match_.model_code, "sr-Latn");
        assert_eq!(match_.transcript_language, "sr-Latn");

        let match_ = resolve_language(&catalog, &packs, Some("sr_Cyrl")).unwrap();
        assert_eq!(match_.model_code, "sr");
        assert_eq!(match_.transcript_language, "sr-Cyrl");

        let match_ = resolve_language(&catalog, &packs, Some("uz-Cyrl")).unwrap();
        assert_eq!(match_.pack_id, "uz");
        assert_eq!(match_.model_code, "uz-Cyrl");
        assert_eq!(match_.transcript_language, "uz-Cyrl");

        let match_ = resolve_language(&catalog, &packs, Some("uz")).unwrap();
        assert_eq!(match_.model_code, "uz-Latn");
        assert_eq!(match_.transcript_language, "uz-Latn");

        let match_ = resolve_language(&catalog, &packs, Some("nn")).unwrap();
        assert_eq!(match_.pack_id, "nl-sv-no-da-is-af");
        assert_eq!(match_.model_code, "no-Nynorsk");

        let match_ = resolve_language(&catalog, &packs, Some("NO")).unwrap();
        assert_eq!(match_.model_code, "no-Bokmål");
    }

    #[test]
    fn unknown_or_unconfigured_language_errors_name_supported_choices() {
        let catalog = PackCatalog::bundled().unwrap();
        let packs = available(&["kk-ky"]);
        let error = resolve_language(&catalog, &packs, Some("fr")).unwrap_err();
        assert!(error.contains("does not support"), "{error}");
        assert!(error.contains("fr"), "{error}");
        assert!(error.contains("kk"), "{error}");
        assert!(!error.contains("de"), "{error}");
    }
}
