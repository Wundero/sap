//! Per-`(stream_id, channel_index)` recording file management on the shared
//! audio volume, plus the session recording manifest.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tokio::fs::{File, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::RwLock;

use crate::session::SessionId;

/// Identifies one recording track: `(session, stream_id, channel_index)`.
pub type TrackKey = (SessionId, String, u8);

/// Manifest mapping a session's recorded tracks and their start offsets.
///
/// Consumed by the async hand-off so multi-channel diarization can align tracks
/// into one timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordingManifest {
    /// Session identifier (UUID string).
    pub session_id: String,
    /// One entry per stream, in first-seen order.
    pub streams: Vec<ManifestStream>,
}

/// A stream's recorded channels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManifestStream {
    /// Server-assigned stream identifier.
    pub stream_id: String,
    /// Channels recorded under this stream.
    pub channels: Vec<ManifestChannel>,
}

/// A single recorded channel track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManifestChannel {
    /// Zero-based channel index within the stream.
    pub channel: u8,
    /// Track file path relative to the shared volume root.
    pub file: String,
    /// Seconds between the session epoch and this track's first chunk.
    pub start_offset_seconds: f64,
}

/// Manages per-track recording files on the shared audio volume.
///
/// Recording path: `<shared_volume_root>/live/{session_id}/{stream_id}/{channel}.raw`.
/// The recorder does not reorder chunks (the [`crate::chunk_handler::ChunkHandler`]
/// does); it only appends, finalizes, and reports sizes.
pub struct SessionRecorder {
    shared_volume_root: PathBuf,
    files: RwLock<HashMap<TrackKey, File>>,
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

    /// Absolute on-disk path of a track file.
    #[must_use]
    pub fn track_path(&self, session_id: SessionId, stream_id: &str, channel: u8) -> PathBuf {
        self.shared_volume_root
            .join("live")
            .join(session_id.to_string())
            .join(stream_id)
            .join(format!("{channel}.raw"))
    }

    /// Track path relative to the shared volume root (used in the manifest).
    #[must_use]
    pub fn track_rel_path(&self, session_id: SessionId, stream_id: &str, channel: u8) -> String {
        format!("live/{session_id}/{stream_id}/{channel}.raw")
    }

    /// Absolute path of the session manifest file.
    #[must_use]
    pub fn manifest_path(&self, session_id: SessionId) -> PathBuf {
        self.shared_volume_root
            .join("live")
            .join(session_id.to_string())
            .join("manifest.json")
    }

    /// Append a chunk payload to a track's file, creating it on first write.
    ///
    /// # Errors
    ///
    /// Returns an error if directory creation, file opening, or the write fails.
    pub async fn append_chunk(
        &self,
        session_id: SessionId,
        stream_id: &str,
        channel: u8,
        payload: Vec<u8>,
    ) -> anyhow::Result<()> {
        use std::collections::hash_map::Entry;

        let key: TrackKey = (session_id, stream_id.to_string(), channel);
        let mut files = self.files.write().await;
        let file = match files.entry(key) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let path = self.track_path(session_id, stream_id, channel);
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

    /// Close (finalize) one track's file. Idempotent.
    pub async fn finalize_track(&self, session_id: SessionId, stream_id: &str, channel: u8) {
        let mut files = self.files.write().await;
        if let Some(mut file) = files.remove(&(session_id, stream_id.to_string(), channel)) {
            let _ = file.flush().await;
        }
    }

    /// Close every track belonging to a session. Idempotent.
    pub async fn finalize_session(&self, session_id: SessionId) {
        let mut files = self.files.write().await;
        let keys: Vec<TrackKey> = files
            .keys()
            .filter(|(session, _, _)| *session == session_id)
            .cloned()
            .collect();
        for key in keys {
            if let Some(mut file) = files.remove(&key) {
                let _ = file.flush().await;
            }
        }
    }

    /// Total on-disk size of a session's recordings, or `None` if absent.
    pub async fn session_size(&self, session_id: SessionId) -> Option<u64> {
        let dir = self
            .shared_volume_root
            .join("live")
            .join(session_id.to_string());
        let total = dir_size(&dir).await.ok()?;
        Some(total)
    }

    /// Write the session recording manifest as pretty JSON.
    ///
    /// # Errors
    ///
    /// Returns an error if the session directory cannot be created or the file
    /// cannot be written.
    pub async fn write_manifest(
        &self,
        session_id: SessionId,
        manifest: &RecordingManifest,
    ) -> anyhow::Result<()> {
        let path = self.manifest_path(session_id);
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let json = serde_json::to_vec_pretty(manifest)?;
        tokio::fs::write(&path, json).await?;
        Ok(())
    }

    /// Read the session manifest, or `None` when absent/unparseable.
    pub async fn read_manifest(&self, session_id: SessionId) -> Option<RecordingManifest> {
        let bytes = tokio::fs::read(self.manifest_path(session_id)).await.ok()?;
        serde_json::from_slice(&bytes).ok()
    }
}

async fn dir_size(dir: &Path) -> anyhow::Result<u64> {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let mut entries = tokio::fs::read_dir(&current).await?;
        while let Some(entry) = entries.next_entry().await? {
            let ty = entry.file_type().await?;
            if ty.is_dir() {
                stack.push(entry.path());
            } else if ty.is_file() {
                total += entry.metadata().await?.len();
            }
        }
    }
    Ok(total)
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

    fn path(dir: &TempDir, sid: SessionId, stream: &str, channel: u8) -> PathBuf {
        dir.path()
            .join("live")
            .join(sid.to_string())
            .join(stream)
            .join(format!("{channel}.raw"))
    }

    #[tokio::test]
    async fn file_created_per_track_on_first_write() {
        let (recorder, dir) = temp_recorder();
        let sid = SessionId::new();
        recorder
            .append_chunk(sid, "0", 0, b"hello".to_vec())
            .await
            .unwrap();
        recorder
            .append_chunk(sid, "1", 1, b"world".to_vec())
            .await
            .unwrap();
        assert!(path(&dir, sid, "0", 0).exists());
        assert!(path(&dir, sid, "1", 1).exists());
    }

    #[tokio::test]
    async fn chunks_appended_in_order_within_track() {
        let (recorder, dir) = temp_recorder();
        let sid = SessionId::new();
        for (i, byte) in [b"a", b"b", b"c"].iter().enumerate() {
            recorder
                .append_chunk(sid, "0", 0, byte.to_vec())
                .await
                .unwrap();
            let _ = i;
        }
        let content = tokio::fs::read(path(&dir, sid, "0", 0)).await.unwrap();
        assert_eq!(content, b"abc");
    }

    #[tokio::test]
    async fn channels_are_separate_files() {
        let (recorder, dir) = temp_recorder();
        let sid = SessionId::new();
        recorder
            .append_chunk(sid, "0", 0, b"L".to_vec())
            .await
            .unwrap();
        recorder
            .append_chunk(sid, "0", 1, b"R".to_vec())
            .await
            .unwrap();
        assert_eq!(
            tokio::fs::read(path(&dir, sid, "0", 0)).await.unwrap(),
            b"L"
        );
        assert_eq!(
            tokio::fs::read(path(&dir, sid, "0", 1)).await.unwrap(),
            b"R"
        );
    }

    #[tokio::test]
    async fn finalize_session_closes_all_tracks_idempotently() {
        let (recorder, dir) = temp_recorder();
        let sid = SessionId::new();
        recorder
            .append_chunk(sid, "0", 0, b"x".to_vec())
            .await
            .unwrap();
        recorder
            .append_chunk(sid, "1", 2, b"y".to_vec())
            .await
            .unwrap();
        recorder.finalize_session(sid).await;
        recorder.finalize_session(sid).await;
        assert_eq!(
            tokio::fs::read(path(&dir, sid, "0", 0)).await.unwrap(),
            b"x"
        );
        assert_eq!(
            tokio::fs::read(path(&dir, sid, "1", 2)).await.unwrap(),
            b"y"
        );
    }

    #[tokio::test]
    async fn session_size_sums_all_tracks() {
        let (recorder, _dir) = temp_recorder();
        let sid = SessionId::new();
        recorder
            .append_chunk(sid, "0", 0, vec![0u8; 100])
            .await
            .unwrap();
        recorder
            .append_chunk(sid, "0", 1, vec![0u8; 50])
            .await
            .unwrap();
        assert_eq!(recorder.session_size(sid).await, Some(150));
    }

    #[tokio::test]
    async fn session_size_none_for_nonexistent() {
        let (recorder, _dir) = temp_recorder();
        assert_eq!(recorder.session_size(SessionId::new()).await, None);
    }

    #[tokio::test]
    async fn manifest_roundtrip() {
        let (recorder, _dir) = temp_recorder();
        let sid = SessionId::new();
        let manifest = RecordingManifest {
            session_id: sid.to_string(),
            streams: vec![ManifestStream {
                stream_id: "0".into(),
                channels: vec![ManifestChannel {
                    channel: 0,
                    file: recorder.track_rel_path(sid, "0", 0),
                    start_offset_seconds: 0.0,
                }],
            }],
        };
        recorder.write_manifest(sid, &manifest).await.unwrap();
        assert_eq!(recorder.read_manifest(sid).await, Some(manifest));
    }
}
