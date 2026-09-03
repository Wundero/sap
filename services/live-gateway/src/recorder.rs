//! Per-session recording file management on the shared audio volume.

use std::collections::HashMap;
use std::path::PathBuf;

use tokio::fs::{File, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::RwLock;

use crate::session::SessionId;

/// Manages per-session recording files on the shared audio volume.
///
/// Recording path: `<shared_volume_root>/live/{session_id}/recording.raw`.
///
/// The recorder does not reorder chunks (the [`crate::chunk_handler::ChunkHandler`]
/// does); it only appends, closes, and reports file sizes.
pub struct SessionRecorder {
    shared_volume_root: PathBuf,
    files: RwLock<HashMap<SessionId, File>>,
}

impl SessionRecorder {
    /// Create a recorder rooted at the given shared volume directory.
    #[must_use]
    pub fn new(shared_volume_root: PathBuf) -> Self {
        Self {
            shared_volume_root,
            files: RwLock::new(HashMap::new()),
        }
    }

    fn recording_path(&self, session_id: SessionId) -> PathBuf {
        self.shared_volume_root
            .join("live")
            .join(session_id.to_string())
            .join("recording.raw")
    }

    /// Append a single chunk payload to the session's recording file,
    /// creating the file (and parent directories) on first write.
    ///
    /// # Errors
    ///
    /// Returns an error if directory creation, file opening, or the write fails.
    pub async fn append_chunk(
        &self,
        session_id: SessionId,
        _seq: u32,
        payload: Vec<u8>,
    ) -> anyhow::Result<()> {
        use std::collections::hash_map::Entry;

        let mut files = self.files.write().await;
        let file = match files.entry(session_id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let path = self.recording_path(session_id);
                if let Some(parent) = path.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                let file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .await?;
                entry.insert(file)
            }
        };
        file.write_all(&payload).await?;
        file.flush().await?;
        Ok(())
    }

    /// Close (finalize) the recording file for a session. Idempotent.
    pub async fn finalize_recording(&self, session_id: SessionId) {
        let mut files = self.files.write().await;
        if let Some(mut file) = files.remove(&session_id) {
            let _ = file.flush().await;
        }
    }

    /// Report the on-disk recording size for a session, or `None` if absent.
    pub async fn recording_size(&self, session_id: SessionId) -> Option<u64> {
        let path = self.recording_path(session_id);
        tokio::fs::metadata(&path).await.ok().map(|meta| meta.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn temp_recorder() -> (SessionRecorder, TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let recorder = SessionRecorder::new(dir.path().to_path_buf());
        (recorder, dir)
    }

    fn path(dir: &TempDir, sid: SessionId) -> PathBuf {
        dir.path()
            .join("live")
            .join(sid.to_string())
            .join("recording.raw")
    }

    #[tokio::test]
    async fn file_created_on_first_write() {
        let (recorder, dir) = temp_recorder();
        let sid = SessionId::new();
        recorder
            .append_chunk(sid, 0, b"hello".to_vec())
            .await
            .unwrap();
        assert!(path(&dir, sid).exists());
    }

    #[tokio::test]
    async fn chunks_appended_in_order() {
        let (recorder, dir) = temp_recorder();
        let sid = SessionId::new();
        recorder.append_chunk(sid, 0, b"a".to_vec()).await.unwrap();
        recorder.append_chunk(sid, 1, b"b".to_vec()).await.unwrap();
        recorder.append_chunk(sid, 2, b"c".to_vec()).await.unwrap();
        let content = tokio::fs::read(path(&dir, sid)).await.unwrap();
        assert_eq!(content, b"abc");
    }

    #[tokio::test]
    async fn finalize_closes_file_idempotently() {
        let (recorder, dir) = temp_recorder();
        let sid = SessionId::new();
        recorder.append_chunk(sid, 0, b"x".to_vec()).await.unwrap();
        recorder.finalize_recording(sid).await;
        recorder.finalize_recording(sid).await; // idempotent
        let content = tokio::fs::read(path(&dir, sid)).await.unwrap();
        assert_eq!(content, b"x");
    }

    #[tokio::test]
    async fn recording_size_returns_correct_bytes() {
        let (recorder, _dir) = temp_recorder();
        let sid = SessionId::new();
        recorder.append_chunk(sid, 0, vec![0u8; 100]).await.unwrap();
        assert_eq!(recorder.recording_size(sid).await, Some(100));
    }

    #[tokio::test]
    async fn recording_size_none_for_nonexistent() {
        let (recorder, _dir) = temp_recorder();
        let sid = SessionId::new();
        assert_eq!(recorder.recording_size(sid).await, None);
    }
}
