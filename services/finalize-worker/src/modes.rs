//! Premade transcription-mode bundles and the three-field merge semantics
//! (§12.4).
//!
//! A `mode` selects a static bundle of prompt / keyterms / find-replace
//! entries assembled in the finalize worker. Bundles are in-code static data
//! (no TOML parsing); the placeholder content below is trivial example data —
//! the real domain content is out of scope, the merge *mechanism* is not.
//!
//! Merge rules (each locked by a test below):
//!
//! * **Prompt** — the user `prompt`, when present, **fully replaces** the
//!   mode prompt (never concatenated); otherwise the mode prompt is used.
//! * **Keyterms** — union of mode entries and user entries, deduplicated by
//!   **exact match only**: a plain string equals only itself, and a `keys`
//!   group equals another group only when their `Vec<String>` are equal
//!   **element-wise in order** (e.g. `["CBT", "see BT"]` ≠ `["see BT", "CBT"]`).
//!   Near-duplicates (same keys, different order) are therefore kept. Stable
//!   order: mode entries first, then user entries not already present.
//! * **Find/replace** — merged as a map keyed by `entry.key`. A user entry
//!   with the same `key` **completely overrides** the mode entry in place
//!   (value / replace / keys win wholesale), preserving the mode entry's
//!   position; mode-only keys pass through; user-only keys are appended after
//!   the mode entries. When several mode entries share a `key`, only the first
//!   is overridden (documented edge; mode bundles do not contain duplicates).

use sap_core::types::{FindReplaceEntry, KeytermEntry, TranscriptionRequest};

/// A premade mode's static content bundle.
#[derive(Debug, Clone, PartialEq)]
pub struct ModeBundle {
    /// Scene-setting prompt fed to `asr-primary` (§12.1).
    pub prompt: String,
    /// Keyterms biasing recognition toward this domain (§12.2).
    pub keyterms: Vec<KeytermEntry>,
    /// Find/replace post-processing directives (§12.3).
    pub find_replace: Vec<FindReplaceEntry>,
}

/// Merged post-processing inputs, ready for the finalize pipeline.
///
/// Every field is `None` when its merged list is empty so the orchestration
/// can skip the corresponding pass outright.
#[derive(Debug, Clone, PartialEq)]
pub struct MergedRequest {
    /// Resolved prompt: user prompt if present, else the mode prompt.
    pub prompt: Option<String>,
    /// Unioned, deduplicated keyterms (mode first, then new user entries).
    pub keyterms: Option<Vec<KeytermEntry>>,
    /// Find/replace map merged with user overrides (mode order preserved).
    pub find_replace: Option<Vec<FindReplaceEntry>>,
}

/// Look up a premade mode bundle by name.
///
/// Returns `None` for an unknown mode. The gateway already rejects unknown
/// modes at request-accept time (T1), so the finalize handler treats `None`
/// as "no mode" rather than an error — this function cannot fail.
#[must_use]
pub fn bundle(mode: &str) -> Option<ModeBundle> {
    match mode {
        "pharmaceutical" => Some(ModeBundle {
            prompt: "Clinical domain: transcribe pharmaceutical terminology precisely.".into(),
            keyterms: vec![
                KeytermEntry::Plain("placebo".into()),
                KeytermEntry::Plain("pharmacokinetics".into()),
                KeytermEntry::Group {
                    keys: vec![
                        "ADME".into(),
                        "absorption distribution metabolism excretion".into(),
                    ],
                },
            ],
            find_replace: vec![
                FindReplaceEntry {
                    key: "Rx".into(),
                    value: "prescription".into(),
                    replace: true,
                    keys: None,
                },
                FindReplaceEntry {
                    key: "qd".into(),
                    value: "once daily".into(),
                    replace: true,
                    keys: None,
                },
            ],
        }),
        "legal" => Some(ModeBundle {
            prompt: "Legal domain: transcribe case law and citations precisely.".into(),
            keyterms: vec![
                KeytermEntry::Plain("amicus curiae".into()),
                KeytermEntry::Plain("subpoena".into()),
                KeytermEntry::Group {
                    keys: vec!["voir dire".into(), "jury selection".into()],
                },
            ],
            find_replace: vec![
                FindReplaceEntry {
                    key: "§".into(),
                    value: "section".into(),
                    replace: true,
                    keys: None,
                },
                FindReplaceEntry {
                    key: "cf.".into(),
                    value: "compare".into(),
                    replace: false,
                    keys: None,
                },
            ],
        }),
        _ => None,
    }
}

/// Merge a mode bundle (if any) with the user's request per §12.4.
///
/// See the module docs for the exact per-field semantics.
#[must_use]
pub fn merge(mode: Option<ModeBundle>, user: &TranscriptionRequest) -> MergedRequest {
    let mode_keyterms = mode
        .as_ref()
        .map(|m| m.keyterms.clone())
        .unwrap_or_default();
    let mode_find_replace = mode
        .as_ref()
        .map(|m| m.find_replace.clone())
        .unwrap_or_default();
    let mode_prompt = mode.as_ref().map(|m| m.prompt.clone());

    // Prompt: user prompt fully replaces the mode prompt.
    let prompt = user.prompt.clone().or(mode_prompt);

    // Keyterms: mode entries first, then user entries that are not already
    // present by exact `KeytermEntry` equality (plain-string equality or
    // element-wise `keys`-group equality).
    let mut keyterms = mode_keyterms;
    if let Some(user_keyterms) = user.keyterms.as_deref() {
        for entry in user_keyterms {
            if !keyterms.contains(entry) {
                keyterms.push(entry.clone());
            }
        }
    }
    let keyterms = (!keyterms.is_empty()).then_some(keyterms);

    // Find/replace: map keyed by `key`; user entries override in place,
    // mode-only keys pass through, user-only keys append.
    let mut find_replace = mode_find_replace;
    if let Some(user_find_replace) = user.find_replace.as_deref() {
        for entry in user_find_replace {
            match find_replace
                .iter_mut()
                .find(|existing| existing.key == entry.key)
            {
                Some(existing) => *existing = entry.clone(),
                None => find_replace.push(entry.clone()),
            }
        }
    }
    let find_replace = (!find_replace.is_empty()).then_some(find_replace);

    MergedRequest {
        prompt,
        keyterms,
        find_replace,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> TranscriptionRequest {
        TranscriptionRequest {
            audio_path: "x".into(),
            num_speakers: None,
            keyterms: None,
            language: None,
            webhook_url: None,
            escalation_width: None,
            escalation_threshold: None,
            snr_threshold: None,
            qa_flag_threshold: None,
            speaker_source: None,
            prompt: None,
            find_replace: None,
            mode: None,
            filter_filler_words: false,
            speaker_labels: None,
            replace_labels_in_transcript: true,
            channel_speakers: None,
            external_id: None,
            metadata: None,
        }
    }

    fn mode_bundle(
        prompt: &str,
        keyterms: Vec<KeytermEntry>,
        find_replace: Vec<FindReplaceEntry>,
    ) -> ModeBundle {
        ModeBundle {
            prompt: prompt.into(),
            keyterms,
            find_replace,
        }
    }

    fn find_replace(key: &str, value: &str) -> FindReplaceEntry {
        FindReplaceEntry {
            key: key.into(),
            value: value.into(),
            replace: true,
            keys: None,
        }
    }

    #[test]
    fn bundle_returns_known_modes() {
        assert!(bundle("pharmaceutical").is_some());
        assert!(bundle("legal").is_some());
    }

    #[test]
    fn bundle_returns_none_for_unknown_mode() {
        assert!(bundle("unknown").is_none());
        assert!(bundle("").is_none());
    }

    #[test]
    fn merge_prompt_user_replaces_mode() {
        let mode = mode_bundle("mode prompt", vec![], vec![]);
        let mut user = request();
        user.prompt = Some("user prompt".into());
        let merged = merge(Some(mode), &user);
        assert_eq!(merged.prompt.as_deref(), Some("user prompt"));
    }

    #[test]
    fn merge_prompt_falls_back_to_mode() {
        let mode = mode_bundle("mode prompt", vec![], vec![]);
        let merged = merge(Some(mode), &request());
        assert_eq!(merged.prompt.as_deref(), Some("mode prompt"));
    }

    #[test]
    fn merge_prompt_none_without_mode_or_user() {
        let merged = merge(None, &request());
        assert_eq!(merged.prompt, None);
    }

    #[test]
    fn merge_keyterms_union_dedups_exact_strings() {
        let mode = mode_bundle(
            "",
            vec![
                KeytermEntry::Plain("a".into()),
                KeytermEntry::Plain("b".into()),
            ],
            vec![],
        );
        let mut user = request();
        user.keyterms = Some(vec![
            KeytermEntry::Plain("a".into()),
            KeytermEntry::Plain("c".into()),
        ]);
        let merged = merge(Some(mode), &user);
        let keyterms = merged.keyterms.expect("keyterms present");
        assert_eq!(
            keyterms,
            vec![
                KeytermEntry::Plain("a".into()),
                KeytermEntry::Plain("b".into()),
                KeytermEntry::Plain("c".into()),
            ]
        );
    }

    #[test]
    fn merge_keyterms_keeps_near_duplicate_groups() {
        // Same keys, different order → element-wise unequal → both kept.
        let mode = mode_bundle(
            "",
            vec![KeytermEntry::Group {
                keys: vec!["CBT".into(), "see BT".into()],
            }],
            vec![],
        );
        let mut user = request();
        user.keyterms = Some(vec![KeytermEntry::Group {
            keys: vec!["see BT".into(), "CBT".into()],
        }]);
        let merged = merge(Some(mode), &user);
        let keyterms = merged.keyterms.expect("keyterms present");
        assert_eq!(keyterms.len(), 2);
    }

    #[test]
    fn merge_keyterms_dedups_elementwise_equal_groups() {
        let group = KeytermEntry::Group {
            keys: vec!["CBT".into(), "see BT".into()],
        };
        let mode = mode_bundle("", vec![group.clone()], vec![]);
        let mut user = request();
        user.keyterms = Some(vec![group.clone()]);
        let merged = merge(Some(mode), &user);
        let keyterms = merged.keyterms.expect("keyterms present");
        assert_eq!(keyterms, vec![group]);
    }

    #[test]
    fn merge_find_replace_user_overrides_in_place() {
        let mode = mode_bundle(
            "",
            vec![],
            vec![find_replace("acme", "A"), find_replace("b", "B")],
        );
        let mut user = request();
        user.find_replace = Some(vec![find_replace("acme", "ACME Corp")]);
        let merged = merge(Some(mode), &user);
        let entries = merged.find_replace.expect("find_replace present");
        // Override keeps the mode position (index 0); mode-only "b" passes through.
        assert_eq!(entries[0].key, "acme");
        assert_eq!(entries[0].value, "ACME Corp");
        assert_eq!(entries[1].key, "b");
        assert_eq!(entries.len(), 2);
    }

    #[test]
    fn merge_find_replace_mode_passthrough_and_user_append() {
        let mode = mode_bundle("", vec![], vec![find_replace("a", "A")]);
        let mut user = request();
        user.find_replace = Some(vec![find_replace("z", "Z")]);
        let merged = merge(Some(mode), &user);
        let entries = merged.find_replace.expect("find_replace present");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].key, "a");
        assert_eq!(entries[1].key, "z");
    }

    #[test]
    fn merge_all_defaults_is_empty() {
        let merged = merge(None, &request());
        assert_eq!(merged.prompt, None);
        assert_eq!(merged.keyterms, None);
        assert_eq!(merged.find_replace, None);
    }

    #[test]
    fn merge_empty_mode_plus_user_keyterms_only() {
        let mut user = request();
        user.keyterms = Some(vec![KeytermEntry::Plain("x".into())]);
        let merged = merge(None, &user);
        assert_eq!(merged.prompt, None);
        assert_eq!(merged.keyterms, Some(vec![KeytermEntry::Plain("x".into())]));
        assert_eq!(merged.find_replace, None);
    }
}
