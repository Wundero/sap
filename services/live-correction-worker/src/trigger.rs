//! Rolling-correction trigger state machine.
//!
//! Accumulates completed turns and fires a correction window when either a
//! cumulative duration threshold ([`TriggerMode::WindowLifetime`]) or a turn
//! count threshold ([`TriggerMode::TurnCount`]) is reached. Firing only
//! happens inside [`CorrectionTrigger::on_turn_end`], so turn boundaries are
//! respected by construction: a single long turn is accumulated fully and
//! triggers at its own end.

use anyhow::Context;
use redis::aio::ConnectionManager;
use redis::cmd;

use crate::types::{TriggerMode, TriggerState, TriggeredWindow, TurnRecord};

/// Accumulates finalized turns and emits correction windows.
pub struct CorrectionTrigger {
    mode: TriggerMode,
    accumulated_duration_seconds: f64,
    accumulated_turns: u32,
    pending: Vec<TurnRecord>,
}

impl CorrectionTrigger {
    /// Create a trigger with zeroed accumulators and no pending turns.
    #[must_use]
    pub fn new(mode: TriggerMode) -> Self {
        Self {
            mode,
            accumulated_duration_seconds: 0.0,
            accumulated_turns: 0,
            pending: Vec::new(),
        }
    }

    /// Restore a trigger from persisted [`TriggerState`].
    ///
    /// Copies the accumulated duration and turn count from `state` and starts
    /// with an empty pending list: in-flight turns are not part of the
    /// persisted state.
    #[must_use]
    pub fn restore(mode: TriggerMode, state: TriggerState) -> Self {
        Self {
            mode,
            accumulated_duration_seconds: state.accumulated_duration_seconds,
            accumulated_turns: state.accumulated_turns,
            pending: Vec::new(),
        }
    }

    /// Return the trigger's correction strategy.
    #[must_use]
    pub fn mode(&self) -> TriggerMode {
        self.mode
    }

    /// Return the current accumulator state, ready for persistence.
    #[must_use]
    pub fn state(&self) -> TriggerState {
        TriggerState {
            accumulated_duration_seconds: self.accumulated_duration_seconds,
            accumulated_turns: self.accumulated_turns,
        }
    }

    /// Feed a finalized turn into the trigger.
    ///
    /// Returns `Some(window)` when the configured threshold is reached,
    /// resetting the accumulators and the pending list; `None` otherwise.
    #[must_use]
    pub fn on_turn_end(&mut self, turn: TurnRecord) -> Option<TriggeredWindow> {
        let duration = turn.duration_seconds;
        self.pending.push(turn);
        let fire = match self.mode {
            TriggerMode::WindowLifetime {
                window_lifetime_seconds,
            } => {
                self.accumulated_duration_seconds += duration;
                self.accumulated_duration_seconds >= window_lifetime_seconds
            }
            TriggerMode::TurnCount { turn_count } => {
                self.accumulated_turns += 1;
                self.accumulated_turns >= turn_count
            }
        };
        fire.then(|| self.build_window())
    }

    /// Snapshot the pending turns into a [`TriggeredWindow`] and reset state.
    fn build_window(&mut self) -> TriggeredWindow {
        let first = self
            .pending
            .first()
            .expect("pending is non-empty when a window fires");
        let stream_id = first.stream_id.clone();
        let channel = first.channel;
        let start_ts = first.start_ts;
        let end_ts = self
            .pending
            .last()
            .expect("pending is non-empty when a window fires")
            .end_ts;
        let turn_ids = self.pending.iter().map(|t| t.turn_id.clone()).collect();
        let fast_text = self
            .pending
            .iter()
            .map(|t| t.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        self.reset();
        TriggeredWindow {
            stream_id,
            channel,
            start_ts,
            end_ts,
            turn_ids,
            fast_text,
        }
    }

    /// Clear pending turns and zero both accumulators.
    fn reset(&mut self) {
        self.pending.clear();
        self.accumulated_duration_seconds = 0.0;
        self.accumulated_turns = 0;
    }
}

/// Load persisted trigger state for one correction track.
///
/// Reads the JSON [`TriggerState`] stored at `correction:{track_key}:trigger`.
/// Returns [`TriggerState::default`] when the key is absent.
///
/// # Errors
///
/// Returns an error if Redis is unreachable or the stored value is not a
/// valid serialized [`TriggerState`].
pub async fn load_trigger_state(
    conn: &mut ConnectionManager,
    track_key: &str,
) -> anyhow::Result<TriggerState> {
    let key = format!("correction:{track_key}:trigger");
    let raw: Option<String> = cmd("GET")
        .arg(&key)
        .query_async(conn)
        .await
        .with_context(|| format!("GET {key}"))?;
    let Some(raw) = raw else {
        return Ok(TriggerState::default());
    };
    serde_json::from_str(&raw).with_context(|| format!("parse trigger state for {track_key}"))
}

/// Persist trigger state for one correction track.
///
/// Writes the JSON [`TriggerState`] to `correction:{track_key}:trigger`.
///
/// # Errors
///
/// Returns an error if Redis is unreachable or serialization fails.
pub async fn save_trigger_state(
    conn: &mut ConnectionManager,
    track_key: &str,
    state: &TriggerState,
) -> anyhow::Result<()> {
    let key = format!("correction:{track_key}:trigger");
    let payload = serde_json::to_string(state)?;
    cmd("SET")
        .arg(&key)
        .arg(&payload)
        .query_async::<_, ()>(conn)
        .await
        .with_context(|| format!("SET {key}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(id: &str, start: f64, end: f64, duration: f64, text: &str) -> TurnRecord {
        TurnRecord {
            turn_id: id.to_string(),
            stream_id: "0".to_string(),
            channel: 0,
            start_ts: start,
            end_ts: end,
            duration_seconds: duration,
            text: text.to_string(),
        }
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn test_window_lifetime_triggers_at_correct_duration() {
        let mut trigger = CorrectionTrigger::new(TriggerMode::WindowLifetime {
            window_lifetime_seconds: 12.0,
        });
        assert!(
            trigger
                .on_turn_end(turn("a", 0.0, 5.0, 5.0, "hello"))
                .is_none()
        );
        assert!(
            trigger
                .on_turn_end(turn("b", 5.0, 10.0, 5.0, "world"))
                .is_none()
        );
        let window = trigger
            .on_turn_end(turn("c", 10.0, 15.0, 5.0, "again"))
            .expect("third turn crosses the lifetime threshold");
        assert_close(window.start_ts, 0.0);
        assert_close(window.end_ts, 15.0);
        assert_eq!(window.turn_ids.len(), 3);
    }

    #[test]
    fn test_window_lifetime_long_single_turn() {
        let mut trigger = CorrectionTrigger::new(TriggerMode::WindowLifetime {
            window_lifetime_seconds: 30.0,
        });
        let window = trigger
            .on_turn_end(turn("a", 0.0, 45.0, 45.0, "long"))
            .expect("single long turn fires at its boundary");
        assert_close(window.start_ts, 0.0);
        assert_close(window.end_ts, 45.0);
        assert_eq!(window.turn_ids.len(), 1);
        assert!(
            trigger
                .on_turn_end(turn("b", 45.0, 50.0, 5.0, "next"))
                .is_none()
        );
    }

    #[test]
    fn test_window_lifetime_exact_boundary() {
        let mut trigger = CorrectionTrigger::new(TriggerMode::WindowLifetime {
            window_lifetime_seconds: 10.0,
        });
        assert!(
            trigger
                .on_turn_end(turn("a", 0.0, 10.0, 10.0, "exact"))
                .is_some()
        );
    }

    #[test]
    fn test_turn_count_triggers_at_correct_count() {
        let mut trigger = CorrectionTrigger::new(TriggerMode::TurnCount { turn_count: 3 });
        assert!(
            trigger
                .on_turn_end(turn("a", 0.0, 1.0, 1.0, "one"))
                .is_none()
        );
        assert!(
            trigger
                .on_turn_end(turn("b", 1.0, 2.0, 1.0, "two"))
                .is_none()
        );
        let window = trigger
            .on_turn_end(turn("c", 2.0, 3.0, 1.0, "three"))
            .expect("third turn reaches the turn count");
        assert_eq!(window.turn_ids.len(), 3);
    }

    #[test]
    fn test_turn_count_reset_after_trigger() {
        let mut trigger = CorrectionTrigger::new(TriggerMode::TurnCount { turn_count: 2 });
        assert!(
            trigger
                .on_turn_end(turn("a", 0.0, 1.0, 1.0, "one"))
                .is_none()
        );
        assert!(
            trigger
                .on_turn_end(turn("b", 1.0, 2.0, 1.0, "two"))
                .is_some()
        );
        assert!(
            trigger
                .on_turn_end(turn("c", 2.0, 3.0, 1.0, "three"))
                .is_none()
        );
    }

    #[test]
    fn test_window_lifetime_accumulates_partial() {
        let mut trigger = CorrectionTrigger::new(TriggerMode::WindowLifetime {
            window_lifetime_seconds: 12.0,
        });
        assert!(
            trigger
                .on_turn_end(turn("a", 0.0, 5.0, 5.0, "one"))
                .is_none()
        );
        assert!(
            trigger
                .on_turn_end(turn("b", 5.0, 10.0, 5.0, "two"))
                .is_none()
        );
        assert_close(trigger.state().accumulated_duration_seconds, 10.0);
    }

    #[test]
    fn test_state_restore_roundtrip() {
        let mode = TriggerMode::WindowLifetime {
            window_lifetime_seconds: 12.0,
        };
        let mut trigger = CorrectionTrigger::new(mode);
        assert!(
            trigger
                .on_turn_end(turn("a", 0.0, 5.0, 5.0, "one"))
                .is_none()
        );
        assert!(
            trigger
                .on_turn_end(turn("b", 5.0, 10.0, 5.0, "two"))
                .is_none()
        );
        let saved = trigger.state();

        let mut restored = CorrectionTrigger::restore(mode, saved);
        assert_eq!(restored.state(), saved);
        let window = restored
            .on_turn_end(turn("c", 10.0, 13.0, 3.0, "three"))
            .expect("restored accumulators carry over to the next window");
        assert_close(window.start_ts, 10.0);
        assert_eq!(window.turn_ids.len(), 1);
    }

    #[test]
    fn test_initial_state_zero() {
        let trigger = CorrectionTrigger::new(TriggerMode::TurnCount { turn_count: 5 });
        assert_eq!(trigger.state(), TriggerState::default());
    }

    #[tokio::test]
    async fn test_trigger_state_persistence_redis() {
        let client = redis::Client::open("redis://127.0.0.1:6379/").expect("open redis client");
        let mut conn = client
            .get_connection_manager()
            .await
            .expect("connect to redis");

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after unix epoch")
            .as_nanos();
        let session_id = format!("test-trigger-{nanos}");

        let state = TriggerState {
            accumulated_duration_seconds: 42.5,
            accumulated_turns: 7,
        };
        save_trigger_state(&mut conn, &session_id, &state)
            .await
            .expect("save trigger state");
        let loaded = load_trigger_state(&mut conn, &session_id)
            .await
            .expect("load trigger state");
        assert_eq!(loaded, state);

        let fresh_id = format!("test-trigger-fresh-{nanos}");
        let fresh = load_trigger_state(&mut conn, &fresh_id)
            .await
            .expect("load fresh trigger state");
        assert_eq!(fresh, TriggerState::default());
    }
}
