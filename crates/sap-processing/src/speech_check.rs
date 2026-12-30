//! Loudness second check for audio earshot hears no speech in.

use sap_audio::io::AudioData;
use sap_audio::loudness::{LoudnessConfig, LoudnessSpeechDetector};
use sap_audio::vad::{SpeechSegment, VadDetector};
use sap_domain::{FlagReason, Transcript};

/// Stock phrases models invent for near-silent or noise-only audio.
const STOCK_PHRASES: &[&str] = &[
    "Thank you",
    "Thank you very much",
    "Thank you so much",
    "Thank you for watching",
    "Thanks for watching",
    "Thanks",
    "Okay",
    "OK",
    "Bye",
    "Bye bye",
    "You",
];

/// Result of checking PCM with earshot first and loudness second.
#[derive(Debug, Clone, PartialEq)]
pub enum PcmSpeech {
    /// Earshot found speech.
    Earshot,
    /// Earshot found none, but loudness found speech over a raised background.
    SecondCheck(Vec<SpeechSegment>),
    /// Neither check found speech.
    Silence,
}

fn tokens(text: &str) -> Vec<String> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(|token| token.to_lowercase())
        .collect()
}

/// Whether `text` is nothing but one stock phrase models invent for noise.
#[must_use]
pub fn is_stock_phrase(text: &str) -> bool {
    let text_tokens = tokens(text);
    if text_tokens.is_empty() {
        return false;
    }
    STOCK_PHRASES
        .iter()
        .any(|phrase| tokens(phrase) == text_tokens)
}

/// Runs earshot first, then the loudness second check when earshot hears nothing.
#[must_use]
pub fn check_pcm_speech(pcm: &[i16], config: &LoudnessConfig) -> PcmSpeech {
    let samples: Vec<f32> = pcm
        .iter()
        .map(|sample| f32::from(*sample) / 32_768.0)
        .collect();
    let audio = AudioData {
        sample_rate: 16_000,
        samples,
        channels: 1,
    };
    if !VadDetector::new().detect_speech(&audio).is_empty() {
        return PcmSpeech::Earshot;
    }
    let segments = LoudnessSpeechDetector::new(*config).detect_speech(&audio);
    if segments.is_empty() {
        PcmSpeech::Silence
    } else {
        PcmSpeech::SecondCheck(segments)
    }
}

/// Marks transcript utterances from second-check-only audio as uncertain for review.
pub fn mark_uncertain(transcript: &mut Transcript) {
    for utterance in &mut transcript.utterances {
        utterance.flagged_for_review = true;
        if !utterance
            .flag_reasons
            .contains(&FlagReason::UncertainSpeechDetection)
        {
            utterance
                .flag_reasons
                .push(FlagReason::UncertainSpeechDetection);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_phrases_match_only_as_the_whole_text() {
        assert!(is_stock_phrase(" Thank you."));
        assert!(is_stock_phrase("Okay."));
        assert!(is_stock_phrase("OK!"));
        assert!(is_stock_phrase("thanks for watching"));
        assert!(!is_stock_phrase(""));
        assert!(!is_stock_phrase("Okay, let's go."));
        assert!(!is_stock_phrase("yes"));
        assert!(!is_stock_phrase("no"));
        assert!(!is_stock_phrase("Toplantı yarın. Thank you."));
    }

    #[test]
    fn silence_fails_both_checks() {
        let pcm = vec![0_i16; 16_000];
        assert_eq!(
            check_pcm_speech(&pcm, &LoudnessConfig::default()),
            PcmSpeech::Silence
        );
    }

    #[test]
    fn speech_like_audio_is_heard_by_earshot() {
        let samples = sap_audio::io::generate_speech_like(16_000, 0.5);
        let pcm: Vec<i16> = samples
            .iter()
            .map(|sample| (sample * 32_767.0) as i16)
            .collect();
        assert_eq!(
            check_pcm_speech(&pcm, &LoudnessConfig::default()),
            PcmSpeech::Earshot
        );
    }
}
