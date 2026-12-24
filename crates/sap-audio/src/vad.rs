use std::borrow::Cow;

use crate::io::{self, AudioData};

/// A detected speech segment with start and end times in seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct SpeechSegment {
    pub start: f64,
    pub end: f64,
}

/// Earshot-based voice activity detector.
#[derive(Debug, Default, Clone, Copy)]
pub struct VadDetector;

impl VadDetector {
    /// Create a new VAD detector.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Detect speech segments in the audio data using `earshot`.
    ///
    /// Audio is resampled to 16 kHz mono if necessary, then scored in 256-sample
    /// frames (16 ms). A frame with score `>= 0.5` is treated as speech.
    /// Hysteresis requires at least 7 consecutive speech frames to open a
    /// segment and at least 13 consecutive silence frames to close one.
    #[must_use]
    #[tracing::instrument(level = "debug", skip_all, fields(samples = audio.samples.len(), sample_rate = audio.sample_rate))]
    pub fn detect_speech(&self, audio: &AudioData) -> Vec<SpeechSegment> {
        const FRAME_LEN: usize = 256;
        const FRAME_SECONDS: f64 = 0.016;
        const MIN_SPEECH_FRAMES: usize = 7;
        const MIN_SILENCE_FRAMES: usize = 13;

        let samples: Cow<'_, [f32]> = if audio.sample_rate == 16_000 {
            Cow::Borrowed(&audio.samples)
        } else {
            Cow::Owned(io::resample(&audio.samples, audio.sample_rate, 16_000))
        };

        if samples.len() < FRAME_LEN {
            return Vec::new();
        }

        let mut detector = earshot::Detector::default();
        let mut frame = [0.0_f32; FRAME_LEN];

        let mut segments = Vec::new();
        let mut in_speech = false;
        let mut speech_start_idx = 0_usize;
        let mut speech_frame_count = 0_usize;
        let mut silence_frame_count = 0_usize;

        let frame_count = samples.len().div_ceil(FRAME_LEN);

        for i in 0..frame_count {
            let start = i * FRAME_LEN;
            let end = (start + FRAME_LEN).min(samples.len());
            frame.fill(0.0);
            frame[..end - start].copy_from_slice(&samples[start..end]);

            let is_speech = detector.predict(&frame[..]).as_f32() >= 0.5;

            if is_speech {
                if !in_speech {
                    speech_frame_count += 1;
                    if speech_frame_count >= MIN_SPEECH_FRAMES {
                        in_speech = true;
                        speech_start_idx = i + 1 - speech_frame_count;
                        silence_frame_count = 0;
                    }
                } else {
                    silence_frame_count = 0;
                }
            } else if in_speech {
                silence_frame_count += 1;
                if silence_frame_count >= MIN_SILENCE_FRAMES {
                    segments.push(SpeechSegment {
                        start: speech_start_idx as f64 * FRAME_SECONDS,
                        end: (i + 1 - silence_frame_count) as f64 * FRAME_SECONDS,
                    });
                    in_speech = false;
                    speech_frame_count = 0;
                }
            } else {
                speech_frame_count = 0;
            }
        }

        if in_speech {
            segments.push(SpeechSegment {
                start: speech_start_idx as f64 * FRAME_SECONDS,
                end: frame_count as f64 * FRAME_SECONDS,
            });
        }

        segments
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io;

    const SAMPLE_RATE: u32 = 16_000;

    fn audio(sample_rate: u32, samples: Vec<f32>) -> AudioData {
        AudioData {
            sample_rate,
            samples,
            channels: 1,
        }
    }

    #[test]
    fn silence_produces_no_segments() {
        let audio = audio(SAMPLE_RATE, io::generate_silence(SAMPLE_RATE, 1.0));
        let detector = VadDetector::new();
        let segments = detector.detect_speech(&audio);
        assert!(
            segments.is_empty(),
            "expected no speech segments in silence, got {segments:?}"
        );
    }

    #[test]
    fn speech_like_produces_segments() {
        let audio = audio(SAMPLE_RATE, io::generate_speech_like(SAMPLE_RATE, 0.5));
        let detector = VadDetector::new();
        let segments = detector.detect_speech(&audio);
        assert!(
            !segments.is_empty(),
            "expected at least one speech segment for speech-like signal"
        );
        let total_detected: f64 = segments.iter().map(|s| s.end - s.start).sum();
        assert!(
            total_detected > 0.3,
            "detected speech ({total_detected:.3}s) should cover most of 0.5s audio"
        );
    }

    #[test]
    fn speech_silence_speech_produces_two_segments() {
        let mut samples = Vec::new();
        samples.extend(io::generate_speech_like(SAMPLE_RATE, 0.3));
        samples.extend(io::generate_silence(SAMPLE_RATE, 0.3));
        samples.extend(io::generate_speech_like(SAMPLE_RATE, 0.3));

        let audio = audio(SAMPLE_RATE, samples);
        let detector = VadDetector::new();
        let segments = detector.detect_speech(&audio);
        assert!(
            segments.len() >= 2,
            "expected at least 2 speech segments, got {}: {segments:?}",
            segments.len()
        );
    }

    #[test]
    fn non_16khz_audio_produces_segments() {
        let audio = audio(44_100, io::generate_speech_like(44_100, 0.5));
        let detector = VadDetector::new();
        let segments = detector.detect_speech(&audio);
        assert!(
            !segments.is_empty(),
            "expected at least one segment after resampling 44.1 kHz to 16 kHz"
        );
    }
}
