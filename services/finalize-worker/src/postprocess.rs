//! Post-processing orchestration over finalized segments (§12.3–§12.5, §14).
//!
//! A single coherent pipeline over `&mut [Segment]`, run after segments are
//! read and before dominant-language/duration/assembly:
//!
//! 1. Parse `request_json` (tolerant — malformed or absent treats every field
//!    as its default, mirroring the all-defaults behavior of the other
//!    post-processing passes).
//! 2. Resolve the merged inputs via [`crate::modes::merge`]. With no mode and
//!    no keyterms/find-replace/filter flag, the whole pipeline is skipped and
//!    segments are left byte-identical.
//! 3. Per segment: detect keyterm matches (annotate-only), run find/replace
//!    (rewrites text, returns pre-rewrite matches), optionally remove fillers
//!    (last), then [`crate::annotate::assemble_matches`] merges and remaps all
//!    match offsets into the FINAL text.
//!
//! `segment.keyterms` is overwritten: `Some` of the merged matches when any
//! exist, `None` otherwise (V1-safe output shape).

use sap_core::types::{Segment, TranscriptionRequest};

use crate::modes::{self, MergedRequest};

/// Run the full post-processing pipeline over `segments`.
///
/// `request_json` is the raw `request_json` job-hash value (`None` when
/// absent). Malformed JSON or an all-defaults request is a no-op.
pub fn postprocess(request_json: Option<&str>, segments: &mut [Segment]) {
    let Some(request_json) = request_json else {
        return;
    };
    let Ok(request) = serde_json::from_str::<TranscriptionRequest>(request_json) else {
        return;
    };

    let mode = request.mode.as_deref().and_then(modes::bundle);
    let has_work = mode.is_some()
        || request
            .keyterms
            .as_ref()
            .is_some_and(|list| !list.is_empty())
        || request
            .find_replace
            .as_ref()
            .is_some_and(|list| !list.is_empty())
        || request.filter_filler_words;
    if !has_work {
        return;
    }

    let merged = modes::merge(mode, &request);
    for segment in segments {
        process_segment(segment, &merged, request.filter_filler_words);
    }
}

/// Apply the merged inputs to one segment, in pipeline order.
fn process_segment(segment: &mut Segment, merged: &MergedRequest, filter_fillers: bool) {
    let keyterm_matches =
        crate::annotate::detect_keyterm_matches(&segment.text, merged.keyterms.as_deref());

    let find_replace_matches = match merged.find_replace.as_deref() {
        Some(entries) => {
            let (new_text, matches) = crate::find_replace::process_segment(&segment.text, entries);
            segment.text = new_text;
            matches
        }
        None => Vec::new(),
    };

    let deletions = if filter_fillers {
        let (new_text, deletions) = crate::filler::remove_fillers(&segment.text, &segment.language);
        segment.text = new_text;
        deletions
    } else {
        Vec::new()
    };

    let combined =
        crate::annotate::assemble_matches(keyterm_matches, find_replace_matches, &deletions);
    segment.keyterms = if combined.is_empty() {
        None
    } else {
        Some(combined)
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_core::types::SpeakerCluster;

    fn seg(lang: &str, text: &str) -> Segment {
        Segment {
            start: 0.0,
            end: 1.0,
            speaker: SpeakerCluster {
                cluster_id: "spk_0".into(),
                label: None,
                confidence: None,
            },
            language: lang.to_string(),
            text: text.to_string(),
            confidence: 0.9,
            escalated: false,
            escalation_failed: false,
            snr: None,
            agreement_score: None,
            flagged_for_review: false,
            hypotheses: None,
            contested_spans: None,
            channel: None,
            keyterms: None,
        }
    }

    #[test]
    fn no_work_leaves_segments_byte_identical() {
        let mut segments = vec![seg("en", "keep me")];
        // Given a request with no new fields, and even malformed JSON
        postprocess(None, &mut segments);
        postprocess(Some("{not json"), &mut segments);
        postprocess(Some(r#"{"audio_path":"x"}"#), &mut segments);
        // Then segments are untouched (text and keyterms both)
        assert_eq!(segments[0].text, "keep me");
        assert!(segments[0].keyterms.is_none());
    }

    #[test]
    fn full_pipeline_mode_find_replace_keyterms_filler() {
        // Given a mode (legal) with find_replace {"§": "section"}, user
        // find_replace overriding plus an annotate-only entry, a keyterm, and
        // filler filtering on.
        let request_json = r#"{
            "audio_path":"x",
            "mode":"legal",
            "prompt":"custom prompt",
            "keyterms":["acme"],
            "find_replace":[
                {"key":"§","value":"Section","replace":true},
                {"key":"um acme","value":"UM ACME","replace":false}
            ],
            "filter_filler_words":true
        }"#;
        let mut segments = vec![seg("en", "um acme under § 5")];
        // When the pipeline runs
        postprocess(Some(request_json), &mut segments);
        // Then find/replace rewrote "§" -> "Section", filler "um " removed,
        // and "acme" is annotated on the final text.
        assert_eq!(segments[0].text, "acme under Section 5");
        let keyterms = segments[0].keyterms.as_ref().expect("keyterms present");
        // Every offset points into the final text.
        for m in keyterms {
            let start = usize::try_from(m.start_index).unwrap_or(0);
            let end = usize::try_from(m.end_index).unwrap_or(0);
            let slice: String = segments[0]
                .text
                .chars()
                .skip(start)
                .take(end - start)
                .collect();
            assert!(
                !slice.is_empty(),
                "match {start}..{end} must be non-empty in final text"
            );
        }
        // The keyterm "acme" match points at the final "acme" [0,4).
        assert!(
            keyterms
                .iter()
                .any(|m| m.key == "acme" && m.start_index == 0 && m.end_index == 4)
        );
    }

    #[test]
    fn find_replace_then_filler_ordering_invariant() {
        // A keyterm phrase containing a filler word still annotates: the
        // keyterm "um acme" is detected on the pre-filter text, then filler
        // removal runs last, so the final text no longer contains "um" but the
        // keyterm annotation still reports a valid final-text offset.
        let request_json = r#"{
            "audio_path":"x",
            "keyterms":["um acme"],
            "find_replace":[{"key":"acme","value":"ACME Corp","replace":true}],
            "filter_filler_words":true
        }"#;
        let mut segments = vec![seg("en", "um acme report")];
        postprocess(Some(request_json), &mut segments);
        assert_eq!(segments[0].text, "ACME Corp report");
        let keyterms = segments[0].keyterms.as_ref().expect("keyterms present");
        // "um acme" (keyterm) + "acme" (find/replace) both present.
        assert_eq!(keyterms.len(), 2);
        assert!(keyterms.iter().any(|m| m.key == "um acme"));
        assert!(keyterms.iter().any(|m| m.key == "acme" && m.replaced));
        // find/replace match points at the final "ACME Corp" [0,9).
        let replaced = keyterms
            .iter()
            .find(|m| m.replaced)
            .expect("replaced match");
        assert_eq!((replaced.start_index, replaced.end_index), (0, 9));
        assert_eq!(&segments[0].text[0..9], "ACME Corp");
    }

    #[test]
    fn filter_off_preserves_fillers() {
        let request_json = r#"{"audio_path":"x","filter_filler_words":false}"#;
        let mut segments = vec![seg("en", "um hello")];
        postprocess(Some(request_json), &mut segments);
        assert_eq!(segments[0].text, "um hello");
    }

    #[test]
    fn unknown_mode_treated_as_no_mode() {
        let request_json = r#"{"audio_path":"x","mode":"unknown","keyterms":["acme"]}"#;
        let mut segments = vec![seg("en", "the acme report")];
        postprocess(Some(request_json), &mut segments);
        // Unknown mode → no bundle; only the user keyterm applies.
        assert_eq!(segments[0].text, "the acme report");
        let keyterms = segments[0].keyterms.as_ref().expect("keyterms present");
        assert_eq!(keyterms.len(), 1);
        assert_eq!(keyterms[0].key, "acme");
    }

    #[test]
    fn user_find_replace_overrides_mode_entry() {
        let request_json = r#"{
            "audio_path":"x",
            "mode":"legal",
            "find_replace":[{"key":"§","value":"SECTION","replace":true}]
        }"#;
        let mut segments = vec![seg("en", "see § 1")];
        postprocess(Some(request_json), &mut segments);
        assert_eq!(segments[0].text, "see SECTION 1");
    }
}
