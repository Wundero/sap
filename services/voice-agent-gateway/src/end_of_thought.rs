//! End-of-thought prediction via an elapsed-silence heuristic.
//!
//! Distinct from a single turn ending: this is the longer-timescale "the
//! conversation itself seems finished" signal from the PRD §4.4. Baseline
//! mechanism: once `threshold_seconds` of silence elapse after a turn ends with
//! no new turn starting, the tracker fires. Two outcomes:
//!
//! - [`EndOfThoughtMode::SignalOnly`] (default): emit a signal; the
//!   conversation stays active until an explicit stop.
//! - [`EndOfThoughtMode::AutoStop`]: the conversation should stop automatically.
//!
//! The semantic transcript-based model is a future upgrade.

use std::time::{Duration, Instant};

use crate::state::EndOfThoughtMode;

/// What the tracker reports when end-of-thought fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndOfThoughtOutcome {
    /// Signal the admin stream; conversation remains active.
    Signal,
    /// Stop the conversation automatically.
    AutoStop,
}

/// Tracks silence after turn end and fires the end-of-thought outcome once per
/// silence period.
pub struct EndOfThoughtTracker {
    /// Silence threshold (clamped to `>= 0.0`).
    threshold: Duration,
    /// Outcome mode.
    mode: EndOfThoughtMode,
    /// When the last turn ended, if a silence period is in progress.
    last_turn_end: Option<Instant>,
    /// Whether this silence period has already fired.
    fired: bool,
}

impl EndOfThoughtTracker {
    /// Create a tracker with the given silence threshold and outcome mode.
    ///
    /// The threshold is clamped to `>= 0.0`.
    #[must_use]
    pub fn new(threshold_seconds: f64, mode: EndOfThoughtMode) -> Self {
        Self {
            threshold: Duration::from_secs_f64(threshold_seconds.max(0.0)),
            mode,
            last_turn_end: None,
            fired: false,
        }
    }

    /// Reset silence tracking and clear the fired flag (a new turn started).
    pub fn on_turn_start(&mut self) {
        self.last_turn_end = None;
        self.fired = false;
    }

    /// Start a fresh silence timer (a turn just ended).
    pub fn on_turn_end(&mut self) {
        self.last_turn_end = Some(Instant::now());
        self.fired = false;
    }

    /// Advance to `now`; returns the outcome once per silence period once the
    /// elapsed time since the last turn end reaches the threshold.
    ///
    /// Returns `None` when no turn has ended yet, when the threshold has not
    /// been reached, or when the period has already fired.
    #[must_use]
    pub fn tick(&mut self, now: Instant) -> Option<EndOfThoughtOutcome> {
        if self.fired {
            return None;
        }
        let end = self.last_turn_end?;
        if now.duration_since(end) >= self.threshold {
            self.fired = true;
            Some(match self.mode {
                EndOfThoughtMode::SignalOnly => EndOfThoughtOutcome::Signal,
                EndOfThoughtMode::AutoStop => EndOfThoughtOutcome::AutoStop,
            })
        } else {
            None
        }
    }

    /// The configured outcome mode.
    #[must_use]
    pub fn mode(&self) -> EndOfThoughtMode {
        self.mode
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_fire_before_turn_end() {
        let mut tracker = EndOfThoughtTracker::new(8.0, EndOfThoughtMode::SignalOnly);
        assert_eq!(tracker.tick(Instant::now()), None);
    }

    #[test]
    fn fires_after_threshold() {
        let mut tracker = EndOfThoughtTracker::new(8.0, EndOfThoughtMode::SignalOnly);
        tracker.on_turn_end();
        let base = Instant::now();
        assert_eq!(tracker.tick(base + Duration::from_secs(7)), None);
        assert_eq!(
            tracker.tick(base + Duration::from_secs(8)),
            Some(EndOfThoughtOutcome::Signal)
        );
    }

    #[test]
    fn fires_once_per_silence_period() {
        let mut tracker = EndOfThoughtTracker::new(8.0, EndOfThoughtMode::SignalOnly);
        tracker.on_turn_end();
        let base = Instant::now();
        assert_eq!(
            tracker.tick(base + Duration::from_secs(9)),
            Some(EndOfThoughtOutcome::Signal)
        );
        assert_eq!(tracker.tick(base + Duration::from_secs(10)), None);
    }

    #[test]
    fn turn_start_resets_silence_tracking() {
        let mut tracker = EndOfThoughtTracker::new(8.0, EndOfThoughtMode::SignalOnly);
        tracker.on_turn_end();
        let base = Instant::now();
        assert_eq!(
            tracker.tick(base + Duration::from_secs(9)),
            Some(EndOfThoughtOutcome::Signal)
        );
        tracker.on_turn_start();
        assert_eq!(tracker.tick(base + Duration::from_secs(20)), None);
    }

    #[test]
    fn auto_stop_mode_returns_auto_stop() {
        let mut tracker = EndOfThoughtTracker::new(8.0, EndOfThoughtMode::AutoStop);
        tracker.on_turn_end();
        let base = Instant::now();
        assert_eq!(
            tracker.tick(base + Duration::from_secs(8)),
            Some(EndOfThoughtOutcome::AutoStop)
        );
    }

    #[test]
    fn default_mode_is_signal_only() {
        let tracker = EndOfThoughtTracker::new(8.0, EndOfThoughtMode::default());
        assert_eq!(tracker.mode(), EndOfThoughtMode::SignalOnly);
    }

    #[test]
    fn negative_threshold_clamped_to_zero() {
        let mut tracker = EndOfThoughtTracker::new(-5.0, EndOfThoughtMode::SignalOnly);
        tracker.on_turn_end();
        let base = Instant::now();
        // Zero threshold fires immediately once a turn has ended.
        assert_eq!(tracker.tick(base), Some(EndOfThoughtOutcome::Signal));
    }
}
