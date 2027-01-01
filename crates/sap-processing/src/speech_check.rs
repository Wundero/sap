//! Loudness second check for audio earshot hears no speech in.

use sap_audio::io::AudioData;
use sap_audio::loudness::{LoudnessConfig, LoudnessSpeechDetector};
use sap_audio::vad::{SpeechSegment, VadDetector};
use sap_domain::{FlagReason, Transcript};

/// Stock phrases models invent for near-silent or noise-only audio.
///
/// Single words that are plausible real replies ("Okay", "Bye", "Thanks", "You")
/// are intentionally not suppressed.
const STOCK_PHRASES: &[&str] = &[
    "Thank you",
    "Thank you very much",
    "Thank you so much",
    "Thank you for watching",
    "Thanks for watching",
];

/// Audio below this dBFS level is treated as true silence and may be skipped.
///
/// Quiet rooms and quiet speech sit well above this floor and are forwarded.
pub const ABSOLUTE_SILENCE_DB: f32 = -80.0;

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

/// Mean-square level of 16-bit mono PCM in dBFS.
#[must_use]
pub fn pcm_level_db(pcm: &[i16]) -> f32 {
    if pcm.is_empty() {
        return -120.0;
    }
    let mean_square = pcm
        .iter()
        .map(|sample| {
            let value = f64::from(*sample) / 32_768.0;
            value * value
        })
        .sum::<f64>()
        / pcm.len() as f64;
    (10.0 * mean_square.max(1e-12).log10()) as f32
}

/// Whether PCM is truly below the absolute silence floor.
#[must_use]
pub fn is_below_silence_floor(pcm: &[i16]) -> bool {
    pcm.is_empty() || pcm_level_db(pcm) < ABSOLUTE_SILENCE_DB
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
        assert!(is_stock_phrase("thanks for watching"));
        assert!(!is_stock_phrase("Okay."));
        assert!(!is_stock_phrase("Bye."));
        assert!(!is_stock_phrase("Thanks."));
        assert!(!is_stock_phrase("You"));
        assert!(!is_stock_phrase(""));
        assert!(!is_stock_phrase("Okay, let's go."));
        assert!(!is_stock_phrase("yes"));
        assert!(!is_stock_phrase("no"));
        assert!(!is_stock_phrase("Toplantı yarın. Thank you."));
    }

    #[test]
    fn silence_floor_skips_only_digital_silence_and_leaves_quiet_rooms() {
        assert!(is_below_silence_floor(&vec![0_i16; 8_000]));
        assert!(is_below_silence_floor(&[]));
        let quiet_room: Vec<i16> = (0..8_000)
            .map(|index| if index % 2 == 0 { 25 } else { -25 })
            .collect();
        assert!(!is_below_silence_floor(&quiet_room));
        let noisy_level = 10_f32.powf(-62.0 / 20.0) * 32_768.0;
        assert!(!is_below_silence_floor(&vec![noisy_level as i16; 8_000]));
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
