//! Validation limits for enrolled speakers and speaker policy settings.

use std::collections::{HashMap, HashSet};

/// Maximum candidate names stored on one enrolled speaker.
pub const MAX_CANDIDATE_NAMES: usize = 128;
/// Maximum characters in one candidate name.
pub const MAX_CANDIDATE_NAME_CHARS: usize = 128;
/// Maximum total characters across one speaker's candidate names.
pub const MAX_CANDIDATE_NAMES_TOTAL_CHARS: usize = 2048;
/// Maximum entries in a speaker id restriction list.
pub const MAX_SPEAKER_IDS: usize = 128;
/// Maximum characters in one speaker external identifier.
pub const MAX_SPEAKER_ID_CHARS: usize = 128;
/// Maximum entries in a speaker label override map.
pub const MAX_SPEAKER_LABELS: usize = 128;
/// Maximum characters in one speaker output label.
pub const MAX_SPEAKER_LABEL_CHARS: usize = 128;
/// Maximum per-channel speaker settings entries.
pub const MAX_CHANNEL_SPEAKERS: usize = 64;

/// Validates candidate names for speaker creation.
///
/// Errors never include candidate-name text because names are patient data.
///
/// # Errors
///
/// Returns a generic validation message when a limit is exceeded, a name is
/// empty, or two names duplicate case-insensitively.
pub fn validate_candidate_names(names: &[String]) -> Result<(), String> {
    if names.len() > MAX_CANDIDATE_NAMES {
        return Err(format!(
            "candidate_names must contain at most {MAX_CANDIDATE_NAMES} entries"
        ));
    }
    let mut total = 0_usize;
    let mut seen = HashSet::with_capacity(names.len());
    for (index, name) in names.iter().enumerate() {
        if name.trim().is_empty() {
            return Err(format!("candidate_names[{index}] must not be empty"));
        }
        let length = name.chars().count();
        if length > MAX_CANDIDATE_NAME_CHARS {
            return Err(format!(
                "candidate_names[{index}] exceeds {MAX_CANDIDATE_NAME_CHARS} characters"
            ));
        }
        total += length;
        if total > MAX_CANDIDATE_NAMES_TOTAL_CHARS {
            return Err(format!(
                "candidate_names total length exceeds {MAX_CANDIDATE_NAMES_TOTAL_CHARS} characters"
            ));
        }
        let folded: String = name.chars().flat_map(char::to_lowercase).collect();
        if !seen.insert(folded) {
            return Err(format!("candidate_names[{index}] is duplicated"));
        }
    }
    Ok(())
}

/// Validates a speaker id restriction list.
///
/// Errors never include speaker id text because identifiers can be patient data.
///
/// # Errors
///
/// Returns a generic validation message when a limit is exceeded or an id is empty.
pub fn validate_speaker_ids(ids: &[String]) -> Result<(), String> {
    if ids.len() > MAX_SPEAKER_IDS {
        return Err(format!(
            "speaker_ids must contain at most {MAX_SPEAKER_IDS} entries"
        ));
    }
    for (index, id) in ids.iter().enumerate() {
        if id.trim().is_empty() {
            return Err(format!("speaker_ids[{index}] must not be empty"));
        }
        if id.chars().count() > MAX_SPEAKER_ID_CHARS {
            return Err(format!(
                "speaker_ids[{index}] exceeds {MAX_SPEAKER_ID_CHARS} characters"
            ));
        }
    }
    Ok(())
}

/// Validates speaker label override map size and string lengths.
///
/// Errors never include label or identifier text because they are patient data.
///
/// # Errors
///
/// Returns a generic validation message when a limit is exceeded or a key is empty.
pub fn validate_speaker_labels(labels: &HashMap<String, String>) -> Result<(), String> {
    if labels.len() > MAX_SPEAKER_LABELS {
        return Err(format!(
            "speaker_labels must contain at most {MAX_SPEAKER_LABELS} entries"
        ));
    }
    for (key, value) in labels {
        if key.trim().is_empty() {
            return Err("speaker_labels keys must not be empty".into());
        }
        if key.chars().count() > MAX_SPEAKER_ID_CHARS {
            return Err(format!(
                "speaker_labels keys must not exceed {MAX_SPEAKER_ID_CHARS} characters"
            ));
        }
        if value.chars().count() > MAX_SPEAKER_LABEL_CHARS {
            return Err(format!(
                "speaker_labels values must not exceed {MAX_SPEAKER_LABEL_CHARS} characters"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_name_validation_caps_and_dedupes_without_echoing_names() {
        let secret = "patient-name";
        assert!(validate_candidate_names(&[]).is_ok());
        assert!(validate_candidate_names(&["Dr. Alice".into(), "Alice".into()]).is_ok());

        let too_many = (0..=MAX_CANDIDATE_NAMES)
            .map(|index| format!("name-{index}"))
            .collect::<Vec<_>>();
        assert!(validate_candidate_names(&too_many).is_err());

        let long = vec![secret.repeat(20)];
        let error = validate_candidate_names(&long).unwrap_err();
        assert!(error.contains("exceeds"));
        assert!(!error.contains(secret));

        let empty = vec!["   ".into()];
        assert!(validate_candidate_names(&empty).is_err());

        let duplicate = vec![secret.to_string(), secret.to_uppercase()];
        let error = validate_candidate_names(&duplicate).unwrap_err();
        assert!(error.contains("duplicated"));
        assert!(!error.contains(secret));

        let total = (0..MAX_CANDIDATE_NAMES)
            .map(|index| format!("{index:0>128}"))
            .collect::<Vec<_>>();
        assert!(validate_candidate_names(&total).is_err());
    }

    #[test]
    fn speaker_ids_and_labels_validate_counts_and_lengths() {
        assert!(validate_speaker_ids(&[]).is_ok());
        assert!(validate_speaker_ids(&["alice".into()]).is_ok());
        assert!(validate_speaker_ids(&[" ".into()]).is_err());
        assert!(validate_speaker_ids(&vec!["alice".to_string(); MAX_SPEAKER_IDS + 1]).is_err());
        assert!(validate_speaker_ids(&["x".repeat(MAX_SPEAKER_ID_CHARS + 1)]).is_err());

        let labels = HashMap::from([("alice".to_string(), "Clinician".to_string())]);
        assert!(validate_speaker_labels(&labels).is_ok());
        assert!(validate_speaker_labels(&HashMap::from([(String::new(), "x".into())])).is_err());
        assert!(
            validate_speaker_labels(&HashMap::from([(
                "x".repeat(MAX_SPEAKER_ID_CHARS + 1),
                "y".into()
            )]))
            .is_err()
        );
        assert!(
            validate_speaker_labels(&HashMap::from([(
                "alice".into(),
                "x".repeat(MAX_SPEAKER_LABEL_CHARS + 1)
            )]))
            .is_err()
        );
        let too_many = (0..=MAX_SPEAKER_LABELS)
            .map(|index| (format!("speaker-{index}"), "Label".to_string()))
            .collect::<HashMap<_, _>>();
        assert!(validate_speaker_labels(&too_many).is_err());
    }
}
