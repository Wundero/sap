//! Conversion from tinyasr words/events to canonical SAP transcripts and stream events.

use sap_domain::{Transcript, TranscriptStatus, Utterance, Word};
use sap_processing::StreamEvent;

/// Builds a final transcript from the piece-by-piece tinyasr result.
pub(crate) fn transcript_from_pieces(
    language: &str,
    pieces: Vec<Vec<tinyasr::Word>>,
    warnings: Vec<String>,
) -> Transcript {
    let utterances = pieces
        .into_iter()
        .filter_map(|words| utterance_from_words(&words))
        .collect();
    Transcript {
        language_evidence: None,
        status: TranscriptStatus::Final,
        language: Some(language.to_owned()),
        utterances,
        model_provenance: Vec::new(),
        skipped_speaker_ids: Vec::new(),
        warnings,
        languages: Vec::new(),
        skipped_audio_ms: 0,
        speech_disagreements: Vec::new(),
        second_check_model_ms: None,
        invented_text_removed: Default::default(),
    }
}

fn utterance_from_words(words: &[tinyasr::Word]) -> Option<Utterance> {
    if words.is_empty() {
        return None;
    }
    let mut domain_words = Vec::with_capacity(words.len());
    let mut text = String::new();
    let mut start_ms = u64::MAX;
    let mut end_ms = 0_u64;
    for word in words {
        if word.text.is_empty() {
            continue;
        }
        let start = seconds_to_ms(word.start);
        let end = seconds_to_ms(word.end).max(start);
        if !text.is_empty() && !word.join {
            text.push(' ');
        }
        text.push_str(&word.text);
        let prefixed = if domain_words.is_empty() || word.join {
            word.text.clone()
        } else {
            format!(" {}", word.text)
        };
        domain_words.push(Word {
            id: uuid::Uuid::new_v4(),
            start_ms: start,
            end_ms: end,
            text: prefixed,
            confidence: None,
            estimated: false,
        });
        start_ms = start_ms.min(start);
        end_ms = end_ms.max(end);
    }
    if domain_words.is_empty() {
        return None;
    }
    Some(Utterance {
        id: uuid::Uuid::new_v4(),
        start_ms: start_ms.min(end_ms),
        end_ms,
        text,
        speaker: None,
        words: domain_words,
        agreement_score: None,
        flagged_for_review: false,
        contested_spans: Vec::new(),
        keyterms: Vec::new(),
        echo: None,
        language: None,
        language_confidence: None,
        language_source: None,
        confidence_score: None,
        flag_reasons: Vec::new(),
    })
}

/// Maps tinyasr session events to SAP streaming events.
pub(crate) fn events_to_stream_events(
    events: Vec<tinyasr::Event>,
    language: &str,
) -> Vec<StreamEvent> {
    let mut output = Vec::new();
    for event in events {
        match event {
            tinyasr::Event::Partial { open, tail } => {
                let words = open.into_iter().chain(tail).collect::<Vec<_>>();
                output.push(StreamEvent::Partial {
                    text: words_text(&words),
                });
            }
            tinyasr::Event::Commit(words) | tinyasr::Event::Replace(words) => {
                let text = words_text(&words);
                if !text.is_empty() {
                    output.push(StreamEvent::Final {
                        text,
                        language: Some(language.to_owned()),
                    });
                    output.push(StreamEvent::TurnEnd);
                }
            }
            tinyasr::Event::Eou { .. } => {}
        }
    }
    output
}

fn words_text(words: &[tinyasr::Word]) -> String {
    let mut text = String::new();
    for word in words {
        if !text.is_empty() && !word.join {
            text.push(' ');
        }
        text.push_str(&word.text);
    }
    text
}

fn seconds_to_ms(seconds: f32) -> u64 {
    if !seconds.is_finite() || seconds <= 0.0 {
        return 0;
    }
    (f64::from(seconds) * 1000.0).round() as u64
}

#[cfg(test)]
mod tests {
    use sap_domain::TranscriptStatus;
    use sap_processing::StreamEvent;

    use super::{events_to_stream_events, transcript_from_pieces};
    use tinyasr::{Event, Word};

    fn word(text: &str, start: f32, end: f32, join: bool) -> Word {
        Word {
            text: text.into(),
            start,
            end,
            join,
        }
    }

    #[test]
    fn converts_tinyasr_words_to_timed_utterances() {
        let pieces = vec![
            vec![
                word("Hello,", 0.5, 0.9, false),
                word("world", 1.0, 1.4, false),
            ],
            Vec::new(),
            vec![word("next", 2.0, 2.2, false), word("!", 2.2, 2.2, true)],
        ];
        let transcript = transcript_from_pieces("en", pieces, Vec::new());
        assert_eq!(transcript.status, TranscriptStatus::Final);
        assert_eq!(transcript.language.as_deref(), Some("en"));
        assert_eq!(transcript.utterances.len(), 2);
        assert_eq!(transcript.utterances[0].text, "Hello, world");
        assert_eq!(transcript.utterances[0].start_ms, 500);
        assert_eq!(transcript.utterances[0].end_ms, 1400);
        assert_eq!(transcript.utterances[0].words[1].text, " world");
        assert_eq!(transcript.utterances[0].words[1].start_ms, 1000);
        assert_eq!(transcript.utterances[1].text, "next!");
        assert_eq!(transcript.utterances[1].words[1].text, "!");
    }

    #[test]
    fn maps_partial_commit_replace_and_eou_events() {
        let events = vec![
            Event::Partial {
                open: vec![word("hel", 0.1, 0.2, false)],
                tail: vec![word("lo", 0.2, 0.3, true)],
            },
            Event::Commit(vec![word("Hello.", 0.1, 0.4, false)]),
            Event::Replace(vec![
                word("Hello", 0.1, 0.4, false),
                word("there.", 0.5, 0.7, false),
            ]),
            Event::Eou { at: 0.4, p: 0.9 },
        ];
        let mapped = events_to_stream_events(events, "sr-Latn");
        assert_eq!(
            mapped,
            vec![
                StreamEvent::Partial {
                    text: "hello".into()
                },
                StreamEvent::Final {
                    text: "Hello.".into(),
                    language: Some("sr-Latn".into())
                },
                StreamEvent::TurnEnd,
                StreamEvent::Final {
                    text: "Hello there.".into(),
                    language: Some("sr-Latn".into())
                },
                StreamEvent::TurnEnd,
            ]
        );
    }
}
