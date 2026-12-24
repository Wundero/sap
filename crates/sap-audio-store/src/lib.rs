//! Audio object storage contract, local filesystem implementation, and an optional
//! S3-compatible implementation.
//!
//! Objects are immutable byte streams identified by a key. Keys are logical names,
//! never arbitrary filesystem paths.

use std::io;
use std::path::PathBuf;

mod registry;
#[cfg(feature = "s3")]
mod s3;

pub use registry::AudioStoreRegistry;

#[cfg(feature = "s3")]
pub use s3::{S3AudioStore, S3Credentials};

use async_trait::async_trait;
use tokio::io::AsyncRead;

/// A boxed, streaming object byte reader.
pub type ByteStream = Box<dyn AsyncRead + Unpin + Send>;

/// Metadata describing a stored audio object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioMetadata {
    /// The object key.
    pub key: String,
    /// The object size in bytes.
    pub size: u64,
}

/// Errors returned by an audio store.
#[derive(Debug, thiserror::Error)]
pub enum AudioStoreError {
    /// The requested object does not exist.
    #[error("audio object not found: {0}")]
    NotFound(String),
    /// The key is empty, absolute, or contains path traversal components.
    #[error("invalid audio object key: {0}")]
    InvalidKey(String),
    /// An underlying I/O error occurred.
    #[error("audio store I/O error: {0}")]
    Io(#[from] io::Error),
    /// The store configuration is invalid.
    #[error("invalid audio store configuration: {0}")]
    InvalidConfig(String),
}

/// An asynchronous object store for immutable audio bytes.
#[async_trait]
#[allow(clippy::double_must_use)] // async_trait adds `#[must_use]` to boxed futures
pub trait AudioStore: Send + Sync {
    /// Streams `reader` to `key` and returns its metadata.
    async fn put(
        &self,
        key: &str,
        reader: &mut (dyn AsyncRead + Unpin + Send),
    ) -> Result<AudioMetadata, AudioStoreError>;

    /// Opens a streaming reader for `key`.
    async fn get(&self, key: &str) -> Result<ByteStream, AudioStoreError>;

    /// Returns metadata for `key` without reading its bytes.
    async fn head(&self, key: &str) -> Result<AudioMetadata, AudioStoreError>;

    /// Deletes `key`.
    async fn delete(&self, key: &str) -> Result<(), AudioStoreError>;

    /// Returns a temporary HTTP GET URL for `key`, when the destination supports it.
    async fn signed_get_url(&self, _key: &str) -> Result<Option<String>, AudioStoreError> {
        Ok(None)
    }
}

/// Local filesystem implementation of [`AudioStore`].
#[derive(Debug, Clone)]
pub struct LocalAudioStore {
    root: PathBuf,
}

impl LocalAudioStore {
    /// Creates a store rooted at `root`.
    ///
    /// The directory is created on demand when objects are written.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Returns the root directory of this store.
    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    fn resolve(&self, key: &str) -> Result<PathBuf, AudioStoreError> {
        validate_key(key)?;
        let relative = std::path::Path::new(key);
        let mut path = self.root.clone();
        for component in relative.components() {
            if let std::path::Component::Normal(part) = component {
                path.push(part);
            }
        }
        Ok(path)
    }
}

/// Validates a logical object key shared by all store implementations.
fn validate_key(key: &str) -> Result<(), AudioStoreError> {
    let invalid = || AudioStoreError::InvalidKey(key.to_owned());
    if key.is_empty() || key.contains('\0') || key.contains('\\') {
        return Err(invalid());
    }
    let relative = std::path::Path::new(key);
    if relative.is_absolute() {
        return Err(invalid());
    }
    let mut has_normal = false;
    for component in relative.components() {
        match component {
            std::path::Component::Normal(_) => has_normal = true,
            _ => return Err(invalid()),
        }
    }
    if !has_normal {
        return Err(invalid());
    }
    Ok(())
}

fn io_error(key: &str, err: io::Error) -> AudioStoreError {
    if err.kind() == io::ErrorKind::NotFound {
        AudioStoreError::NotFound(key.to_owned())
    } else {
        AudioStoreError::Io(err)
    }
}

fn temp_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(".tmp-{}-{n}", std::process::id())
}

#[async_trait]
impl AudioStore for LocalAudioStore {
    #[tracing::instrument(level = "debug", skip_all, fields(key))]
    async fn put(
        &self,
        key: &str,
        reader: &mut (dyn AsyncRead + Unpin + Send),
    ) -> Result<AudioMetadata, AudioStoreError> {
        let path = self.resolve(key)?;
        let parent = path
            .parent()
            .expect("validated key always has a parent directory");
        tokio::fs::create_dir_all(parent).await?;
        let temp = parent.join(format!(".sap-upload-{}", temp_suffix()));
        let result = async {
            let mut file = tokio::fs::File::create(&temp).await?;
            let size = tokio::io::copy(reader, &mut file).await?;
            tokio::io::AsyncWriteExt::flush(&mut file).await?;
            drop(file);
            tokio::fs::rename(&temp, &path).await?;
            Ok::<u64, io::Error>(size)
        }
        .await;
        match result {
            Ok(size) => Ok(AudioMetadata {
                key: key.to_owned(),
                size,
            }),
            Err(err) => {
                let _ = tokio::fs::remove_file(&temp).await;
                Err(io_error(key, err))
            }
        }
    }

    #[tracing::instrument(level = "debug", skip_all, fields(key))]
    async fn get(&self, key: &str) -> Result<ByteStream, AudioStoreError> {
        let path = self.resolve(key)?;
        let file = tokio::fs::File::open(&path)
            .await
            .map_err(|err| io_error(key, err))?;
        Ok(Box::new(file))
    }

    #[tracing::instrument(level = "debug", skip_all, fields(key))]
    async fn head(&self, key: &str) -> Result<AudioMetadata, AudioStoreError> {
        let path = self.resolve(key)?;
        let meta = tokio::fs::metadata(&path)
            .await
            .map_err(|err| io_error(key, err))?;
        Ok(AudioMetadata {
            key: key.to_owned(),
            size: meta.len(),
        })
    }

    #[tracing::instrument(level = "debug", skip_all, fields(key))]
    async fn delete(&self, key: &str) -> Result<(), AudioStoreError> {
        let path = self.resolve(key)?;
        tokio::fs::remove_file(&path)
            .await
            .map_err(|err| io_error(key, err))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    fn temp_root(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("sap-audio-store-{name}-{}", temp_suffix()))
    }

    #[tokio::test]
    async fn roundtrip_streams_object() {
        let root = temp_root("roundtrip");
        let store = LocalAudioStore::new(&root);
        let data: Vec<u8> = (0..300_000).map(|i| (i % 251) as u8).collect();
        let mut reader: &[u8] = &data;

        let meta = store.put("a/b/clip.wav", &mut reader).await.expect("put");
        assert_eq!(meta.key, "a/b/clip.wav");
        assert_eq!(meta.size, data.len() as u64);
        assert_eq!(
            store.head("a/b/clip.wav").await.expect("head"),
            AudioMetadata {
                key: "a/b/clip.wav".to_owned(),
                size: data.len() as u64,
            }
        );

        let mut stream = store.get("a/b/clip.wav").await.expect("get");
        let mut read = Vec::new();
        stream.read_to_end(&mut read).await.expect("read");
        assert_eq!(read, data);

        store.delete("a/b/clip.wav").await.expect("delete");
        assert!(matches!(
            store.head("a/b/clip.wav").await,
            Err(AudioStoreError::NotFound(_))
        ));
        let _ = tokio::fs::remove_dir_all(&root).await;
    }

    #[tokio::test]
    async fn missing_object_is_not_found() {
        let root = temp_root("missing");
        let store = LocalAudioStore::new(&root);
        assert!(matches!(
            store.get("nope.wav").await,
            Err(AudioStoreError::NotFound(_))
        ));
        assert!(matches!(
            store.head("nope.wav").await,
            Err(AudioStoreError::NotFound(_))
        ));
        assert!(matches!(
            store.delete("nope.wav").await,
            Err(AudioStoreError::NotFound(_))
        ));
        let _ = tokio::fs::remove_dir_all(&root).await;
    }

    #[tokio::test]
    async fn rejects_path_traversal_and_absolute_keys() {
        let root = temp_root("traversal");
        let store = LocalAudioStore::new(&root);
        let mut reader: &[u8] = b"x";
        for key in [
            "",
            "../escape.wav",
            "a/../../escape.wav",
            "a/../b.wav",
            "./a.wav",
            "/abs.wav",
            "a\\b.wav",
        ] {
            assert!(
                matches!(
                    store.put(key, &mut reader).await,
                    Err(AudioStoreError::InvalidKey(_))
                ),
                "put should reject {key:?}"
            );
            assert!(
                matches!(store.get(key).await, Err(AudioStoreError::InvalidKey(_))),
                "get should reject {key:?}"
            );
            assert!(
                matches!(store.head(key).await, Err(AudioStoreError::InvalidKey(_))),
                "head should reject {key:?}"
            );
            assert!(
                matches!(store.delete(key).await, Err(AudioStoreError::InvalidKey(_))),
                "delete should reject {key:?}"
            );
        }
        assert!(!root.exists());
    }
}
