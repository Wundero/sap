//! API contract conformance tests.
//!
//! These pin the exact JSON shapes of the transcription request and response
//! types so that a client-side or docs-side change can never silently drift.
//! The shapes here reflect the *implemented* gateway contract (`sap-core`
//! types), which is authoritative over any historical PRD §7 sketch.

use sap_core::types::{
    ContestedSpan, Hypothesis, Segment, SpeakerCluster, SpeakerSource, TranscriptResult,
    TranscriptionRequest,
};
use serde_json::{Value, json};

fn full_segment() -> Segment {
    Segment {
        start: 1.5,
        end: 5.2,
        speaker: SpeakerCluster {
            cluster_id: "spk_1".into(),
            label: Some("Alice".into()),
            confidence: Some(0.95),
        },
        language: "en".into(),
        text: "Hello world".into(),
        confidence: 0.99,
        snr: Some(12.5),
        escalated: true,
        escalation_failed: true,
        agreement_score: Some(0.85),
        flagged_for_review: true,
        hypotheses: Some(vec![Hypothesis {
            model: "whisper-large".into(),
            text: "Hello world".into(),
            confidence: 0.99,
        }]),
        contested_spans: Some(vec![ContestedSpan {
            start_word: 0,
            end_word: 1,
            text: "Hello world".into(),
            margin: 0.45,
        }]),
        channel: None,
        keyterms: None,
    }
}

#[test]
fn segment_full_shape_matches_contract() {
    let v = serde_json::to_value(full_segment()).unwrap();
    let obj = v.as_object().unwrap();

    for key in [
        "start",
        "end",
        "speaker",
        "language",
        "text",
        "confidence",
        "snr",
        "escalated",
        "escalation_failed",
        "agreement_score",
        "flagged_for_review",
        "hypotheses",
        "contested_spans",
    ] {
        assert!(obj.contains_key(key), "segment missing key `{key}`");
    }

    assert!(obj["speaker"].get("cluster_id").is_some());
    assert!(obj["speaker"].get("label").is_some());
    assert!(obj["speaker"].get("confidence").is_some());

    // ContestedSpan uses snake_case rename for word indices.
    let span = &obj["contested_spans"][0];
    assert!(span.get("start_word").is_some());
    assert!(span.get("end_word").is_some());
    assert!(span.get("text").is_some());
    assert!(span.get("margin").is_some());
}

#[test]
fn segment_optional_fields_absent_when_none() {
    let seg = Segment {
        start: 0.0,
        end: 3.0,
        speaker: SpeakerCluster {
            cluster_id: "spk_0".into(),
            label: None,
            confidence: None,
        },
        language: "en".into(),
        text: "Hi".into(),
        confidence: 0.98,
        snr: None,
        escalated: false,
        escalation_failed: false,
        agreement_score: None,
        flagged_for_review: false,
        hypotheses: None,
        contested_spans: None,
        channel: None,
        keyterms: None,
    };
    let s = serde_json::to_string(&seg).unwrap();
    // `contested_spans` is skip_serializing_if None.
    assert!(!s.contains("contested_spans"));
}

#[test]
fn transcript_result_top_level_keys() {
    let result = TranscriptResult {
        job_id: sap_core::types::JobId::new(),
        segments: vec![full_segment()],
        dominant_language: Some("en".into()),
        duration_seconds: 2.5,
        completed_at: chrono::Utc::now(),
    };
    let v = serde_json::to_value(&result).unwrap();
    let obj = v.as_object().unwrap();

    for key in [
        "job_id",
        "segments",
        "dominant_language",
        "duration_seconds",
        "completed_at",
    ] {
        assert!(obj.contains_key(key), "result missing key `{key}`");
    }
    assert!(obj["segments"].is_array());
}

#[test]
fn transcription_request_defaults_null_fields() {
    let req = TranscriptionRequest {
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
    };
    let v = serde_json::to_value(&req).unwrap();
    let obj = v.as_object().unwrap();

    assert_eq!(obj["audio_path"], json!("x"));
    assert_eq!(obj["num_speakers"], Value::Null);
    assert_eq!(obj["webhook_url"], Value::Null);
    assert_eq!(obj["escalation_width"], Value::Null);
    assert_eq!(obj["qa_flag_threshold"], Value::Null);
    // speaker_source is skipped when absent.
    assert!(!obj.contains_key("speaker_source"));
}

#[test]
fn transcription_request_rejects_missing_audio_path() {
    let r: Result<TranscriptionRequest, _> = serde_json::from_str("{}");
    assert!(r.is_err(), "audio_path is required");
}

#[test]
fn speaker_source_tagged_union_discriminates_by_type() {
    let src = SpeakerSource::InCluster {
        ids: Some(vec!["spk-1".into()]),
        enrollment_confidence_floor: Some(0.9),
        enrollment_sample_cap: Some(10),
    };
    let v = serde_json::to_value(&src).unwrap();
    assert_eq!(v["type"], json!("in_cluster"));
    assert_eq!(v["ids"], json!(["spk-1"]));

    let api = serde_json::from_str::<SpeakerSource>(
        r#"{"type":"external_api","user_ids":["u1"],"api_base_url":"https://s.example.com"}"#,
    )
    .unwrap();
    assert!(matches!(api, SpeakerSource::ExternalApi { .. }));

    let pg = serde_json::from_str::<SpeakerSource>(
        r#"{"type":"external_postgres","user_ids":["u1"],"postgres_url":"postgres://h/db","table_name":"speakers","user_id_column":"user_id","audio_snippet_column":"audio_snippet"}"#,
    )
    .unwrap();
    assert!(matches!(pg, SpeakerSource::ExternalPostgres { .. }));
}

#[test]
fn segment_roundtrips_exactly() {
    let seg = full_segment();
    let json = serde_json::to_string(&seg).unwrap();
    let back: Segment = serde_json::from_str(&json).unwrap();
    assert_eq!(seg, back);
}

#[test]
fn webhook_url_validation_rejects_ssrf_targets() {
    // The gateway rejects these before enqueueing; the guard lives in sap-core.
    for bad in [
        "file:///etc/passwd",
        "http://localhost:3000",
        "http://127.0.0.1:6379",
        "http://169.254.169.254/latest/meta-data",
        "http://10.0.0.1",
        "http://192.168.1.1",
        "http://[::1]",
    ] {
        assert!(
            sap_core::security::validate_webhook_url(bad, false).is_err(),
            "should reject {bad}"
        );
    }
    assert!(sap_core::security::validate_webhook_url("https://example.com/hook", false).is_ok());
}
