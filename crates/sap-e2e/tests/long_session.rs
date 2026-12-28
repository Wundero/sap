use sap_domain::{TranscriptStatus, Word};
use sap_e2e::{
    DEFAULT_DURATION_SECONDS, dialogue_segments, run_fake_long_session,
    run_real_long_session_from_env, validate_report,
};

#[tokio::test]
#[ignore = "local long-session test; requires Postgres, ffmpeg and sherpa-onnx libraries"]
async fn hour_long_two_speaker_webm_through_fake_models() {
    let report = run_fake_long_session(DEFAULT_DURATION_SECONDS)
        .await
        .expect("fake long-session scenario");
    validate_report(&report).expect("structural transcript checks");
    assert!(
        report.duration_ms.abs_diff(3_600_000) <= 1_000,
        "expected about an hour, got {} ms",
        report.duration_ms
    );
    assert_eq!(report.transcript.status, TranscriptStatus::Final);
    assert_eq!(report.transcript.language.as_deref(), Some("en"));
    assert_eq!(report.uploaded_bytes, report.assembled_size_bytes);
    assert_eq!(
        report.enrolled_speaker_ids,
        vec!["long-session-alice", "long-session-bob"]
    );
    assert_eq!(
        report.matched_speaker_ids,
        vec!["long-session-alice", "long-session-bob"]
    );

    let words: Vec<&Word> = report
        .transcript
        .utterances
        .iter()
        .flat_map(|utterance| utterance.words.iter())
        .collect();
    let alpha = words
        .iter()
        .filter(|word| word.text.trim() == "alpha")
        .count();
    let beta = words
        .iter()
        .filter(|word| word.text.trim() == "beta")
        .count();
    assert!(alpha > 0, "expected speaker A words");
    assert!(beta > 0, "expected speaker B words");

    let max_gap = words
        .windows(2)
        .map(|pair| pair[1].start_ms.saturating_sub(pair[0].end_ms))
        .max()
        .unwrap_or(0);
    assert!(
        max_gap >= 120_000,
        "expected a long silence gap, longest was {max_gap} ms"
    );
    let last_end = words.last().map_or(0, |word| word.end_ms);
    assert!(
        last_end > report.duration_ms.saturating_sub(10_000),
        "short trailing window was not transcribed: last word ends at {last_end} ms"
    );

    for utterance in &report.transcript.utterances {
        if utterance.words.is_empty() {
            continue;
        }
        let speaker = utterance
            .speaker
            .as_ref()
            .expect("diarized utterance has a speaker");
        let external = speaker
            .external_id
            .as_deref()
            .expect("matched speaker has an external id");
        let all_alpha = utterance
            .words
            .iter()
            .all(|word| word.text.trim() == "alpha");
        let all_beta = utterance
            .words
            .iter()
            .all(|word| word.text.trim() == "beta");
        if all_alpha {
            assert_eq!(external, "long-session-alice");
        } else if all_beta {
            assert_eq!(external, "long-session-bob");
        }
    }
}

#[tokio::test]
#[ignore = "local real-model test; requires LONG_SESSION_AUDIO and running model services"]
async fn real_model_long_session_from_env() {
    let report = run_real_long_session_from_env()
        .await
        .expect("real-model long-session scenario");
    validate_report(&report).expect("structural transcript checks");
    if !report.enrolled_speaker_ids.is_empty() {
        for expected in &report.enrolled_speaker_ids {
            assert!(
                report.matched_speaker_ids.contains(expected),
                "enrolled speaker {expected} was not matched in {:?}",
                report.matched_speaker_ids
            );
        }
    }
}

#[test]
fn dialogue_schedule_has_long_silences_and_short_trailing_window() {
    let segments = dialogue_segments(120);
    assert!(
        segments
            .iter()
            .any(|segment| segment.voice == sap_e2e::Voice::A)
    );
    assert!(
        segments
            .iter()
            .any(|segment| segment.voice == sap_e2e::Voice::B)
    );
    let gaps: Vec<u64> = segments
        .windows(2)
        .map(|pair| pair[1].start_seconds.saturating_sub(pair[0].end_seconds))
        .collect();
    assert!(gaps.iter().any(|gap| *gap >= 30));
    let last = segments.last().expect("trailing segment");
    assert!(last.end_seconds <= 120 && last.end_seconds >= 118);
    assert!(last.end_seconds - last.start_seconds <= 6);
}
