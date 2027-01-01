//! Clinical entity recall for synthetic or acted clinical audio.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::capture::SystemResult;
use crate::manifest::Item;
use crate::normalize::normalize;

const CLINICAL_PHRASES: &[&str] = &[
    "blood pressure",
    "chest pain",
    "shortness of breath",
    "sore throat",
    "abdominal pain",
    "side effect",
    "family history",
    "physical exam",
    "heart rate",
    "prescription",
    "medication",
    "allergy",
    "asthma",
    "diabetes",
    "hypertension",
    "infection",
    "antibiotic",
    "vaccine",
    "fever",
    "cough",
    "headache",
    "nausea",
    "dizziness",
    "rash",
    "surgery",
    "diagnosis",
    "symptom",
];

const DOSAGE_UNITS: &[&str] = &["mg", "ml", "mcg", "g", "units", "unit", "tablets", "tablet"];

/// Number of expected clinical entities and how many were recalled.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ClinicalEntitySummary {
    /// Distinct clinical entities in the reference.
    pub entities: usize,
    /// Entities present in the hypothesis.
    pub recalled: usize,
    /// `recalled / entities`.
    pub recall: f64,
}

/// Computes clinical entity recall for one clinical item.
///
/// Explicit entities come from the item's `clinical_entity` tag when present;
/// otherwise a small deterministic vocabulary and dosage patterns are extracted
/// from the reference text. Items without clinical entities return `None`.
#[must_use]
pub fn clinical_entity_recall(item: &Item, result: &SystemResult) -> Option<ClinicalEntitySummary> {
    if !result.is_usable() {
        return None;
    }
    let entities = item_entities(item);
    if entities.is_empty() {
        return None;
    }
    let hypothesis = result.transcript.as_deref().unwrap_or_default();
    let mut tokens_by_language: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    let mut recalled = 0_usize;
    let mut seen = BTreeSet::new();
    for (language, entity) in entities {
        let entity_tokens = normalize(&entity, &language);
        if entity_tokens.is_empty() || !seen.insert((language.clone(), entity_tokens.clone())) {
            continue;
        }
        let hypothesis_tokens = tokens_by_language
            .entry(language.clone())
            .or_insert_with(|| normalize(hypothesis, &language));
        if contains_sequence(hypothesis_tokens, &entity_tokens) {
            recalled += 1;
        }
    }
    let entities = seen.len();
    if entities == 0 {
        return None;
    }
    Some(ClinicalEntitySummary {
        entities,
        recalled,
        recall: recalled as f64 / entities as f64,
    })
}

/// Extracts reference clinical entities with their segment language.
#[must_use]
pub fn item_entities(item: &Item) -> Vec<(String, String)> {
    if let Some(tagged) = item.tags.extra.get("clinical_entity") {
        let language = item
            .reference
            .segments
            .first()
            .map_or_else(|| "en".to_owned(), |segment| segment.language.clone());
        return tagged
            .iter()
            .filter(|entity| !entity.trim().is_empty())
            .map(|entity| (language.clone(), entity.clone()))
            .collect();
    }
    if !matches!(item.domain.as_str(), "therapy" | "clinical" | "medical") {
        return Vec::new();
    }
    let mut entities = Vec::new();
    for segment in &item.reference.segments {
        let tokens = normalize(&segment.text, &segment.language);
        for phrase in CLINICAL_PHRASES {
            let phrase_tokens = normalize(phrase, &segment.language);
            if contains_sequence(&tokens, &phrase_tokens) {
                entities.push((segment.language.clone(), (*phrase).to_owned()));
            }
        }
        for window in tokens.windows(2) {
            if is_number(&window[0])
                && DOSAGE_UNITS.contains(&window[1].as_str())
                && let Some(original) = original_dosage(&segment.text, &window[1])
            {
                entities.push((segment.language.clone(), original));
            }
        }
    }
    entities
}

fn contains_sequence(haystack: &[String], needle: &[String]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn is_number(token: &str) -> bool {
    !token.is_empty()
        && token
            .chars()
            .all(|character| character.is_ascii_digit() || character == '.')
        && token.chars().any(|character| character.is_ascii_digit())
}

fn original_dosage(text: &str, unit_token: &str) -> Option<String> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    for (index, token) in tokens.iter().enumerate() {
        let cleaned = token.trim_matches(|character: char| !character.is_alphanumeric());
        if cleaned.eq_ignore_ascii_case(unit_token)
            && let Some(previous) = index.checked_sub(1)
        {
            let number = tokens[previous]
                .trim_matches(|character: char| !character.is_alphanumeric() && character != '.');
            if is_number(number) {
                return Some(format!("{number} {unit_token}"));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{
        Access, AudioSource, Item, License, Origin, Reference, ReferenceKind, Segment, Split, Tags,
    };
    use std::collections::BTreeMap;

    fn item(domain: &str, text: &str) -> Item {
        Item {
            id: "clinical-1".into(),
            domain: domain.into(),
            session: "s1".into(),
            split: Split::Test,
            access: Access::Restricted,
            origin: Origin::Natural,
            source_id: None,
            allowed_uses: None,
            speaker_count: None,
            tags: Tags::default(),
            audio: AudioSource {
                path: "audio/one.wav".into(),
                url: None,
                sha256: "a".repeat(64),
                variants: BTreeMap::new(),
            },
            source: None,
            license: License {
                spdx: "LicenseRef-synthetic".into(),
                url: String::new(),
                attribution: "synthetic".into(),
            },
            reference: Reference {
                kind: ReferenceKind::HumanVerified,
                segments: vec![Segment {
                    language: "en".into(),
                    text: text.into(),
                    speaker: None,
                    start_ms: None,
                    end_ms: None,
                    words: None,
                }],
                file: None,
            },

            keyterms: None,
        }
    }

    fn result(text: &str) -> SystemResult {
        SystemResult {
            transcript: Some(text.into()),
            error: None,
            chunks: Vec::new(),
            latency_ms: None,
            audio_ms: None,
        }
    }

    #[test]
    fn explicit_tags_and_dosage_phrases_are_recalled() {
        let mut annotated = item("misc", "take two tablets for chest pain");
        annotated
            .tags
            .extra
            .insert("clinical_entity".into(), vec!["chest pain".into()]);
        let summary = clinical_entity_recall(&annotated, &result("chest pain")).unwrap();
        assert_eq!(summary.entities, 1);
        assert_eq!(summary.recalled, 1);
        assert!((summary.recall - 1.0).abs() < 1e-9);

        let clinical = item("clinical", "take 5 mg for chest pain and fever");
        let summary =
            clinical_entity_recall(&clinical, &result("take five milligrams for chest pain"))
                .unwrap();
        assert!(summary.entities >= 2);
        assert!(summary.recalled < summary.entities);
        assert!(summary.recall > 0.0);
    }

    #[test]
    fn non_clinical_items_without_entities_are_skipped() {
        assert!(clinical_entity_recall(&item("misc", "hello"), &result("hello")).is_none());
    }

    #[test]
    fn failed_result_is_not_scored() {
        let clinical = item("clinical", "fever");
        let mut failed = result("fever");
        failed.error = Some("timeout".into());
        assert!(clinical_entity_recall(&clinical, &failed).is_none());
    }
}
