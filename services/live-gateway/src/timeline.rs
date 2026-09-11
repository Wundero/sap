//! Cross-stream time alignment for multi-stream sessions.
//!
//! The default strategy is server-side **receive-time anchoring**: each track's
//! first inbound chunk instant is recorded, and its `start_offset_seconds` is
//! derived relative to the earliest-arriving track (the session epoch). This
//! needs no client cooperation but is sensitive to network jitter; the
//! `live.time_alignment` config selects the strategy (see `config`).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use crate::session::SessionId;

/// Key identifying one track within a session: `(stream_id, channel)`.
type TrackKey = (String, u8);

/// Per-session track timing map.
type SessionTracks = HashMap<TrackKey, TrackMeta>;

/// Timeline store keyed by session.
type TimelineStore = HashMap<SessionId, SessionTracks>;

#[derive(Debug, Clone, Copy)]
struct TrackMeta {
    channel: u8,
    first_seen: Instant,
}

/// A single track's alignment offset relative to the session epoch.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackOffset {
    /// Server-assigned stream identifier.
    pub stream_id: String,
    /// Zero-based channel index within the stream.
    pub channel: u8,
    /// Seconds between the session epoch and this track's first chunk.
    pub start_offset_seconds: f64,
}

/// Per-session record of when each `(stream_id, channel)` track first arrived.
#[derive(Debug, Default)]
pub struct SessionTimeline {
    tracks: Mutex<TimelineStore>,
}

impl SessionTimeline {
    /// Create an empty timeline.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record `at` as the first-seen instant for a track, if not already known.
    pub fn record_first_seen(
        &self,
        session_id: SessionId,
        stream_id: &str,
        channel: u8,
        at: Instant,
    ) {
        let mut tracks = self.lock();
        let session = tracks.entry(session_id).or_default();
        session
            .entry((stream_id.to_string(), channel))
            .or_insert(TrackMeta {
                channel,
                first_seen: at,
            });
    }

    /// Compute per-track offsets relative to the session's earliest track.
    ///
    /// Tracks are ordered by first-seen instant (then stream id, then channel)
    /// so manifest and combined-WAV channel order is deterministic. Returns an
    /// empty vec for an unknown session.
    #[must_use]
    pub fn offsets(&self, session_id: SessionId) -> Vec<TrackOffset> {
        let tracks = self.lock();
        let Some(session) = tracks.get(&session_id) else {
            return Vec::new();
        };
        let Some(epoch) = session.values().map(|m| m.first_seen).min() else {
            return Vec::new();
        };

        let mut entries: Vec<(&(String, u8), &TrackMeta)> = session.iter().collect();
        entries.sort_by(|a, b| {
            a.1.first_seen
                .cmp(&b.1.first_seen)
                .then_with(|| a.0.0.cmp(&b.0.0))
                .then_with(|| a.1.channel.cmp(&b.1.channel))
        });

        entries
            .into_iter()
            .map(|((stream_id, _), meta)| TrackOffset {
                stream_id: stream_id.clone(),
                channel: meta.channel,
                start_offset_seconds: meta.first_seen.duration_since(epoch).as_secs_f64(),
            })
            .collect()
    }

    /// Remove all recorded timing for a session.
    pub fn clear(&self, session_id: SessionId) {
        self.lock().remove(&session_id);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TimelineStore> {
        self.tracks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn offsets_relative_to_earliest_track() {
        let timeline = SessionTimeline::new();
        let sid = SessionId::new();
        let base = Instant::now();
        timeline.record_first_seen(sid, "0", 0, base);
        timeline.record_first_seen(sid, "1", 0, base + Duration::from_millis(1500));

        let offsets = timeline.offsets(sid);
        assert_eq!(offsets.len(), 2);
        assert_eq!(offsets[0].stream_id, "0");
        assert!(offsets[0].start_offset_seconds.abs() < f64::EPSILON);
        assert_eq!(offsets[1].stream_id, "1");
        assert!((offsets[1].start_offset_seconds - 1.5).abs() < 1e-6);
    }

    #[test]
    fn first_seen_is_idempotent() {
        let timeline = SessionTimeline::new();
        let sid = SessionId::new();
        let base = Instant::now();
        timeline.record_first_seen(sid, "0", 0, base);
        timeline.record_first_seen(sid, "0", 0, base + Duration::from_secs(3));
        let offsets = timeline.offsets(sid);
        assert_eq!(offsets.len(), 1);
        assert!(offsets[0].start_offset_seconds.abs() < f64::EPSILON);
    }

    #[test]
    fn clear_removes_session() {
        let timeline = SessionTimeline::new();
        let sid = SessionId::new();
        timeline.record_first_seen(sid, "0", 0, Instant::now());
        timeline.clear(sid);
        assert!(timeline.offsets(sid).is_empty());
    }

    #[test]
    fn unknown_session_has_no_offsets() {
        let timeline = SessionTimeline::new();
        assert!(timeline.offsets(SessionId::new()).is_empty());
    }
}
