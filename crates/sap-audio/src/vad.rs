use crate::io::AudioData;

/// A detected speech segment with start and end times in seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct SpeechSegment {
    pub start: f64,
    pub end: f64,
}

/// Energy-based VAD detector.
pub struct VadDetector {
    sample_rate: u32,
    energy_threshold: f32,
    min_speech_frames: usize,
    min_silence_frames: usize,
}

impl VadDetector {
    /// Create a new VAD detector with default thresholds.
    /// - frame size: 20ms
    /// - energy threshold: 0.01 (RMS)
    /// - min speech duration: 100ms
    /// - min silence duration: 200ms
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate,
            energy_threshold: 0.01,
            min_speech_frames: (0.100_f64 / 0.020).ceil() as usize, // 100ms / 20ms = 5 frames
            min_silence_frames: (0.200_f64 / 0.020).ceil() as usize, // 200ms / 20ms = 10 frames
        }
    }

    /// Detect speech segments in the audio data.
    #[must_use]
    pub fn detect_speech(&self, audio: &AudioData) -> Vec<SpeechSegment> {
        let frame_size = (f64::from(self.sample_rate) * 0.020) as usize; // 20ms frames
        if frame_size == 0 || audio.samples.is_empty() {
            return vec![];
        }

        let frames: Vec<bool> = audio
            .samples
            .chunks(frame_size)
            .map(|chunk| {
                let rms = (chunk.iter().map(|&s| s * s).sum::<f32>() / chunk.len() as f32).sqrt();
                rms > self.energy_threshold
            })
            .collect();

        let frame_duration = frame_size as f64 / f64::from(audio.sample_rate);
        let mut segments = Vec::new();
        let mut in_speech = false;
        let mut speech_start = 0_usize;
        let mut speech_frame_count = 0_usize;
        let mut silence_frame_count = 0_usize;

        for (i, &is_speech) in frames.iter().enumerate() {
            if is_speech {
                if !in_speech {
                    speech_frame_count += 1;
                    if speech_frame_count >= self.min_speech_frames {
                        in_speech = true;
                        speech_start = i + 1 - speech_frame_count;
                        silence_frame_count = 0;
                    }
                } else {
                    silence_frame_count = 0;
                }
            } else {
                if in_speech {
                    silence_frame_count += 1;
                    if silence_frame_count >= self.min_silence_frames {
                        let start = speech_start as f64 * frame_duration;
                        let end = (i + 1 - silence_frame_count) as f64 * frame_duration;
                        segments.push(SpeechSegment { start, end });
                        in_speech = false;
                        speech_frame_count = 0;
                    }
                } else {
                    speech_frame_count = 0;
                }
            }
        }

        // Handle trailing speech
        if in_speech {
            let start = speech_start as f64 * frame_duration;
            let end = frames.len() as f64 * frame_duration;
            segments.push(SpeechSegment { start, end });
        }

        segments
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io;

    const SAMPLE_RATE: u32 = 16000;

    #[test]
    fn silence_produces_no_segments() {
        let audio = AudioData {
            sample_rate: SAMPLE_RATE,
            samples: io::generate_silence(SAMPLE_RATE, 1.0),
            channels: 1,
        };
        let detector = VadDetector::new(SAMPLE_RATE);
        let segments = detector.detect_speech(&audio);
        assert!(
            segments.is_empty(),
            "expected no speech segments in silence, got {segments:?}"
        );
    }

    #[test]
    fn loud_tone_produces_segments() {
        // Generate loud tone at amplitude 0.8
        let samples: Vec<f32> = io::generate_sine_wave(440.0, SAMPLE_RATE, 0.5)
            .into_iter()
            .map(|s| s * 0.8)
            .collect();
        let audio = AudioData {
            sample_rate: SAMPLE_RATE,
            samples,
            channels: 1,
        };
        let detector = VadDetector::new(SAMPLE_RATE);
        let segments = detector.detect_speech(&audio);
        assert!(
            !segments.is_empty(),
            "expected at least one speech segment for loud tone"
        );
        // Segment should cover most of the audio
        let total_detected: f64 = segments.iter().map(|s| s.end - s.start).sum();
        assert!(
            total_detected > 0.3,
            "detected speech ({total_detected:.3}s) should cover most of 0.5s audio"
        );
    }

    #[test]
    fn speech_silence_speech_produces_two_segments() {
        let mut samples = Vec::new();
        // 0.3s loud tone
        samples.extend(
            io::generate_sine_wave(440.0, SAMPLE_RATE, 0.3)
                .into_iter()
                .map(|s| s * 0.8),
        );
        // 0.3s silence
        samples.extend(io::generate_silence(SAMPLE_RATE, 0.3));
        // 0.3s loud tone
        samples.extend(
            io::generate_sine_wave(440.0, SAMPLE_RATE, 0.3)
                .into_iter()
                .map(|s| s * 0.8),
        );

        let audio = AudioData {
            sample_rate: SAMPLE_RATE,
            samples,
            channels: 1,
        };
        let detector = VadDetector::new(SAMPLE_RATE);
        let segments = detector.detect_speech(&audio);
        assert!(
            segments.len() >= 2,
            "expected at least 2 speech segments, got {}: {segments:?}",
            segments.len()
        );
    }
}
