//! Per-session chunk recording registry with in-memory reordering.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use dashmap::DashMap;
use tokio::fs::{File, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;

use sap_live_core::chunk::ChunkFrame;
use sap_live_core::types::SessionId;

/// Registry of per-session chunk recorders on the shared audio volume.
///
/// Recording path: `<audio_root>/live/{session_id}/recording.raw`.
///
/// Each session owns a [`SessionRecorder`] that reorders out-of-order frames
/// and appends contiguous runs of payload bytes to the recording file.
pub struct RecorderRegistry {
    root: PathBuf,
    sessions: DashMap<SessionId, Arc<SessionRecorder>>,
}

impl RecorderRegistry {
    /// Create a registry rooted at the given audio root directory.
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            sessions: DashMap::new(),
        }
    }

    fn recording_path(&self, session_id: SessionId) -> PathBuf {
        self.root
            .join("live")
            .join(session_id.to_string())
            .join("recording.raw")
    }

    /// Insert a chunk frame into the session's pending buffer and flush every
    /// contiguous run to the recording file.
    ///
    /// Returns the watermark: the next expected sequence index after flushing.
    /// A return value of `N` means all chunks with `sequence_index < N` have
    /// been durably written.
    ///
    /// Duplicate frames (already flushed or still pending) are skipped
    /// idempotently; the current watermark is returned without a write.
    ///
    /// # Errors
    ///
    /// Returns an error if directory creation, file opening, or a write fails.
    pub async fn insert_and_flush(
        &self,
        session_id: SessionId,
        frame: ChunkFrame,
    ) -> anyhow::Result<u32> {
        let path = self.recording_path(session_id);
        let recorder = self
            .sessions
            .entry(session_id)
            .or_insert_with(|| Arc::new(SessionRecorder::new(path)))
            .clone();
        recorder.insert_and_flush(frame).await
    }
}

/// Per-session recorder: buffers out-of-order frames and appends contiguous
/// payload runs to the session's `recording.raw` file.
pub struct SessionRecorder {
    path: PathBuf,
    inner: Mutex<RecorderInner>,
}

/// Reorder state guarded by [`SessionRecorder`]'s mutex.
struct RecorderInner {
    /// Frames awaiting a contiguous predecessor, keyed by sequence index.
    pending: BTreeMap<u32, Vec<u8>>,
    /// Next sequence index expected for a contiguous flush.
    ///
    /// Watermark semantics match live-gateway's `ChunkHandler` (deliberate
    /// deviation from plan 17 prose, which describes it as the "highest
    /// contiguous seq"): it is the *next expected* sequence index. It starts
    /// at 0; after flushing seq 0 contiguously it becomes 1. Acking watermark
    /// `N` means "all chunks with seq `< N` are durably written". The SDK
    /// feeds both this HTTP path and the live-gateway WebSocket path from one
    /// queue, so the ack contract must be identical.
    next_expected: u32,
    /// Open append-mode file handle, created lazily on first flush write.
    file: Option<File>,
}

impl SessionRecorder {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            inner: Mutex::new(RecorderInner {
                pending: BTreeMap::new(),
                next_expected: 0,
                file: None,
            }),
        }
    }

    async fn insert_and_flush(&self, frame: ChunkFrame) -> anyhow::Result<u32> {
        let mut inner = self.inner.lock().await;
        let seq = frame.sequence_index;

        // Duplicate or already-flushed frames are skipped (idempotent).
        if seq < inner.next_expected || inner.pending.contains_key(&seq) {
            tracing::debug!(
                seq,
                watermark = inner.next_expected,
                "duplicate chunk, skipping"
            );
            return Ok(inner.next_expected);
        }

        inner.pending.insert(seq, frame.payload);

        while let Some((&seq, _)) = inner.pending.first_key_value() {
            if seq != inner.next_expected {
                break;
            }
            let Some(payload) = inner.pending.remove(&seq) else {
                break;
            };
            append_payload(&mut inner, &self.path, &payload).await?;
            inner.next_expected += 1;
        }

        Ok(inner.next_expected)
    }
}

/// Append one payload to the session's recording file, opening the file (and
/// creating parent directories) on first use. The handle stays open in
/// [`RecorderInner`] so later flushes are cheap appends.
async fn append_payload(
    inner: &mut RecorderInner,
    path: &std::path::Path,
    payload: &[u8],
) -> anyhow::Result<()> {
    if inner.file.is_none() {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .await?;
        inner.file = Some(file);
    }
    let file = inner
        .file
        .as_mut()
        .ok_or_else(|| anyhow::anyhow!("recording file handle missing after open"))?;
    file.write_all(payload).await?;
    file.flush().await?;
    Ok(())
}
