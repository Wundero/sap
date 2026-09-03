//! Tests for the partial/final text event relay and turn transcript
//! accumulation. Drives `parse_model_message` + `TranscriptAccumulator`
//! directly (no sockets) — forwarding to clients is exercised in E2E.

use live_gateway::event_relay::{TranscriptAccumulator, is_text_event, parse_model_message};
use live_gateway::model_router::ModelType;
use sap_live_core::events::{LiveEvent, WordRef};

#[test]
fn test_partial_parsed() {
    let event =
        parse_model_message(r#"{"type":"partial_text","text":"hello","ts":1.5,"word_refs":null}"#);
    assert!(matches!(&event, Some(LiveEvent::PartialText { text, .. }) if text == "hello"));
    assert!(event.as_ref().is_some_and(is_text_event));
}

#[test]
fn test_final_parsed() {
    let event =
        parse_model_message(r#"{"type":"final_text","text":"done","ts":2.0,"word_refs":null}"#);
    assert!(matches!(&event, Some(LiveEvent::FinalText { text, .. }) if text == "done"));
    assert!(event.as_ref().is_some_and(is_text_event));
}

#[test]
fn test_unknown_type_rejected() {
    assert_eq!(parse_model_message(r#"{"type":"bogus","x":1}"#), None);
}

#[test]
fn test_word_refs_passthrough() {
    let raw = r#"{"type":"partial_text","text":"hi there","ts":3.0,"word_refs":[{"word":"hi","start":0.5,"end":0.9,"confidence":0.97}]}"#;
    let expected = WordRef {
        word: "hi".into(),
        start: 0.5,
        end: 0.9,
        confidence: 0.97,
    };
    match parse_model_message(raw) {
        Some(LiveEvent::PartialText {
            word_refs: Some(refs),
            ..
        }) => assert_eq!(refs, vec![expected]),
        other => panic!("expected partial text with word refs, got {other:?}"),
    }
}

#[test]
fn test_final_stored_in_transcript() {
    let mut acc = TranscriptAccumulator::new();
    acc.begin_turn("turn-0".into(), None, 1.0, ModelType::Fallback);
    acc.finish_turn(Some("final text".into()), 4.2);
    let turns = acc.turns();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].final_text.as_deref(), Some("final text"));
    assert_eq!(turns[0].end_ts, 4.2);
}

#[test]
fn test_turn_transcript_accumulates_across_turns() {
    let mut acc = TranscriptAccumulator::new();
    acc.begin_turn("t0".into(), None, 0.0, ModelType::Fallback);
    acc.finish_turn(Some("first".into()), 1.0);
    acc.begin_turn("t1".into(), Some("en".into()), 2.0, ModelType::Fallback);
    acc.finish_turn(Some("second".into()), 3.0);
    let turns = acc.turns();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].turn_index, 0);
    assert_eq!(turns[1].turn_index, 1);
    assert_eq!(turns[0].final_text.as_deref(), Some("first"));
    assert_eq!(turns[1].final_text.as_deref(), Some("second"));
}

#[test]
fn test_turn_transcript_language_and_model_type() {
    let mut acc = TranscriptAccumulator::new();
    let transcript = acc.begin_turn(
        "t0".into(),
        Some("en".into()),
        0.0,
        ModelType::Fast {
            language: "en".into(),
        },
    );
    assert_eq!(transcript.turn_index, 0);
    assert_eq!(transcript.turn_id, "t0");
    assert_eq!(transcript.language.as_deref(), Some("en"));
    assert_eq!(
        transcript.model_type,
        ModelType::Fast {
            language: "en".into()
        }
    );
}
