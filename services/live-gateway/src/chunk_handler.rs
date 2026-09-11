//! Per-`(stream_id, channel_index)` chunk reordering, recording dispatch, and
//! ack routing, plus session manifest finalization.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use tokio::sync::RwLock;

use sap_live_core::chunk::ChunkFrame;
use sap_live_core::events::LiveEvent;

use crate::ConnectionSet;
use crate::recorder::{
    ManifestChannel, ManifestStream, RecordingManifest, SessionRecorder, TrackKey,
};
use crate::session::SessionId;
use crate::timeline::SessionTimeline;
use crate::turn_pipeline::TurnPipeline;

/// Per-track chunk reorder state.
#[derive(Debug, Default)]
pub struct ChunkState {
    /// Chunks awaiting a contiguous predecessor, keyed by sequence index.
    pub pending: BTreeMap<u32, Vec<u8>>,
    /// Highest contiguous sequence index flushed so far.
    pub watermark: u32,
}

/// Handles incoming chunk frames: dedup, reorder, record, ack.
pub struct ChunkHandler {
    states: RwLock<HashMap<TrackKey, ChunkState>>,
    recorder: Arc<SessionRecorder>,
    connections: ConnectionSet,
    turn_pipeline: Option<Arc<TurnPipeline>>,
    timeline: Arc<SessionTimeline>,
}

impl ChunkHandler {
    /// Create a handler with the given recorder, connection set, and timeline.
    #[must_use]
    pub fn new(
        recorder: Arc<SessionRecorder>,
        connections: ConnectionSet,
        timeline: Arc<SessionTimeline>,
    ) -> Self {
        Self {
            states: RwLock::new(HashMap::new()),
            recorder,
            connections,
            turn_pipeline: None,
            timeline,
        }
    }

    /// Attach the live ASR turn pipeline to feed ordered audio through VAD.
    #[must_use]
    pub fn with_turn_pipeline(mut self, turn_pipeline: Arc<TurnPipeline>) -> Self {
        self.turn_pipeline = Some(turn_pipeline);
        self
    }

    /// Process an incoming chunk frame for a session stream.
    ///
    /// Reordering and acks are keyed by `(session_id, stream_id, channel)`.
    /// Duplicate or already-flushed frames are ignored (idempotent). Contiguous
    /// runs are flushed to the recorder in order, an `end_of_stream` frame
    /// finalizes that track, and a watermark advance sends a per-channel ack
    /// back to the owning stream's connection.
    pub async fn handle_chunk(&self, session_id: SessionId, stream_id: &str, frame: ChunkFrame) {
        let is_end_of_stream = frame.is_end_of_stream();
        let is_audio = frame.is_audio();
        let channel = frame.channel_index;
        let key: TrackKey = (session_id, stream_id.to_string(), channel);

        let (to_append, advanced, watermark, is_new) = {
            let mut states = self.states.write().await;
            let mut is_new = false;
            let state = states.entry(key).or_insert_with(|| {
                is_new = true;
                ChunkState::default()
            });

            if frame.sequence_index < state.watermark
                || state.pending.contains_key(&frame.sequence_index)
            {
                tracing::debug!(
                    %session_id,
                    stream_id,
                    channel,
                    seq = frame.sequence_index,
                    "duplicate chunk, skipping"
                );
                return;
            }

            state
                .pending
                .insert(frame.sequence_index, frame.payload.clone());

            let mut to_append = Vec::new();
            let mut watermark = state.watermark;
            while let Some((&seq, _)) = state.pending.first_key_value() {
                if seq != watermark {
                    break;
                }
                let Some(payload) = state.pending.remove(&seq) else {
                    break;
                };
                watermark = seq + 1;
                to_append.push((seq, payload));
            }
            let advanced = watermark > state.watermark;
            state.watermark = watermark;
            (to_append, advanced, watermark, is_new)
        };

        if is_new {
            self.timeline.record_first_seen(
                session_id,
                stream_id,
                channel,
                std::time::Instant::now(),
            );
        }

        for (seq, payload) in to_append {
            if let Err(e) = self
                .recorder
                .append_chunk(session_id, stream_id, channel, payload.clone())
                .await
            {
                tracing::error!(%session_id, stream_id, channel, seq, %e, "failed to append chunk to recording");
            }
            if is_audio && let Some(pipeline) = &self.turn_pipeline {
                pipeline
                    .process_audio(session_id, stream_id, channel, &payload)
                    .await;
            }
        }

        if is_end_of_stream {
            self.recorder
                .finalize_track(session_id, stream_id, channel)
                .await;
            if let Some(pipeline) = &self.turn_pipeline {
                pipeline.end_track(session_id, stream_id, channel).await;
            }
        }

        if advanced {
            self.send_ack(session_id, stream_id, channel, watermark)
                .await;
        }
    }

    /// Finalize all tracks and states for a session, then write its manifest.
    ///
    /// Called when the session's last WebSocket stream disconnects. Idempotent:
    /// a second call finds no offsets and writes no manifest.
    ///
    /// # Errors
    ///
    /// Returns an error if the manifest cannot be written.
    pub async fn finalize_session(&self, session_id: SessionId) -> anyhow::Result<()> {
        {
            let mut states = self.states.write().await;
            states.retain(|(session, _, _), _| *session != session_id);
        }

        let offsets = self.timeline.offsets(session_id);
        self.recorder.finalize_session(session_id).await;

        if !offsets.is_empty() {
            let manifest = self.build_manifest(session_id, &offsets);
            self.recorder.write_manifest(session_id, &manifest).await?;
        }
        self.timeline.clear(session_id);
        Ok(())
    }

    fn build_manifest(
        &self,
        session_id: SessionId,
        offsets: &[crate::timeline::TrackOffset],
    ) -> RecordingManifest {
        let mut order: Vec<String> = Vec::new();
        let mut grouped: HashMap<String, Vec<ManifestChannel>> = HashMap::new();
        for offset in offsets {
            if !grouped.contains_key(&offset.stream_id) {
                order.push(offset.stream_id.clone());
            }
            grouped
                .entry(offset.stream_id.clone())
                .or_default()
                .push(ManifestChannel {
                    channel: offset.channel,
                    file: self.recorder.track_rel_path(
                        session_id,
                        &offset.stream_id,
                        offset.channel,
                    ),
                    start_offset_seconds: offset.start_offset_seconds,
                });
        }

        RecordingManifest {
            session_id: session_id.to_string(),
            streams: order
                .into_iter()
                .map(|stream_id| ManifestStream {
                    channels: grouped.remove(&stream_id).unwrap_or_default(),
                    stream_id,
                })
                .collect(),
        }
    }

    async fn send_ack(&self, session_id: SessionId, stream_id: &str, channel: u8, watermark: u32) {
        let connections = self.connections.read().await;
        if let Some(sender) = connections
            .get(&session_id)
            .and_then(|streams| streams.get(stream_id))
        {
            let _ = sender.send(LiveEvent::Ack {
                stream_id: stream_id.to_string(),
                channel,
                watermark,
            });
        }
    }
}

#[cfg(test)]
#[allow(clippy::wildcard_imports)]
mod tests {
    use super::*;
    use sap_live_core::chunk::{FLAG_AUDIO_CHUNK, FLAG_END_OF_STREAM, FLAG_HAS_CHANNEL};
    use tempfile::TempDir;
    use tokio::sync::mpsc;

    fn make_frame(seq: u32, payload: &[u8], flags: u8, channel: u8) -> ChunkFrame {
        ChunkFrame {
            sequence_index: seq,
            payload_length: payload.len() as u32,
            flags,
            channel_index: channel,
            payload: payload.to_vec(),
        }
    }

    async fn setup() -> (ChunkHandler, ConnectionSet, Arc<SessionRecorder>, TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let recorder = Arc::new(SessionRecorder::new(dir.path().to_path_buf()));
        let connections: ConnectionSet = Arc::new(RwLock::new(HashMap::new()));
        let timeline = Arc::new(SessionTimeline::new());
        let handler = ChunkHandler::new(recorder.clone(), connections.clone(), timeline);
        (handler, connections, recorder, dir)
    }

    fn track_path(dir: &TempDir, sid: SessionId, stream: &str, channel: u8) -> std::path::PathBuf {
        dir.path()
            .join("live")
            .join(sid.to_string())
            .join(stream)
            .join(format!("{channel}.raw"))
    }

    async fn read_track(dir: &TempDir, sid: SessionId, stream: &str, channel: u8) -> Vec<u8> {
        tokio::fs::read(track_path(dir, sid, stream, channel))
            .await
            .unwrap()
    }

    /// Register a stream's sender so acks can be observed.
    async fn register(
        connections: &ConnectionSet,
        sid: SessionId,
        stream: &str,
    ) -> mpsc::UnboundedReceiver<LiveEvent> {
        let (tx, rx) = mpsc::unbounded_channel::<LiveEvent>();
        connections
            .write()
            .await
            .entry(sid)
            .or_default()
            .insert(stream.to_string(), tx);
        rx
    }

    #[tokio::test]
    async fn chunks_in_order_flush() {
        let (handler, _conn, _rec, dir) = setup().await;
        let sid = SessionId::new();
        for i in 0..5u32 {
            handler
                .handle_chunk(sid, "0", make_frame(i, &[i as u8], FLAG_AUDIO_CHUNK, 0))
                .await;
        }
        assert_eq!(read_track(&dir, sid, "0", 0).await, vec![0, 1, 2, 3, 4]);
    }

    #[tokio::test]
    async fn chunks_out_of_order_reordered() {
        let (handler, _conn, _rec, dir) = setup().await;
        let sid = SessionId::new();
        for i in [0u32, 2, 4, 1, 3] {
            handler
                .handle_chunk(sid, "0", make_frame(i, &[i as u8], FLAG_AUDIO_CHUNK, 0))
                .await;
        }
        assert_eq!(read_track(&dir, sid, "0", 0).await, vec![0, 1, 2, 3, 4]);
    }

    #[tokio::test]
    async fn gap_held_then_filled() {
        let (handler, _conn, _rec, dir) = setup().await;
        let sid = SessionId::new();
        for (seq, byte) in [(0u32, b'a'), (1, b'b'), (3, b'd')] {
            handler
                .handle_chunk(sid, "0", make_frame(seq, &[byte], FLAG_AUDIO_CHUNK, 0))
                .await;
        }
        assert_eq!(read_track(&dir, sid, "0", 0).await, b"ab");
        handler
            .handle_chunk(sid, "0", make_frame(2, b"c", FLAG_AUDIO_CHUNK, 0))
            .await;
        assert_eq!(read_track(&dir, sid, "0", 0).await, b"abcd");
    }

    #[tokio::test]
    async fn duplicate_chunk_idempotent() {
        let (handler, _conn, _rec, dir) = setup().await;
        let sid = SessionId::new();
        for i in [0u32, 1, 1, 2] {
            handler
                .handle_chunk(sid, "0", make_frame(i, &[i as u8], FLAG_AUDIO_CHUNK, 0))
                .await;
        }
        assert_eq!(read_track(&dir, sid, "0", 0).await, vec![0, 1, 2]);
    }

    #[tokio::test]
    async fn ack_carries_stream_and_channel() {
        let (handler, connections, _rec, _dir) = setup().await;
        let sid = SessionId::new();
        let mut rx = register(&connections, sid, "3").await;

        handler
            .handle_chunk(sid, "3", make_frame(0, b"a", FLAG_AUDIO_CHUNK, 1))
            .await;
        handler
            .handle_chunk(sid, "3", make_frame(1, b"b", FLAG_AUDIO_CHUNK, 1))
            .await;

        let mut acks = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let LiveEvent::Ack {
                stream_id,
                channel,
                watermark,
            } = event
            {
                acks.push((stream_id, channel, watermark));
            }
        }
        assert_eq!(acks, vec![("3".to_string(), 1, 1), ("3".to_string(), 1, 2)]);
    }

    #[tokio::test]
    async fn no_ack_on_gap() {
        let (handler, connections, _rec, _dir) = setup().await;
        let sid = SessionId::new();
        let mut rx = register(&connections, sid, "0").await;

        handler
            .handle_chunk(sid, "0", make_frame(3, b"x", FLAG_AUDIO_CHUNK, 0))
            .await;

        assert!(rx.try_recv().is_err(), "no ack emitted when gap remains");
    }

    #[tokio::test]
    async fn end_of_stream_finalizes_track() {
        let (handler, _conn, _rec, dir) = setup().await;
        let sid = SessionId::new();
        handler
            .handle_chunk(
                sid,
                "0",
                make_frame(0, b"abc", FLAG_AUDIO_CHUNK | FLAG_END_OF_STREAM, 0),
            )
            .await;
        assert_eq!(read_track(&dir, sid, "0", 0).await, b"abc");
        handler
            .handle_chunk(
                sid,
                "0",
                make_frame(0, b"abc", FLAG_AUDIO_CHUNK | FLAG_END_OF_STREAM, 0),
            )
            .await;
        assert_eq!(read_track(&dir, sid, "0", 0).await, b"abc");
    }

    #[tokio::test]
    async fn channels_are_independent_tracks() {
        let (handler, _conn, _rec, dir) = setup().await;
        let sid = SessionId::new();
        handler
            .handle_chunk(
                sid,
                "0",
                make_frame(0, b"L", FLAG_AUDIO_CHUNK | FLAG_HAS_CHANNEL, 0),
            )
            .await;
        handler
            .handle_chunk(
                sid,
                "0",
                make_frame(0, b"R", FLAG_AUDIO_CHUNK | FLAG_HAS_CHANNEL, 1),
            )
            .await;
        assert_eq!(read_track(&dir, sid, "0", 0).await, b"L");
        assert_eq!(read_track(&dir, sid, "0", 1).await, b"R");
    }

    #[tokio::test]
    async fn finalize_session_writes_manifest() {
        let (handler, _conn, _rec, dir) = setup().await;
        let sid = SessionId::new();
        handler
            .handle_chunk(sid, "0", make_frame(0, b"a", FLAG_AUDIO_CHUNK, 0))
            .await;
        handler
            .handle_chunk(sid, "1", make_frame(0, b"b", FLAG_AUDIO_CHUNK, 0))
            .await;
        handler.finalize_session(sid).await.unwrap();

        let manifest_path = dir
            .path()
            .join("live")
            .join(sid.to_string())
            .join("manifest.json");
        let bytes = tokio::fs::read(&manifest_path).await.unwrap();
        let manifest: RecordingManifest = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(manifest.session_id, sid.to_string());
        assert_eq!(manifest.streams.len(), 2);
        assert_eq!(manifest.streams[0].stream_id, "0");
        assert_eq!(manifest.streams[1].stream_id, "1");
        assert_eq!(manifest.streams[0].channels[0].channel, 0);
        assert_eq!(
            manifest.streams[0].channels[0].file,
            format!("live/{sid}/0/0.raw")
        );
    }
}
