//! Chunk frame reordering, recording dispatch, and ack broadcast.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use tokio::sync::RwLock;

use sap_live_core::chunk::ChunkFrame;
use sap_live_core::events::LiveEvent;

use crate::ConnectionSet;
use crate::recorder::SessionRecorder;
use crate::session::SessionId;
use crate::turn_pipeline::TurnPipeline;

/// Per-session chunk reorder state.
#[derive(Debug, Default)]
pub struct ChunkState {
    /// Chunks awaiting a contiguous predecessor, keyed by sequence index.
    pub pending: BTreeMap<u32, Vec<u8>>,
    /// Highest contiguous sequence index flushed so far.
    pub watermark: u32,
}

/// Handles incoming chunk frames: dedup, reorder, record, ack.
pub struct ChunkHandler {
    states: RwLock<HashMap<SessionId, ChunkState>>,
    recorder: Arc<SessionRecorder>,
    connections: ConnectionSet,
    turn_pipeline: Option<Arc<TurnPipeline>>,
}

impl ChunkHandler {
    /// Create a handler with the given recorder and connection set.
    #[must_use]
    pub fn new(recorder: Arc<SessionRecorder>, connections: ConnectionSet) -> Self {
        Self {
            states: RwLock::new(HashMap::new()),
            recorder,
            connections,
            turn_pipeline: None,
        }
    }

    /// Attach the live ASR turn pipeline to feed ordered audio through VAD.
    #[must_use]
    pub fn with_turn_pipeline(mut self, turn_pipeline: Arc<TurnPipeline>) -> Self {
        self.turn_pipeline = Some(turn_pipeline);
        self
    }

    /// Process an incoming chunk frame for a session.
    ///
    /// Duplicate or already-flushed frames are ignored (idempotent). Contiguous
    /// runs are flushed to the recorder in order, an `end_of_stream` frame
    /// finalizes the recording, and a watermark advance broadcasts an ack.
    pub async fn handle_chunk(&self, session_id: SessionId, frame: ChunkFrame) {
        let is_end_of_stream = frame.is_end_of_stream();
        let is_audio = frame.is_audio();

        let (to_append, advanced, watermark) = {
            let mut states = self.states.write().await;
            let state = states.entry(session_id).or_default();

            if frame.sequence_index < state.watermark
                || state.pending.contains_key(&frame.sequence_index)
            {
                tracing::debug!(
                    %session_id,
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
            (to_append, advanced, watermark)
        };

        for (seq, payload) in to_append {
            if let Err(e) = self
                .recorder
                .append_chunk(session_id, seq, payload.clone())
                .await
            {
                tracing::error!(%session_id, seq, %e, "failed to append chunk to recording");
            }
            if is_audio && let Some(pipeline) = &self.turn_pipeline {
                pipeline.process_audio(session_id, &payload).await;
            }
        }

        if is_end_of_stream {
            self.recorder.finalize_recording(session_id).await;
            if let Some(pipeline) = &self.turn_pipeline {
                pipeline.end_session(session_id).await;
            }
        }

        if advanced {
            self.broadcast_ack(session_id, watermark).await;
        }
    }

    async fn broadcast_ack(&self, session_id: SessionId, watermark: u32) {
        if let Some(senders) = self.connections.read().await.get(&session_id) {
            let event = LiveEvent::Ack { watermark };
            for tx in senders {
                let _ = tx.send(event.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_live_core::chunk::{FLAG_AUDIO_CHUNK, FLAG_END_OF_STREAM};
    use tempfile::TempDir;
    use tokio::sync::mpsc;

    fn make_frame(seq: u32, payload: &[u8], flags: u8) -> ChunkFrame {
        ChunkFrame {
            sequence_index: seq,
            payload_length: payload.len() as u32,
            flags,
            payload: payload.to_vec(),
        }
    }

    async fn setup() -> (ChunkHandler, ConnectionSet, Arc<SessionRecorder>, TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let recorder = Arc::new(SessionRecorder::new(dir.path().to_path_buf()));
        let connections: ConnectionSet = Arc::new(RwLock::new(HashMap::new()));
        let handler = ChunkHandler::new(recorder.clone(), connections.clone());
        (handler, connections, recorder, dir)
    }

    fn recording_path(dir: &TempDir, sid: SessionId) -> std::path::PathBuf {
        dir.path()
            .join("live")
            .join(sid.to_string())
            .join("recording.raw")
    }

    async fn read_recording(dir: &TempDir, sid: SessionId) -> Vec<u8> {
        tokio::fs::read(recording_path(dir, sid)).await.unwrap()
    }

    #[tokio::test]
    async fn chunks_in_order_flush() {
        let (handler, _conn, _rec, dir) = setup().await;
        let sid = SessionId::new();
        for i in 0..5u32 {
            handler
                .handle_chunk(sid, make_frame(i, &[i as u8], FLAG_AUDIO_CHUNK))
                .await;
        }
        assert_eq!(read_recording(&dir, sid).await, vec![0, 1, 2, 3, 4]);
    }

    #[tokio::test]
    async fn chunks_out_of_order_reordered() {
        let (handler, _conn, _rec, dir) = setup().await;
        let sid = SessionId::new();
        for i in [0u32, 2, 4, 1, 3] {
            handler
                .handle_chunk(sid, make_frame(i, &[i as u8], FLAG_AUDIO_CHUNK))
                .await;
        }
        assert_eq!(read_recording(&dir, sid).await, vec![0, 1, 2, 3, 4]);
    }

    #[tokio::test]
    async fn gap_held_then_filled() {
        let (handler, _conn, _rec, dir) = setup().await;
        let sid = SessionId::new();
        handler
            .handle_chunk(sid, make_frame(0, b"a", FLAG_AUDIO_CHUNK))
            .await;
        handler
            .handle_chunk(sid, make_frame(1, b"b", FLAG_AUDIO_CHUNK))
            .await;
        handler
            .handle_chunk(sid, make_frame(3, b"d", FLAG_AUDIO_CHUNK))
            .await;
        assert_eq!(read_recording(&dir, sid).await, b"ab");
        // fill the gap
        handler
            .handle_chunk(sid, make_frame(2, b"c", FLAG_AUDIO_CHUNK))
            .await;
        assert_eq!(read_recording(&dir, sid).await, b"abcd");
    }

    #[tokio::test]
    async fn duplicate_chunk_idempotent() {
        let (handler, _conn, _rec, dir) = setup().await;
        let sid = SessionId::new();
        for i in [0u32, 1, 1, 2] {
            handler
                .handle_chunk(sid, make_frame(i, &[i as u8], FLAG_AUDIO_CHUNK))
                .await;
        }
        assert_eq!(read_recording(&dir, sid).await, vec![0, 1, 2]);
    }

    #[tokio::test]
    async fn ack_broadcast_on_advance() {
        let (handler, connections, _rec, _dir) = setup().await;
        let sid = SessionId::new();
        let (tx, mut rx) = mpsc::unbounded_channel::<LiveEvent>();
        connections.write().await.insert(sid, vec![tx]);

        handler
            .handle_chunk(sid, make_frame(0, b"a", FLAG_AUDIO_CHUNK))
            .await;
        handler
            .handle_chunk(sid, make_frame(1, b"b", FLAG_AUDIO_CHUNK))
            .await;

        let mut acks = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let LiveEvent::Ack { watermark } = event {
                acks.push(watermark);
            }
        }
        assert_eq!(acks, vec![1, 2]);
    }

    #[tokio::test]
    async fn no_ack_on_gap() {
        let (handler, connections, _rec, _dir) = setup().await;
        let sid = SessionId::new();
        let (tx, mut rx) = mpsc::unbounded_channel::<LiveEvent>();
        connections.write().await.insert(sid, vec![tx]);

        handler
            .handle_chunk(sid, make_frame(3, b"x", FLAG_AUDIO_CHUNK))
            .await;

        assert!(rx.try_recv().is_err(), "no ack emitted when gap remains");
    }

    #[tokio::test]
    async fn end_of_stream_finalizes_recording() {
        let (handler, _conn, _rec, dir) = setup().await;
        let sid = SessionId::new();
        handler
            .handle_chunk(
                sid,
                make_frame(0, b"abc", FLAG_AUDIO_CHUNK | FLAG_END_OF_STREAM),
            )
            .await;
        assert_eq!(read_recording(&dir, sid).await, b"abc");
        // a duplicate EOS frame is ignored (idempotent)
        handler
            .handle_chunk(
                sid,
                make_frame(0, b"abc", FLAG_AUDIO_CHUNK | FLAG_END_OF_STREAM),
            )
            .await;
        assert_eq!(read_recording(&dir, sid).await, b"abc");
    }
}
