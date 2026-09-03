//! VAD-based turn detection.

use std::collections::VecDeque;

use earshot::Detector;

/// Frame size in samples expected by the underlying VAD (16 ms @ 16 kHz).
const FRAME_SIZE: usize = 256;
/// Voice activity threshold: frame scores above this are speech.
const SPEECH_SCORE_THRESHOLD: f32 = 0.5;

/// Serializable settings for [`TurnDetector`].
#[derive(Debug, Clone, serde::Deserialize)]
pub struct TurnDetectorConfig {
    /// Consecutive silence duration (ms) required to end a turn.
    #[serde(default = "default_silence_threshold_ms")]
    pub silence_threshold_ms: u32,
    /// Duration (s) of audio kept in the LID buffer.
    #[serde(default = "default_lid_buffer_secs")]
    pub lid_buffer_secs: f32,
    /// Sample rate (Hz) of the audio stream.
    #[serde(default = "default_sample_rate")]
    pub sample_rate: u32,
}

fn default_silence_threshold_ms() -> u32 {
    800
}

fn default_lid_buffer_secs() -> f32 {
    1.0
}

fn default_sample_rate() -> u32 {
    16_000
}

impl Default for TurnDetectorConfig {
    fn default() -> Self {
        Self {
            silence_threshold_ms: default_silence_threshold_ms(),
            lid_buffer_secs: default_lid_buffer_secs(),
            sample_rate: default_sample_rate(),
        }
    }
}

/// Event emitted by [`TurnDetector::process_chunk`].
#[derive(Debug, Clone, PartialEq)]
pub enum TurnEvent {
    /// No turn transition occurred; processing continues.
    Ongoing,
    /// Speech onset detected; `timestamp` marks the transition in seconds.
    TurnStart {
        /// Seconds since stream start (frame-granular).
        timestamp: f64,
    },
    /// Enough consecutive silence detected; `timestamp` marks the transition.
    TurnEnd {
        /// Seconds since stream start (frame-granular).
        timestamp: f64,
    },
}

/// State machine tracking turn transitions over the VAD stream.
pub struct TurnDetector {
    detector: Detector,
    config: TurnDetectorConfig,
    state: TurnState,
    silence_frame_count: u32,
    silence_frames_needed: u32,
    lid_buffer_capacity: usize,
    samples_seen: u64,
    pending: Vec<f32>,
    lid_buffer: Vec<f32>,
    lookback: VecDeque<f32>,
}

impl std::fmt::Debug for TurnDetector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnDetector")
            .field("config", &self.config)
            .field("state", &self.state)
            .field("silence_frame_count", &self.silence_frame_count)
            .field("samples_seen", &self.samples_seen)
            .finish_non_exhaustive()
    }
}

/// Internal speech/silence state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnState {
    /// No active turn.
    Silent,
    /// Active turn (speech ongoing or within the silence threshold).
    Speaking,
}

impl TurnDetector {
    /// Creates a detector from the given config.
    #[must_use]
    pub fn new(config: TurnDetectorConfig) -> Self {
        let frame_ms = (FRAME_SIZE as u32 * 1000) / config.sample_rate.max(1);
        let silence_frames_needed = (config.silence_threshold_ms / frame_ms.max(1)).max(1);
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let lid_buffer_capacity =
            (config.sample_rate as f64 * f64::from(config.lid_buffer_secs)) as usize;
        Self {
            detector: Detector::default(),
            config,
            state: TurnState::Silent,
            silence_frame_count: 0,
            silence_frames_needed,
            lid_buffer_capacity,
            samples_seen: 0,
            pending: Vec::new(),
            lid_buffer: Vec::new(),
            lookback: VecDeque::new(),
        }
    }

    /// Feeds the next chunk of f32 mono samples and returns the first turn
    /// transition observed within the chunk (frame-granular). Incomplete frame
    /// tails are carried over to the next call. Timestamps are frame-granular
    /// and only frame-sized audio is counted.
    ///
    /// # Panics
    ///
    /// Never panics.
    #[must_use]
    pub fn process_chunk(&mut self, samples: &[f32]) -> TurnEvent {
        let mut work = std::mem::take(&mut self.pending);
        work.extend_from_slice(samples);
        let complete_frames = work.len() / FRAME_SIZE;
        let mut event = TurnEvent::Ongoing;
        for index in 0..complete_frames {
            let frame = &work[index * FRAME_SIZE..(index + 1) * FRAME_SIZE];
            self.samples_seen += FRAME_SIZE as u64;
            let was_speaking = self.state == TurnState::Speaking;
            self.record_lookback(frame);
            let score = self.detector.predict_f32(frame);
            let is_speech = score > SPEECH_SCORE_THRESHOLD;
            let transition = self.step(is_speech);
            if was_speaking {
                self.append_lid(frame);
            }
            if event == TurnEvent::Ongoing
                && let Some(transition) = transition
            {
                event = transition;
            }
        }
        self.pending = work[complete_frames * FRAME_SIZE..].to_vec();
        event
    }

    /// Returns all audio accumulated in the LID buffer and empties it.
    #[must_use]
    pub fn drain_lid_buffer(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.lid_buffer)
    }

    /// Resets the VAD, the state machine, and all buffers.
    pub fn reset(&mut self) {
        self.detector.reset();
        self.state = TurnState::Silent;
        self.silence_frame_count = 0;
        self.samples_seen = 0;
        self.pending.clear();
        self.lid_buffer.clear();
        self.lookback.clear();
    }

    fn step(&mut self, is_speech: bool) -> Option<TurnEvent> {
        match self.state {
            TurnState::Silent => {
                if is_speech {
                    self.state = TurnState::Speaking;
                    self.silence_frame_count = 0;
                    self.lid_buffer.extend(self.lookback.iter().copied());
                    Some(TurnEvent::TurnStart {
                        timestamp: self.timestamp(),
                    })
                } else {
                    None
                }
            }
            TurnState::Speaking => {
                if is_speech {
                    self.silence_frame_count = 0;
                } else {
                    self.silence_frame_count += 1;
                    if self.silence_frame_count >= self.silence_frames_needed {
                        self.state = TurnState::Silent;
                        self.silence_frame_count = 0;
                        return Some(TurnEvent::TurnEnd {
                            timestamp: self.timestamp(),
                        });
                    }
                }
                None
            }
        }
    }

    fn record_lookback(&mut self, frame: &[f32]) {
        self.lookback.extend(frame.iter().copied());
        while self.lookback.len() > self.lid_buffer_capacity {
            self.lookback.pop_front();
        }
    }

    fn append_lid(&mut self, frame: &[f32]) {
        if self.lid_buffer.len() >= self.lid_buffer_capacity {
            return;
        }
        let room = self.lid_buffer_capacity - self.lid_buffer.len();
        let take = room.min(FRAME_SIZE);
        self.lid_buffer.extend_from_slice(&frame[..take]);
    }

    fn timestamp(&self) -> f64 {
        #[allow(clippy::cast_precision_loss)]
        let seconds = self.samples_seen as f64;
        seconds / f64::from(self.config.sample_rate)
    }
}

#[cfg(test)]
mod tests {
    use super::{FRAME_SIZE, SPEECH_SCORE_THRESHOLD, TurnDetector, TurnDetectorConfig, TurnEvent};

    const SAMPLE_RATE: u32 = 16000;
    const CHUNK: usize = SAMPLE_RATE as usize / 10;

    /// Sawtooth speech proxy: sweeps the VAD above threshold immediately and
    /// sustains a stable plateau (sine waves cross threshold too late).
    fn speech_wave(samples: usize) -> Vec<f32> {
        (0..samples)
            .map(|index| {
                #[allow(clippy::cast_precision_loss)]
                let position = index as f32;
                let phase = (240.0 * position / SAMPLE_RATE as f32) % 1.0;
                0.5 * (2.0 * phase - 1.0)
            })
            .collect()
    }

    fn silence_wave(samples: usize) -> Vec<f32> {
        vec![0.0; samples]
    }

    fn detector(silence_threshold_ms: u32) -> TurnDetector {
        TurnDetector::new(TurnDetectorConfig {
            silence_threshold_ms,
            lid_buffer_secs: 1.0,
            sample_rate: SAMPLE_RATE,
        })
    }

    #[test]
    fn process_chunk_when_speech_then_reports_turn_start() {
        let mut turn_detector = detector(800);
        let mut starts = 0;
        for _ in 0..10 {
            if matches!(
                turn_detector.process_chunk(&speech_wave(CHUNK)),
                TurnEvent::TurnStart { timestamp } if timestamp <= 0.2
            ) {
                starts += 1;
            }
        }
        assert_eq!(starts, 1, "expected one TurnStart within 1 s of speech");
    }

    #[test]
    fn process_chunk_when_silence_threshold_reached_then_reports_turn_end() {
        let mut turn_detector = detector(800);
        for _ in 0..2 * SAMPLE_RATE as usize / CHUNK {
            assert!(matches!(
                turn_detector.process_chunk(&speech_wave(CHUNK)),
                TurnEvent::TurnStart { .. } | TurnEvent::Ongoing
            ));
        }
        let mut end_event = TurnEvent::Ongoing;
        for _ in 0..12 {
            end_event = turn_detector.process_chunk(&silence_wave(CHUNK));
            if end_event != TurnEvent::Ongoing {
                break;
            }
        }
        match end_event {
            TurnEvent::TurnEnd { timestamp } => assert!((2.7..=3.1).contains(&timestamp)),
            other => panic!("expected TurnEnd within 1.2 s of silence, got {other:?}"),
        }
    }

    #[test]
    fn process_chunk_when_silence_below_threshold_then_no_turn_end() {
        let mut turn_detector = detector(800);
        for _ in 0..SAMPLE_RATE as usize / CHUNK {
            assert!(matches!(
                turn_detector.process_chunk(&speech_wave(CHUNK)),
                TurnEvent::TurnStart { .. } | TurnEvent::Ongoing
            ));
        }
        for _ in 0..4 {
            assert_eq!(
                turn_detector.process_chunk(&silence_wave(CHUNK)),
                TurnEvent::Ongoing
            );
        }
        for _ in 0..2 {
            assert_eq!(
                turn_detector.process_chunk(&speech_wave(CHUNK)),
                TurnEvent::Ongoing
            );
        }
        assert_eq!(
            turn_detector.process_chunk(&silence_wave(CHUNK)),
            TurnEvent::Ongoing
        );
    }

    #[test]
    fn drain_lid_buffer_when_turn_speech_then_returns_buffer_duration() {
        let mut turn_detector = detector(800);
        for _ in 0..2 * SAMPLE_RATE as usize / CHUNK {
            assert!(matches!(
                turn_detector.process_chunk(&speech_wave(CHUNK)),
                TurnEvent::TurnStart { .. } | TurnEvent::Ongoing
            ));
        }
        let drained = turn_detector.drain_lid_buffer();
        assert!(
            (15_800..=16_200).contains(&drained.len()),
            "drained {} samples",
            drained.len()
        );
    }

    #[test]
    fn drain_lid_buffer_when_drained_twice_then_second_drain_is_empty() {
        let mut turn_detector = detector(800);
        for _ in 0..SAMPLE_RATE as usize / CHUNK {
            assert!(matches!(
                turn_detector.process_chunk(&speech_wave(CHUNK)),
                TurnEvent::TurnStart { .. } | TurnEvent::Ongoing
            ));
        }
        assert!(!turn_detector.drain_lid_buffer().is_empty());
        assert!(turn_detector.drain_lid_buffer().is_empty());
    }

    #[test]
    fn process_chunk_when_turns_repeat_then_events_in_order() {
        let mut turn_detector = detector(400);
        let mut significant = Vec::new();
        for _ in 0..2 {
            for _ in 0..SAMPLE_RATE as usize / CHUNK {
                let event = turn_detector.process_chunk(&speech_wave(CHUNK));
                if event != TurnEvent::Ongoing {
                    significant.push(event);
                }
            }
            for _ in 0..8 {
                let event = turn_detector.process_chunk(&silence_wave(CHUNK));
                if event != TurnEvent::Ongoing {
                    significant.push(event);
                    break;
                }
            }
        }
        let kinds: Vec<_> = significant
            .iter()
            .map(|event| match event {
                TurnEvent::TurnStart { .. } => "start",
                TurnEvent::TurnEnd { .. } => "end",
                TurnEvent::Ongoing => "ongoing",
            })
            .collect();
        assert_eq!(kinds, ["start", "end", "start", "end"], "{kinds:?}");
    }

    #[test]
    fn reset_when_silence_then_state_resets_and_buffer_empty() {
        let mut turn_detector = detector(800);
        for _ in 0..2 * SAMPLE_RATE as usize / CHUNK {
            assert_eq!(
                turn_detector.process_chunk(&silence_wave(CHUNK)),
                TurnEvent::Ongoing
            );
        }
        turn_detector.reset();
        assert!(turn_detector.drain_lid_buffer().is_empty());
        assert_eq!(
            turn_detector.process_chunk(&silence_wave(CHUNK)),
            TurnEvent::Ongoing
        );
        assert!(matches!(
            turn_detector.process_chunk(&speech_wave(CHUNK)),
            TurnEvent::TurnStart { .. }
        ));
    }

    #[test]
    fn process_chunk_when_custom_silence_threshold_then_applies() {
        let mut turn_detector = detector(400);
        for _ in 0..SAMPLE_RATE as usize / CHUNK {
            assert!(matches!(
                turn_detector.process_chunk(&speech_wave(CHUNK)),
                TurnEvent::TurnStart { .. } | TurnEvent::Ongoing
            ));
        }
        let mut end_event = TurnEvent::Ongoing;
        for _ in 0..8 {
            end_event = turn_detector.process_chunk(&silence_wave(CHUNK));
            if end_event != TurnEvent::Ongoing {
                break;
            }
        }
        match end_event {
            TurnEvent::TurnEnd { timestamp } => assert!((1.3..=1.6).contains(&timestamp)),
            other => panic!("expected TurnEnd with 400 ms threshold, got {other:?}"),
        }
    }

    #[test]
    fn process_chunk_when_partial_frame_then_carries_over() {
        let mut turn_detector = detector(800);
        assert_eq!(
            turn_detector.process_chunk(&speech_wave(FRAME_SIZE - 1)),
            TurnEvent::Ongoing
        );
        assert!(matches!(
            turn_detector.process_chunk(&speech_wave(1)),
            TurnEvent::TurnStart { .. }
        ));
    }

    #[test]
    fn config_when_default_then_silence_threshold_applies() {
        let config = TurnDetectorConfig::default();
        assert_eq!(config.silence_threshold_ms, 800);
        assert!((SPEECH_SCORE_THRESHOLD - 0.5).abs() < f32::EPSILON);
    }
}
