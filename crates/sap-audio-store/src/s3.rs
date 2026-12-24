//! S3-compatible object store implementation backed by `object_store`.
//!
//! Objects are streamed through multipart uploads with a bounded in-memory
//! buffer, so large audio files are never loaded wholly into memory.

use std::fmt;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use async_trait::async_trait;
use bytes::{Buf, Bytes, BytesMut};
use futures_core::Stream;
use object_store::ObjectStoreExt;
use object_store::aws::AmazonS3;
use object_store::aws::AmazonS3Builder;
use object_store::path::Path as ObjectPath;
use object_store::signer::{Method, Signer};
use tokio::io::{AsyncRead, ReadBuf};

use crate::{AudioMetadata, AudioStore, AudioStoreError, ByteStream, validate_key};

/// Chunk size buffered before a multipart upload part is sent.
///
/// S3 requires non-final multipart parts to be at least 5 MiB, so 8 MiB leaves
/// headroom while bounding memory use per upload.
const PART_SIZE: usize = 8 * 1024 * 1024;

/// Static credentials for an S3-compatible object store.
///
/// The `Debug` implementation redacts secret material.
#[derive(Clone, PartialEq, Eq)]
pub struct S3Credentials {
    /// Access key identifier.
    pub access_key_id: String,
    /// Secret access key.
    pub secret_access_key: String,
    /// Optional session token for temporary credentials.
    pub session_token: Option<String>,
}

impl fmt::Debug for S3Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Credentials")
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"<redacted>")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl S3Credentials {
    /// Creates static credentials without a session token.
    pub fn new(access_key_id: impl Into<String>, secret_access_key: impl Into<String>) -> Self {
        Self {
            access_key_id: access_key_id.into(),
            secret_access_key: secret_access_key.into(),
            session_token: None,
        }
    }

    /// Sets an optional session token.
    #[must_use]
    pub fn with_session_token(mut self, session_token: impl Into<String>) -> Self {
        self.session_token = Some(session_token.into());
        self
    }
}

/// S3-compatible implementation of [`AudioStore`].
///
/// Works with AWS S3 and S3-compatible providers such as MinIO by configuring a
/// custom endpoint and path-style addressing.
#[derive(Debug, Clone)]
pub struct S3AudioStore {
    store: Arc<AmazonS3>,
}

impl S3AudioStore {
    /// Creates a store from endpoint, bucket, region, and static credentials.
    ///
    /// The endpoint must include a scheme (for example `http://localhost:9000`
    /// or `https://s3.example.com`). Plain HTTP is allowed for local providers;
    /// credentials are validated as non-empty. Path-style requests are used so
    /// custom endpoints work across S3-compatible providers.
    #[tracing::instrument(level = "debug", skip_all, fields(endpoint, bucket, region))]
    pub fn new(
        endpoint: impl Into<String>,
        bucket: impl Into<String>,
        region: impl Into<String>,
        credentials: S3Credentials,
    ) -> Result<Self, AudioStoreError> {
        let endpoint = endpoint.into();
        let bucket = bucket.into();
        let region = region.into();
        if endpoint.trim().is_empty() {
            return Err(AudioStoreError::InvalidConfig(
                "endpoint must not be empty".to_owned(),
            ));
        }
        if bucket.trim().is_empty() {
            return Err(AudioStoreError::InvalidConfig(
                "bucket must not be empty".to_owned(),
            ));
        }
        if region.trim().is_empty() {
            return Err(AudioStoreError::InvalidConfig(
                "region must not be empty".to_owned(),
            ));
        }
        if credentials.access_key_id.trim().is_empty() {
            return Err(AudioStoreError::InvalidConfig(
                "access_key_id must not be empty".to_owned(),
            ));
        }
        if credentials.secret_access_key.trim().is_empty() {
            return Err(AudioStoreError::InvalidConfig(
                "secret_access_key must not be empty".to_owned(),
            ));
        }

        let allow_http = endpoint.starts_with("http://");
        let mut builder = AmazonS3Builder::new()
            .with_bucket_name(bucket)
            .with_region(region)
            .with_endpoint(endpoint)
            .with_access_key_id(credentials.access_key_id)
            .with_secret_access_key(credentials.secret_access_key)
            .with_allow_http(allow_http)
            .with_virtual_hosted_style_request(false);
        if let Some(token) = credentials.session_token {
            builder = builder.with_token(token);
        }
        let store = builder
            .build()
            .map_err(|err| AudioStoreError::InvalidConfig(err.to_string()))?;
        Ok(Self {
            store: Arc::new(store),
        })
    }

    fn object_path(key: &str) -> Result<ObjectPath, AudioStoreError> {
        validate_key(key)?;
        ObjectPath::parse(key).map_err(|_| AudioStoreError::InvalidKey(key.to_owned()))
    }
}

fn map_object_store_error(key: &str, err: object_store::Error) -> AudioStoreError {
    match err {
        object_store::Error::NotFound { .. } => AudioStoreError::NotFound(key.to_owned()),
        other => AudioStoreError::Io(io::Error::other(other)),
    }
}

#[async_trait]
impl AudioStore for S3AudioStore {
    #[tracing::instrument(level = "debug", skip_all, fields(key))]
    async fn put(
        &self,
        key: &str,
        reader: &mut (dyn AsyncRead + Unpin + Send),
    ) -> Result<AudioMetadata, AudioStoreError> {
        let path = Self::object_path(key)?;
        let mut buffer = BytesMut::new();
        let mut total: u64 = 0;

        // Fill the first part before starting a multipart upload so small and
        // empty objects use a single PUT and large ones stream in parts.
        while buffer.len() < PART_SIZE {
            let start = buffer.len();
            buffer.resize(start + PART_SIZE - buffer.len(), 0);
            let read = read_into(reader, &mut buffer[start..]).await?;
            buffer.truncate(start + read);
            if read == 0 {
                break;
            }
            total += read as u64;
        }

        if buffer.len() < PART_SIZE {
            let payload = buffer.freeze();
            self.store
                .put(&path, payload.into())
                .await
                .map_err(|err| map_object_store_error(key, err))?;
            return Ok(AudioMetadata {
                key: key.to_owned(),
                size: total,
            });
        }

        let mut upload = self
            .store
            .put_multipart(&path)
            .await
            .map_err(|err| map_object_store_error(key, err))?;
        let result = async {
            let mut part = buffer.freeze();
            loop {
                let mut next = BytesMut::new();
                while next.len() < PART_SIZE {
                    let start = next.len();
                    next.resize(start + PART_SIZE - next.len(), 0);
                    let read = read_into(reader, &mut next[start..]).await?;
                    next.truncate(start + read);
                    if read == 0 {
                        break;
                    }
                    total += read as u64;
                }
                upload
                    .put_part(part.into())
                    .await
                    .map_err(|err| AudioStoreError::Io(io::Error::other(err)))?;
                if next.is_empty() {
                    break;
                }
                part = next.freeze();
            }
            upload
                .complete()
                .await
                .map_err(|err| AudioStoreError::Io(io::Error::other(err)))?;
            Ok::<(), AudioStoreError>(())
        }
        .await;
        if let Err(err) = result {
            let _ = upload.abort().await;
            return Err(err);
        }
        Ok(AudioMetadata {
            key: key.to_owned(),
            size: total,
        })
    }

    #[tracing::instrument(level = "debug", skip_all, fields(key))]
    async fn get(&self, key: &str) -> Result<ByteStream, AudioStoreError> {
        let path = Self::object_path(key)?;
        let result = self
            .store
            .get(&path)
            .await
            .map_err(|err| map_object_store_error(key, err))?;
        let stream = result.into_stream();
        Ok(Box::new(ObjectStreamReader {
            stream,
            buffer: Bytes::new(),
            done: false,
        }))
    }

    #[tracing::instrument(level = "debug", skip_all, fields(key))]
    async fn head(&self, key: &str) -> Result<AudioMetadata, AudioStoreError> {
        let path = Self::object_path(key)?;
        let meta = self
            .store
            .head(&path)
            .await
            .map_err(|err| map_object_store_error(key, err))?;
        Ok(AudioMetadata {
            key: key.to_owned(),
            size: meta.size,
        })
    }

    #[tracing::instrument(level = "debug", skip_all, fields(key))]
    async fn delete(&self, key: &str) -> Result<(), AudioStoreError> {
        let path = Self::object_path(key)?;
        // S3 DELETE succeeds for absent keys; check first so callers see NotFound.
        self.store
            .head(&path)
            .await
            .map_err(|err| map_object_store_error(key, err))?;
        self.store
            .delete(&path)
            .await
            .map_err(|err| map_object_store_error(key, err))
    }

    #[tracing::instrument(level = "debug", skip_all, fields(key))]
    async fn signed_get_url(&self, key: &str) -> Result<Option<String>, AudioStoreError> {
        let path = Self::object_path(key)?;
        let url = self
            .store
            .signed_url(Method::GET, &path, std::time::Duration::from_secs(300))
            .await
            .map_err(|error| AudioStoreError::Io(io::Error::other(error)))?;
        Ok(Some(url.to_string()))
    }
}

async fn read_into(
    reader: &mut (dyn AsyncRead + Unpin + Send),
    buf: &mut [u8],
) -> Result<usize, AudioStoreError> {
    let mut read_buf = ReadBuf::new(buf);
    std::future::poll_fn(|cx| {
        let before = read_buf.filled().len();
        match Pin::new(&mut *reader).poll_read(cx, &mut read_buf) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(read_buf.filled().len() - before)),
            Poll::Ready(Err(err)) => Poll::Ready(Err(AudioStoreError::Io(err))),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

struct ObjectStreamReader {
    stream: Pin<Box<dyn Stream<Item = Result<Bytes, object_store::Error>> + Send>>,
    buffer: Bytes,
    done: bool,
}

impl AsyncRead for ObjectStreamReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            if !self.buffer.is_empty() {
                let n = self.buffer.len().min(buf.remaining());
                buf.put_slice(&self.buffer[..n]);
                self.buffer.advance(n);
                return Poll::Ready(Ok(()));
            }
            if self.done {
                return Poll::Ready(Ok(()));
            }
            match self.stream.as_mut().poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(bytes))) => self.buffer = bytes,
                Poll::Ready(Some(Err(err))) => {
                    self.done = true;
                    return Poll::Ready(Err(io::Error::other(err)));
                }
                Poll::Ready(None) => {
                    self.done = true;
                    return Poll::Ready(Ok(()));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> S3AudioStore {
        S3AudioStore::new(
            "http://localhost:9000",
            "audio",
            "us-east-1",
            S3Credentials::new("test-key", "test-secret"),
        )
        .expect("valid config")
    }

    #[test]
    fn validates_configuration() {
        let creds = S3Credentials::new("key", "secret");
        assert!(matches!(
            S3AudioStore::new("", "b", "r", creds.clone()),
            Err(AudioStoreError::InvalidConfig(_))
        ));
        assert!(matches!(
            S3AudioStore::new("http://localhost:9000", " ", "r", creds.clone()),
            Err(AudioStoreError::InvalidConfig(_))
        ));
        assert!(matches!(
            S3AudioStore::new("http://localhost:9000", "b", "", creds.clone()),
            Err(AudioStoreError::InvalidConfig(_))
        ));
        assert!(matches!(
            S3AudioStore::new(
                "http://localhost:9000",
                "b",
                "r",
                S3Credentials::new("", "secret")
            ),
            Err(AudioStoreError::InvalidConfig(_))
        ));
        assert!(matches!(
            S3AudioStore::new(
                "http://localhost:9000",
                "b",
                "r",
                S3Credentials::new("key", "")
            ),
            Err(AudioStoreError::InvalidConfig(_))
        ));
    }

    #[tokio::test]
    async fn rejects_invalid_keys_without_network() {
        let store = store();
        let mut reader: &[u8] = b"x";
        for key in ["", "../escape.wav", "a/../b.wav", "/abs.wav", "a\\b.wav"] {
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
    }

    #[test]
    fn credentials_session_token_and_debug_redaction() {
        let creds = S3Credentials::new("k", "super-secret").with_session_token("token-value");
        assert_eq!(creds.session_token.as_deref(), Some("token-value"));
        let debug = format!("{creds:?}");
        assert!(debug.contains("k"));
        assert!(!debug.contains("super-secret"));
        assert!(!debug.contains("token-value"));
    }
}
