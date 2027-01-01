//! Audio object storage contract, local filesystem implementation, and an optional
//! S3-compatible implementation.
//!
//! Objects are immutable byte streams identified by a key. Keys are logical names,
//! never arbitrary filesystem paths.

use std::io;
use std::path::PathBuf;

mod metering;
mod registry;
#[cfg(feature = "s3")]
mod s3;

#[cfg(feature = "s3")]
#[cfg(feature = "s3")]
pub(crate) use metering::NoopUploadObserver;
pub use metering::{AudioStoreMeter, MeteredAudioStore, UploadObserver};
pub use registry::{AudioDestinationInfo, AudioStoreRegistry};

#[cfg(feature = "s3")]
pub use s3::{S3AudioStore, S3Credentials};

use std::pin::Pin;
use std::task::{Context, Poll};

use async_trait::async_trait;
use tokio::io::{AsyncRead, ReadBuf};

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
    /// The store does not support this operation.
    #[error("audio store operation is not supported: {0}")]
    Unsupported(String),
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

    /// Returns whether bytes move over a network to a remote destination.
    fn is_remote(&self) -> bool {
        false
    }

    /// Lists stored objects, optionally restricted to a key prefix.
    async fn list(&self, _prefix: Option<&str>) -> Result<Vec<AudioMetadata>, AudioStoreError> {
        Err(AudioStoreError::Unsupported("list".into()))
    }

    /// Aborts an in-progress multipart upload, when the destination supports it.
    async fn abort_multipart(&self, _key: &str, _upload_id: &str) -> Result<(), AudioStoreError> {
        Err(AudioStoreError::Unsupported("abort_multipart".into()))
    }

    /// Streams `reader` to `key` while reporting provider write requests and
    /// multipart upload progress to `observer`.
    async fn put_with_observer(
        &self,
        key: &str,
        reader: &mut (dyn AsyncRead + Unpin + Send),
        observer: &dyn UploadObserver,
    ) -> Result<AudioMetadata, AudioStoreError> {
        let mut counting = CountingReader {
            inner: reader,
            bytes: 0,
        };
        let result = self.put(key, &mut counting).await;
        observer.request(key, counting.bytes).await;
        result
    }
}

struct CountingReader<'a> {
    inner: &'a mut (dyn AsyncRead + Unpin + Send),
    bytes: u64,
}

impl AsyncRead for CountingReader<'_> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        match Pin::new(&mut *self.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                self.bytes = self
                    .bytes
                    .saturating_add(buf.filled().len().saturating_sub(before) as u64);
                Poll::Ready(Ok(()))
            }
            other => other,
        }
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

    #[tracing::instrument(level = "debug", skip_all, fields(prefix))]
    async fn list(&self, prefix: Option<&str>) -> Result<Vec<AudioMetadata>, AudioStoreError> {
        let mut objects = Vec::new();
        let mut stack = vec![self.root.clone()];
        while let Some(directory) = stack.pop() {
            let mut entries = match tokio::fs::read_dir(&directory).await {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(AudioStoreError::Io(error)),
            };
            while let Some(entry) = entries.next_entry().await? {
                let file_type = entry.file_type().await?;
                let path = entry.path();
                if file_type.is_dir() {
                    stack.push(path);
                    continue;
                }
                if !file_type.is_file() {
                    continue;
                }
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if name.starts_with(".sap-upload-") {
                    continue;
                }
                let Ok(relative) = path.strip_prefix(&self.root) else {
                    continue;
                };
                let key = relative
                    .components()
                    .filter_map(|component| match component {
                        std::path::Component::Normal(part) => part.to_str(),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("/");
                if prefix.is_some_and(|prefix| !key.starts_with(prefix)) {
                    continue;
                }
                let metadata = entry.metadata().await?;
                objects.push(AudioMetadata {
                    key,
                    size: metadata.len(),
                });
            }
        }
        objects.sort_by(|left, right| left.key.cmp(&right.key));
        Ok(objects)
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
