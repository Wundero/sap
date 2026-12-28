//! Premade transcription-mode bundles and the three-field merge semantics.
//!
//! A mode selects a static bundle of prompt, keyterms, and find/replace entries.
//! Bundles are in-code static data; placeholder content keeps the merge mechanism
//! testable while real domain dictionaries remain a content task.
//!
//! Merge rules:
//!
//! * **Prompt** — a user prompt fully replaces the mode prompt; otherwise the
//!   mode prompt is used.
//! * **Keyterms** — union of mode and user entries, deduplicated by exact
//!   equality (plain strings equal themselves; groups compare element-wise in
//!   order). Stable order: mode entries first, then new user entries.
//! * **Find/replace** — map keyed by `entry.key`. A user entry with the same
//!   key completely overrides the mode entry in place, preserving position;
//!   mode-only keys pass through; user-only keys append.

use sap_domain::{FindReplaceEntry, KeytermEntry};

use crate::TranscribePolicy;

/// A premade mode's static content bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeBundle {
    /// Scene-setting prompt fed to the primary ASR model.
    pub prompt: String,
    /// Keyterms biasing recognition toward this domain.
    pub keyterms: Vec<KeytermEntry>,
    /// Find/replace post-processing directives.
    pub find_replace: Vec<FindReplaceEntry>,
}

/// Merged post-processing and biasing inputs for a request.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MergedRequest {
    /// Resolved prompt: user prompt if present, else the mode prompt.
    pub prompt: Option<String>,
    /// Unioned, deduplicated keyterms (mode first, then new user entries).
    pub keyterms: Option<Vec<KeytermEntry>>,
    /// Find/replace entries merged with user overrides (mode order preserved).
    pub find_replace: Option<Vec<FindReplaceEntry>>,
}

/// Looks up a premade mode bundle by name.
///
/// Returns `None` for an unknown mode; request validation rejects unknown modes
/// at accept time, while direct callers treat `None` as no mode.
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

/// Merges a mode bundle (if any) with the request fields.
///
/// See the module docs for the exact per-field semantics.
#[must_use]
pub fn merge(mode: Option<ModeBundle>, user: &TranscribePolicy) -> MergedRequest {
    let mode_keyterms = mode
        .as_ref()
        .map(|bundle| bundle.keyterms.clone())
        .unwrap_or_default();
    let mode_find_replace = mode
        .as_ref()
        .map(|bundle| bundle.find_replace.clone())
        .unwrap_or_default();
    let mode_prompt = mode.as_ref().map(|bundle| bundle.prompt.clone());

    let prompt = user.prompt.clone().or(mode_prompt);

    let mut keyterms = mode_keyterms;
    if let Some(user_keyterms) = user.keyterms.as_deref() {
        for entry in user_keyterms {
            if !keyterms.contains(entry) {
                keyterms.push(entry.clone());
            }
        }
    }
    let keyterms = (!keyterms.is_empty()).then_some(keyterms);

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

/// Resolves the policy's mode bundle and merges it with the request fields.
#[must_use]
pub fn resolve(policy: &TranscribePolicy) -> MergedRequest {
    let bundle = policy.mode.as_deref().and_then(bundle);
    merge(bundle, policy)
}

/// Returns an effective policy with mode-resolved prompt, keyterms, and find/replace.
#[must_use]
pub fn resolve_policy(policy: &TranscribePolicy) -> TranscribePolicy {
    let merged = resolve(policy);
    TranscribePolicy {
        prompt: merged.prompt,
        keyterms: merged.keyterms,
        find_replace: merged.find_replace,
        mode: None,
        ..policy.clone()
    }
}

pub(crate) fn validate_mode(mode: Option<&str>) -> Result<(), String> {
    if let Some(mode) = mode
        && !sap_domain::PREMADE_MODES.contains(&mode)
    {
        return Err(format!(
            "unknown mode: {mode} (accepted modes: {})",
            sap_domain::PREMADE_MODES.join(", ")
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use sap_domain::{FindReplaceEntry, KeytermEntry};

    use super::*;
    use crate::TranscribePolicy;

    fn request() -> TranscribePolicy {
        TranscribePolicy::default()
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

    #[test]
    fn resolve_policy_merges_mode_fields() {
        let mut user = request();
        user.mode = Some("legal".into());
        user.prompt = Some("custom prompt".into());
        user.find_replace = Some(vec![find_replace("§", "SECTION")]);
        let resolved = resolve_policy(&user);
        assert_eq!(resolved.mode, None);
        assert_eq!(resolved.prompt.as_deref(), Some("custom prompt"));
        assert!(
            resolved
                .keyterms
                .as_ref()
                .is_some_and(|terms| terms.contains(&KeytermEntry::Plain("subpoena".into())))
        );
        let entries = resolved.find_replace.expect("find_replace");
        assert_eq!(entries[0].key, "§");
        assert_eq!(entries[0].value, "SECTION");
        assert_eq!(entries[1].key, "cf.");
    }
}
