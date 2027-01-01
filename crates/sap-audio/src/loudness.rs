//! Loudness-based speech detection over a raised steady background.
//!
//! Earshot can miss quiet or distant speech over a fan, air conditioner, or
//! other steady noise. This detector only applies when the quietest windows
//! form a raised floor, then looks for voiced runs clearly above that floor.

use crate::io::{self, AudioData};
use crate::vad::SpeechSegment;

/// Frame length in samples at 16 kHz (20 ms).
const FRAME_SAMPLES: usize = 320;
/// Frame length in seconds at 16 kHz.
const FRAME_SECONDS: f64 = 0.02;
/// Frames averaged into one 100 ms window.
const WINDOW_FRAMES: usize = 5;
/// Lowest window level treated as a raised steady background.
pub const DEFAULT_RAISED_FLOOR_DB: f32 = -45.0;
/// How far above the floor a window must sit.
pub const DEFAULT_MARGIN_DB: f32 = 4.0;
/// Default minimum voiced run length in milliseconds.
pub const DEFAULT_MIN_RUN_MS: u64 = 300;
/// Share of frames in a run that must themselves sit above the threshold.
pub const DEFAULT_LOUD_FRAME_SHARE: f32 = 0.75;
/// Floor percentile among sorted 100 ms window levels.
const FLOOR_PERCENTILE: f32 = 0.1;

/// Configurable thresholds for the loudness second check.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LoudnessConfig {
    /// Lowest quiet-window floor that enables the second check, in dBFS.
    pub raised_floor_db: f32,
    /// Minimum level above the floor for a voiced window, in dB.
    pub margin_db: f32,
    /// Minimum continuous voiced run duration in milliseconds.
    pub min_run_ms: u64,
    /// Minimum share of 20 ms frames above the floor inside an accepted run.
    pub loud_frame_share: f32,
}

impl Default for LoudnessConfig {
    fn default() -> Self {
        Self {
            raised_floor_db: DEFAULT_RAISED_FLOOR_DB,
            margin_db: DEFAULT_MARGIN_DB,
            min_run_ms: DEFAULT_MIN_RUN_MS,
            loud_frame_share: DEFAULT_LOUD_FRAME_SHARE,
        }
    }
}

impl LoudnessConfig {
    /// Validates threshold ranges.
    ///
    /// # Errors
    ///
    /// Returns a generic message when a threshold is non-finite or out of range.
    pub fn validate(&self) -> Result<(), String> {
        if !self.raised_floor_db.is_finite() || self.raised_floor_db > 0.0 {
            return Err("raised_floor_db must be a finite value at or below 0".into());
        }
        if !self.margin_db.is_finite() || !(0.0..=60.0).contains(&self.margin_db) {
            return Err("margin_db must be between 0 and 60".into());
        }
        if self.min_run_ms == 0 || self.min_run_ms > 60_000 {
            return Err("min_run_ms must be between 1 and 60000".into());
        }
        if !self.loud_frame_share.is_finite() || !(0.0..=1.0).contains(&self.loud_frame_share) {
            return Err("loud_frame_share must be between 0 and 1".into());
        }
        Ok(())
    }
}

/// Batch loudness second-check detector for 16 kHz mono audio.
#[derive(Debug, Clone, Copy, Default)]
pub struct LoudnessSpeechDetector {
    config: LoudnessConfig,
}

impl LoudnessSpeechDetector {
    /// Creates a detector with explicit thresholds.
    #[must_use]
    pub const fn new(config: LoudnessConfig) -> Self {
        Self { config }
    }

    /// Detects voiced segments over a raised steady background.
    #[must_use]
    pub fn detect_speech(&self, audio: &AudioData) -> Vec<SpeechSegment> {
        let samples = if audio.sample_rate == 16_000 {
            audio.samples.as_slice()
        } else {
            return self.detect_owned(&io::resample(&audio.samples, audio.sample_rate, 16_000));
        };
        self.detect_owned(samples)
    }

    fn detect_owned(&self, samples: &[f32]) -> Vec<SpeechSegment> {
        let mut streaming = StreamingLoudnessDetector::new(self.config);
        streaming.push(samples);
        streaming.finish()
    }
}

/// Incremental loudness detector that keeps only frame levels, never PCM.
pub struct StreamingLoudnessDetector {
    config: LoudnessConfig,
    frame: [f32; FRAME_SAMPLES],
    frame_fill: usize,
    levels: Vec<f32>,
}

impl StreamingLoudnessDetector {
    /// Creates a streaming detector with explicit thresholds.
    #[must_use]
    pub fn new(config: LoudnessConfig) -> Self {
        Self {
            config,
            frame: [0.0; FRAME_SAMPLES],
            frame_fill: 0,
            levels: Vec::new(),
        }
    }

    /// Pushes 16 kHz mono samples, retaining only per-frame levels.
    pub fn push(&mut self, samples: &[f32]) {
        let mut offset = 0;
        while offset < samples.len() {
            let available = FRAME_SAMPLES - self.frame_fill;
            let take = available.min(samples.len() - offset);
            self.frame[self.frame_fill..self.frame_fill + take]
                .copy_from_slice(&samples[offset..offset + take]);
            self.frame_fill += take;
            offset += take;
            if self.frame_fill == FRAME_SAMPLES {
                self.push_frame();
                self.frame_fill = 0;
            }
        }
    }

    /// Flushes a partial trailing frame and returns voiced segments.
    #[must_use]
    pub fn finish(mut self) -> Vec<SpeechSegment> {
        if self.frame_fill > 0 {
            self.frame[self.frame_fill..].fill(0.0);
            self.push_frame();
            self.frame_fill = 0;
        }
        segments_from_levels(&self.levels, &self.config)
    }

    fn push_frame(&mut self) {
        let power = self
            .frame
            .iter()
            .map(|sample| f64::from(*sample) * f64::from(*sample))
            .sum::<f64>()
            / FRAME_SAMPLES as f64;
        let db = (10.0 * (power.max(1e-12)).log10()) as f32;
        self.levels.push(db);
    }
}

fn segments_from_levels(levels: &[f32], config: &LoudnessConfig) -> Vec<SpeechSegment> {
    if levels.len() < WINDOW_FRAMES + run_frames(config) - 1 {
        return Vec::new();
    }
    let windows: Vec<f32> = levels
        .windows(WINDOW_FRAMES)
        .map(|window| {
            let energy = window.iter().map(|db| 10_f32.powf(db / 10.0)).sum::<f32>();
            10.0 * (energy / WINDOW_FRAMES as f32).log10()
        })
        .collect();
    let mut sorted = windows.clone();
    sorted.sort_by(f32::total_cmp);
    let floor = sorted[((sorted.len() - 1) as f32 * FLOOR_PERCENTILE) as usize];
    if floor < config.raised_floor_db {
        return Vec::new();
    }
    let threshold = floor + config.margin_db;
    let required = run_frames(config);
    let mut segments = Vec::new();
    let mut start = 0;
    for (index, level) in windows
        .iter()
        .chain(std::iter::once(&f32::NEG_INFINITY))
        .enumerate()
    {
        if *level >= threshold {
            continue;
        }
        let run = index - start;
        if run >= required {
            let frames_end = (index + WINDOW_FRAMES - 1).min(levels.len());
            let frames = &levels[start..frames_end];
            let loud = frames.iter().filter(|db| **db >= threshold).count();
            if loud as f32 >= frames.len() as f32 * config.loud_frame_share {
                segments.push(SpeechSegment {
                    start: start as f64 * FRAME_SECONDS,
                    end: frames_end as f64 * FRAME_SECONDS,
                });
            }
        }
        start = index + 1;
    }
    segments
}

fn run_frames(config: &LoudnessConfig) -> usize {
    let frame_ms = 20_u64;
    let frames = config.min_run_ms.div_ceil(frame_ms);
    usize::try_from(frames).unwrap_or(usize::MAX).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_RATE: u32 = 16_000;

    fn audio(samples: Vec<f32>) -> AudioData {
        AudioData {
            sample_rate: SAMPLE_RATE,
            samples,
            channels: 1,
        }
    }

    fn noise(duration_ms: usize, level_db: f32, seed: &mut u32) -> Vec<f32> {
        let count = duration_ms * 16;
        let rms = 10_f32.powf(level_db / 20.0);
        let scale = rms * 3_f32.sqrt();
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 17;
            *seed ^= *seed << 5;
            let unit = (*seed as f32 / u32::MAX as f32) * 2.0 - 1.0;
            out.push(unit * scale);
        }
        out
    }

    fn phrase_over_fan(seed: &mut u32) -> Vec<f32> {
        let mut out = noise(1_000, -27.0, seed);
        for _ in 0..3 {
            out.extend(noise(400, -22.0, seed));
            out.extend(noise(80, -27.0, seed));
        }
        out.extend(noise(1_500, -27.0, seed));
        out
    }

    fn clicks(floor_db: f32, every_ms: usize, count: usize, seed: &mut u32) -> Vec<f32> {
        let mut out = noise(500, floor_db, seed);
        for _ in 0..count {
            out.extend(noise(40, -10.0, seed));
            out.extend(noise(every_ms - 40, floor_db, seed));
        }
        out.extend(noise(500, floor_db, seed));
        out
    }

    #[test]
    fn steady_noise_alone_is_not_voiced() {
        let mut seed = 3;
        let detector = LoudnessSpeechDetector::default();
        assert!(
            detector
                .detect_speech(&audio(noise(4_000, -27.0, &mut seed)))
                .is_empty()
        );
        let mut seed = 3;
        assert!(
            detector
                .detect_speech(&audio(noise(2_000, -60.0, &mut seed)))
                .is_empty()
        );
    }

    #[test]
    fn speech_a_few_db_over_steady_noise_is_voiced() {
        let mut seed = 11;
        let samples = phrase_over_fan(&mut seed);
        let segments = LoudnessSpeechDetector::default().detect_speech(&audio(samples));
        let total: f64 = segments
            .iter()
            .map(|segment| segment.end - segment.start)
            .sum();
        assert!(total >= 0.9, "expected three 400 ms runs, got {segments:?}");
    }

    #[test]
    fn dense_key_clicks_are_not_voiced() {
        let mut seed = 5;
        let detector = LoudnessSpeechDetector::default();
        for every_ms in [100, 120, 150] {
            for floor_db in [-27.0, -60.0] {
                let samples = clicks(floor_db, every_ms, 30, &mut seed);
                assert!(
                    detector.detect_speech(&audio(samples)).is_empty(),
                    "{every_ms} ms over {floor_db} dBFS"
                );
            }
        }
    }

    #[test]
    fn brief_loud_sounds_in_a_quiet_room_are_ignored() {
        let mut seed = 13;
        let mut samples = noise(1_000, -62.0, &mut seed);
        samples.extend(noise(150, -15.0, &mut seed));
        samples.extend(noise(800, -62.0, &mut seed));
        samples.extend(noise(600, -20.0, &mut seed));
        samples.extend(noise(1_000, -62.0, &mut seed));
        assert!(
            LoudnessSpeechDetector::default()
                .detect_speech(&audio(samples))
                .is_empty()
        );
    }

    fn constant(ms: usize, level_db: f32) -> Vec<f32> {
        let amplitude = 10_f32.powf(level_db / 20.0);
        vec![amplitude; ms * 16]
    }

    #[test]
    fn voiced_segment_covers_full_loud_window_geometry() {
        let mut samples = constant(300, -35.0);
        samples.extend(constant(400, -30.0));
        samples.extend(constant(300, -35.0));
        let segments = LoudnessSpeechDetector::default().detect_speech(&audio(samples));
        assert_eq!(segments.len(), 1, "{segments:?}");
        assert!((segments[0].start - 0.28).abs() < 1e-6, "{segments:?}");
        assert!((segments[0].end - 0.72).abs() < 1e-6, "{segments:?}");
        assert!(
            ((segments[0].end - segments[0].start) - 0.44).abs() < 1e-6,
            "{segments:?}"
        );
    }

    #[test]
    fn three_hundred_ms_short_reply_is_kept() {
        let mut samples = constant(600, -35.0);
        samples.extend(constant(300, -29.0));
        samples.extend(constant(600, -35.0));
        let segments = LoudnessSpeechDetector::default().detect_speech(&audio(samples));
        assert_eq!(segments.len(), 1, "{segments:?}");
        let duration = segments[0].end - segments[0].start;
        assert!(duration >= 0.3, "{segments:?}");
        assert!((duration - 0.38).abs() < 1e-6, "{segments:?}");
    }

    #[test]
    fn short_reply_over_noisy_background_is_kept() {
        let mut seed = 17;
        let mut samples = noise(600, -27.0, &mut seed);
        samples.extend(noise(400, -22.0, &mut seed));
        samples.extend(noise(600, -27.0, &mut seed));
        let segments = LoudnessSpeechDetector::default().detect_speech(&audio(samples));
        assert_eq!(
            segments.len(),
            1,
            "expected one short reply, got {segments:?}"
        );
        let duration = segments[0].end - segments[0].start;
        assert!(duration >= 0.3, "short reply duration {duration}");
    }

    #[test]
    fn thresholds_are_configurable() {
        let mut seed = 19;
        let mut samples = noise(800, -60.0, &mut seed);
        samples.extend(noise(400, -55.0, &mut seed));
        samples.extend(noise(800, -60.0, &mut seed));
        assert!(
            LoudnessSpeechDetector::default()
                .detect_speech(&audio(samples.clone()))
                .is_empty()
        );
        let raised = LoudnessConfig {
            raised_floor_db: -70.0,
            ..Default::default()
        };
        assert_eq!(
            LoudnessSpeechDetector::new(raised)
                .detect_speech(&audio(samples.clone()))
                .len(),
            1
        );
        let long = LoudnessConfig {
            raised_floor_db: -70.0,
            min_run_ms: 1_000,
            ..Default::default()
        };
        assert!(
            LoudnessSpeechDetector::new(long)
                .detect_speech(&audio(samples))
                .is_empty()
        );
    }

    #[test]
    fn streaming_matches_batch_detection() {
        let mut seed = 23;
        let samples = phrase_over_fan(&mut seed);
        let batch = LoudnessSpeechDetector::default().detect_speech(&audio(samples.clone()));
        let mut streaming = StreamingLoudnessDetector::new(LoudnessConfig::default());
        for chunk in samples.chunks(1000) {
            streaming.push(chunk);
        }
        let streamed = streaming.finish();
        assert_eq!(batch.len(), streamed.len());
        for (left, right) in batch.iter().zip(&streamed) {
            assert!((left.start - right.start).abs() < 1e-6);
            assert!((left.end - right.end).abs() < 1e-6);
        }
    }
}
