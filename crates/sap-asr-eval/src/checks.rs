//! Checks over optional corpus metadata report missing data as skipped.

use serde::{Deserialize, Serialize};

use crate::manifest::Item;

/// Outcome of one evaluation check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    /// The check ran and matched.
    Passed,
    /// The check ran and mismatched.
    Failed,
    /// Required corpus information was absent, so the check did not run.
    Skipped,
}

/// Named result of one check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckOutcome {
    /// Check name.
    pub name: String,
    /// Whether the check passed, failed, or was skipped.
    pub status: CheckStatus,
    /// Missing data or mismatch detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl CheckOutcome {
    /// Creates a passing outcome.
    #[must_use]
    pub fn passed(name: impl Into<String>, detail: Option<String>) -> Self {
        Self {
            name: name.into(),
            status: CheckStatus::Passed,
            detail,
        }
    }

    /// Creates a failing outcome.
    #[must_use]
    pub fn failed(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            status: CheckStatus::Failed,
            detail: Some(detail.into()),
        }
    }

    /// Creates a skipped outcome.
    #[must_use]
    pub fn skipped(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            status: CheckStatus::Skipped,
            detail: Some(detail.into()),
        }
    }

    /// Returns whether the check passed.
    #[must_use]
    pub fn is_passed(&self) -> bool {
        self.status == CheckStatus::Passed
    }

    /// Returns whether the check was skipped.
    #[must_use]
    pub fn is_skipped(&self) -> bool {
        self.status == CheckStatus::Skipped
    }
}

/// Runs a check only when the required value is present; otherwise skips it.
pub fn check_optional<T>(
    name: impl Into<String>,
    value: Option<T>,
    check: impl FnOnce(T) -> Result<(), String>,
) -> CheckOutcome {
    match value {
        Some(value) => match check(value) {
            Ok(()) => CheckOutcome::passed(name, None),
            Err(message) => CheckOutcome::failed(name, message),
        },
        None => CheckOutcome::skipped(name, "metadata not provided"),
    }
}

/// Returns metadata checks for an item, skipping fields the corpus omits.
#[must_use]
pub fn item_checks(item: &Item) -> Vec<CheckOutcome> {
    let segments = &item.reference.segments;
    let has_text = segments
        .iter()
        .any(|segment| !segment.text.trim().is_empty());
    let languages_present = segments
        .iter()
        .all(|segment| !segment.language.trim().is_empty())
        && !segments.is_empty();
    let timing = if timing_complete(segments) {
        CheckOutcome::passed("timing", None)
    } else {
        CheckOutcome::skipped("timing", "speaker turn start and end times not provided")
    };
    let turns = if turn_metadata_complete(segments) {
        CheckOutcome::passed("speaker_turns", None)
    } else {
        CheckOutcome::skipped("speaker_turns", "speaker turn labels or times not provided")
    };
    let word_times = if word_times_complete(segments) {
        CheckOutcome::passed("word_times", None)
    } else {
        CheckOutcome::skipped("word_times", "word timings not provided")
    };
    vec![
        check_optional("reference_text", has_text.then_some(()), |()| Ok(())),
        check_optional("language", languages_present.then_some(()), |()| Ok(())),
        check_optional("speaker_count", item.speaker_count, |count| {
            if count > 0 {
                Ok(())
            } else {
                Err("speaker count must be positive".into())
            }
        }),
        timing,
        turns,
        word_times,
    ]
}

fn timing_complete(segments: &[crate::manifest::Segment]) -> bool {
    !segments.is_empty()
        && segments
            .iter()
            .all(|segment| segment.start_ms.is_some() && segment.end_ms.is_some())
}

fn turn_metadata_complete(segments: &[crate::manifest::Segment]) -> bool {
    timing_complete(segments) && segments.iter().all(|segment| segment.speaker.is_some())
}

fn word_times_complete(segments: &[crate::manifest::Segment]) -> bool {
    !segments.is_empty()
        && segments.iter().all(|segment| {
            segment
                .words
                .as_ref()
                .is_some_and(|words| !words.is_empty())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{
        Access, AudioSource, License, Origin, Reference, ReferenceKind, Segment, Split, Tags,
    };
    use std::collections::BTreeMap;

    fn item(segments: Vec<Segment>, speaker_count: Option<u32>) -> Item {
        Item {
            id: "one".into(),
            domain: "misc".into(),
            session: "s1".into(),
            split: Split::Test,
            access: Access::Restricted,
            origin: Origin::Natural,
            source_id: None,
            allowed_uses: None,
            speaker_count,
            tags: Tags::default(),
            audio: AudioSource {
                path: "audio/one.wav".into(),
                url: None,
                sha256: "a".repeat(64),
                variants: BTreeMap::new(),
            },
            source: None,
            license: License {
                spdx: "LicenseRef-test".into(),
                url: String::new(),
                attribution: String::new(),
            },
            reference: Reference {
                kind: ReferenceKind::HumanVerified,
                segments,
                file: None,
            },

            keyterms: None,
        }
    }

    fn bare_segment() -> Segment {
        Segment {
            language: "en".into(),
            text: "hello".into(),
            speaker: None,
            start_ms: None,
            end_ms: None,
            words: None,
        }
    }

    #[test]
    fn missing_metadata_is_skipped_not_passed() {
        let item = item(vec![bare_segment()], None);
        let outcomes = item_checks(&item);
        for name in ["speaker_count", "timing", "speaker_turns", "word_times"] {
            let outcome = outcomes
                .iter()
                .find(|outcome| outcome.name == name)
                .unwrap();
            assert!(outcome.is_skipped(), "{name}");
        }
        let text = outcomes
            .iter()
            .find(|outcome| outcome.name == "reference_text")
            .unwrap();
        assert!(text.is_passed());
    }

    #[test]
    fn complete_metadata_passes() {
        let segment = Segment {
            language: "en".into(),
            text: "hello".into(),
            speaker: Some("speaker-a".into()),
            start_ms: Some(0),
            end_ms: Some(400),
            words: Some(vec![crate::manifest::WordTiming {
                text: "hello".into(),
                start_ms: 0,
                end_ms: 400,
            }]),
        };
        let outcomes = item_checks(&item(vec![segment], Some(1)));
        assert!(outcomes.iter().all(CheckOutcome::is_passed));
    }

    #[test]
    fn partial_metadata_is_skipped() {
        let mut segment = bare_segment();
        segment.speaker = Some("speaker-a".into());
        let outcomes = item_checks(&item(vec![segment], Some(1)));
        let turns = outcomes
            .iter()
            .find(|outcome| outcome.name == "speaker_turns")
            .unwrap();
        assert!(turns.is_skipped());
        let timing = outcomes
            .iter()
            .find(|outcome| outcome.name == "timing")
            .unwrap();
        assert!(timing.is_skipped());
    }

    #[test]
    fn check_optional_fails_when_present_value_is_wrong() {
        let outcome = check_optional("thing", Some(2), |value| {
            if value == 1 {
                Ok(())
            } else {
                Err("wrong".into())
            }
        });
        assert_eq!(outcome.status, CheckStatus::Failed);
    }
}
