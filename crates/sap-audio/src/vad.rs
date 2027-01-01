use std::borrow::Cow;

use crate::io::{self, AudioData};

const FRAME_LEN: usize = 256;
const FRAME_SECONDS: f64 = 0.016;
const MIN_SPEECH_FRAMES: usize = 7;
const MIN_SILENCE_FRAMES: usize = 13;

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
        let samples: Cow<'_, [f32]> = if audio.sample_rate == 16_000 {
            Cow::Borrowed(&audio.samples)
        } else {
            Cow::Owned(io::resample(&audio.samples, audio.sample_rate, 16_000))
        };

        if samples.len() < FRAME_LEN {
            return Vec::new();
        }

        let mut detector = StreamingVadDetector::new();
        let mut segments = detector.push(&samples);
        segments.extend(detector.finish());
        segments
    }
}

/// Incremental earshot detector that keeps frame and hysteresis state between pushes.
pub struct StreamingVadDetector {
    detector: earshot::Detector,
    frame: [f32; FRAME_LEN],
    frame_fill: usize,
    processed_frames: usize,
    in_speech: bool,
    speech_start_idx: usize,
    speech_frame_count: usize,
    silence_frame_count: usize,
}

impl Default for StreamingVadDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamingVadDetector {
    /// Creates a new streaming detector at the start of the audio stream.
    #[must_use]
    pub fn new() -> Self {
        Self {
            detector: earshot::Detector::default(),
            frame: [0.0; FRAME_LEN],
            frame_fill: 0,
            processed_frames: 0,
            in_speech: false,
            speech_start_idx: 0,
            speech_frame_count: 0,
            silence_frame_count: 0,
        }
    }

    /// Pushes 16 kHz mono samples and returns any segments closed by this input.
    pub fn push(&mut self, samples: &[f32]) -> Vec<SpeechSegment> {
        let mut segments = Vec::new();
        let mut offset = 0;
        while offset < samples.len() {
            let available = FRAME_LEN - self.frame_fill;
            let take = available.min(samples.len() - offset);
            self.frame[self.frame_fill..self.frame_fill + take]
                .copy_from_slice(&samples[offset..offset + take]);
            self.frame_fill += take;
            offset += take;
            if self.frame_fill == FRAME_LEN {
                self.process_frame(&mut segments);
                self.frame_fill = 0;
            }
        }
        segments
    }

    /// Flushes a trailing partial frame and any open speech segment.
    #[must_use]
    pub fn finish(mut self) -> Vec<SpeechSegment> {
        let mut segments = Vec::new();
        if self.frame_fill > 0 {
            self.frame[self.frame_fill..].fill(0.0);
            self.frame_fill = 0;
            self.process_frame(&mut segments);
        }
        if self.in_speech {
            segments.push(SpeechSegment {
                start: self.speech_start_idx as f64 * FRAME_SECONDS,
                end: self.processed_frames as f64 * FRAME_SECONDS,
            });
            self.in_speech = false;
        }
        segments
    }

    /// Whether the detector is currently inside a speech segment.
    #[must_use]
    pub const fn in_speech(&self) -> bool {
        self.in_speech
    }

    /// Start time of the currently open speech segment, when inside speech.
    #[must_use]
    pub fn speech_start_seconds(&self) -> Option<f64> {
        self.in_speech
            .then_some(self.speech_start_idx as f64 * FRAME_SECONDS)
    }

    /// End time of the confirmed speech seen so far in the open segment.
    ///
    /// Excludes trailing silence frames still waiting for the close hysteresis.
    #[must_use]
    pub fn active_speech_end_seconds(&self) -> Option<f64> {
        self.in_speech.then_some(
            self.processed_frames
                .saturating_sub(self.silence_frame_count) as f64
                * FRAME_SECONDS,
        )
    }

    /// Earliest buffered time that may begin the next speech segment.
    ///
    /// Includes pending hysteresis frames (`MIN_SPEECH_FRAMES`) and samples
    /// still waiting for a full frame, so callers can retain audio across push
    /// boundaries without losing an onset.
    #[must_use]
    pub fn pending_speech_start_seconds(&self) -> Option<f64> {
        if self.in_speech {
            return self.speech_start_seconds();
        }
        if self.speech_frame_count == 0 && self.frame_fill == 0 {
            return None;
        }
        let first_frame = self
            .processed_frames
            .saturating_sub(self.speech_frame_count);
        Some(first_frame as f64 * FRAME_SECONDS)
    }

    /// Seconds of audio consumed so far, including a partial buffered frame.
    #[must_use]
    pub fn processed_seconds(&self) -> f64 {
        (self.processed_frames * FRAME_LEN + self.frame_fill) as f64 / 16_000.0
    }

    fn process_frame(&mut self, segments: &mut Vec<SpeechSegment>) {
        let frame_index = self.processed_frames;
        self.processed_frames += 1;
        let is_speech = self.detector.predict(&self.frame[..]).as_f32() >= 0.5;
        if is_speech {
            if !self.in_speech {
                self.speech_frame_count += 1;
                if self.speech_frame_count >= MIN_SPEECH_FRAMES {
                    self.in_speech = true;
                    self.speech_start_idx = frame_index + 1 - self.speech_frame_count;
                    self.silence_frame_count = 0;
                }
            } else {
                self.silence_frame_count = 0;
            }
        } else if self.in_speech {
            self.silence_frame_count += 1;
            if self.silence_frame_count >= MIN_SILENCE_FRAMES {
                segments.push(SpeechSegment {
                    start: self.speech_start_idx as f64 * FRAME_SECONDS,
                    end: (frame_index + 1 - self.silence_frame_count) as f64 * FRAME_SECONDS,
                });
                self.in_speech = false;
                self.speech_frame_count = 0;
            }
        } else {
            self.speech_frame_count = 0;
        }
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

    #[test]
    fn streaming_vad_matches_batch_detection() {
        let mut samples = io::generate_speech_like(SAMPLE_RATE, 0.5);
        samples.extend(io::generate_silence(SAMPLE_RATE, 0.4));
        samples.extend(io::generate_speech_like(SAMPLE_RATE, 0.6));

        let batch = VadDetector::new().detect_speech(&audio(SAMPLE_RATE, samples.clone()));
        let mut streaming = StreamingVadDetector::new();
        let mut streamed = Vec::new();
        for chunk in samples.chunks(1000) {
            streamed.extend(streaming.push(chunk));
        }
        streamed.extend(streaming.finish());
        assert_eq!(streamed.len(), batch.len());
        for (left, right) in streamed.iter().zip(&batch) {
            assert!((left.start - right.start).abs() < 1e-9);
            assert!((left.end - right.end).abs() < 1e-9);
        }
    }

    #[test]
    fn streaming_vad_exposes_active_speech_start() {
        let mut streaming = StreamingVadDetector::new();
        let speech = io::generate_speech_like(SAMPLE_RATE, 0.5);
        assert!(streaming.push(&speech).is_empty());
        assert!(streaming.in_speech());
        assert!(streaming.speech_start_seconds().is_some());
        assert!(streaming.processed_seconds() > 0.0);
        let finished = streaming.finish();
        assert!(!finished.is_empty());
    }
}
