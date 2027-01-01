//! Metering seam for object storage requests, transfers, and multipart uploads.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use async_trait::async_trait;
use sap_domain::{NetworkDirection, ObjectRequestKind};
use tokio::io::{AsyncRead, ReadBuf};

use crate::{AudioMetadata, AudioStore, AudioStoreError, ByteStream};

/// Observer for one streaming object write, allowing multipart implementations to
/// report individual provider requests and upload lifecycle events.
#[async_trait]
pub trait UploadObserver: Send + Sync {
    /// Reports one provider write request and the bytes sent for it.
    async fn request(&self, object_key: &str, bytes: u64);
    /// Reports the start of a provider multipart upload.
    async fn multipart_started(&self, object_key: &str, upload_id: &str);
    /// Reports one uploaded part.
    async fn multipart_part(&self, object_key: &str, upload_id: &str, bytes: u64);
    /// Reports a completed or aborted multipart upload.
    async fn multipart_finished(&self, object_key: &str, upload_id: &str, completed: bool);
}

/// No-op upload observer used by unmetered calls.
#[cfg(feature = "s3")]
pub(crate) struct NoopUploadObserver;

#[cfg(feature = "s3")]
#[async_trait]
impl UploadObserver for NoopUploadObserver {
    async fn request(&self, _object_key: &str, _bytes: u64) {}
    async fn multipart_started(&self, _object_key: &str, _upload_id: &str) {}
    async fn multipart_part(&self, _object_key: &str, _upload_id: &str, _bytes: u64) {}
    async fn multipart_finished(&self, _object_key: &str, _upload_id: &str, _completed: bool) {}
}

/// Sink for audio-store metering events.
#[async_trait]
pub trait AudioStoreMeter: Send + Sync {
    /// Records one provider request and optional remote network transfer.
    async fn object_request(
        &self,
        destination: &str,
        object_key: &str,
        request_type: ObjectRequestKind,
        transfer_bytes: u64,
        transfer_direction: Option<NetworkDirection>,
    );
    /// Records bytes read from a remote object after a completed transfer.
    async fn object_transfer(
        &self,
        destination: &str,
        object_key: &str,
        direction: NetworkDirection,
        bytes: u64,
    );
    /// Reports a started multipart upload.
    async fn multipart_started(&self, destination: &str, object_key: &str, upload_id: &str);
    /// Reports uploaded bytes for an active multipart upload.
    async fn multipart_part(
        &self,
        destination: &str,
        object_key: &str,
        upload_id: &str,
        bytes: u64,
    );
    /// Reports a completed or aborted multipart upload.
    async fn multipart_finished(
        &self,
        destination: &str,
        object_key: &str,
        upload_id: &str,
        completed: bool,
    );
}

/// Wraps an [`AudioStore`] and reports requests, transfers, and multipart events.
pub struct MeteredAudioStore {
    name: String,
    inner: Arc<dyn AudioStore>,
    meter: Arc<dyn AudioStoreMeter>,
}

impl std::fmt::Debug for MeteredAudioStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MeteredAudioStore")
            .field("name", &self.name)
            .field("remote", &self.inner.is_remote())
            .finish()
    }
}

impl MeteredAudioStore {
    /// Creates a metered wrapper around `inner` for the named destination.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        inner: Arc<dyn AudioStore>,
        meter: Arc<dyn AudioStoreMeter>,
    ) -> Self {
        Self {
            name: name.into(),
            inner,
            meter,
        }
    }
}

struct UploadMeter<'a> {
    meter: &'a Arc<dyn AudioStoreMeter>,
    destination: &'a str,
    remote: bool,
}

#[async_trait]
impl UploadObserver for UploadMeter<'_> {
    async fn request(&self, object_key: &str, bytes: u64) {
        let (transfer_bytes, direction) = if self.remote && bytes > 0 {
            (bytes, Some(NetworkDirection::Out))
        } else {
            (0, None)
        };
        self.meter
            .object_request(
                self.destination,
                object_key,
                ObjectRequestKind::Write,
                transfer_bytes,
                direction,
            )
            .await;
    }

    async fn multipart_started(&self, object_key: &str, upload_id: &str) {
        self.meter
            .multipart_started(self.destination, object_key, upload_id)
            .await;
    }

    async fn multipart_part(&self, object_key: &str, upload_id: &str, bytes: u64) {
        self.meter
            .multipart_part(self.destination, object_key, upload_id, bytes)
            .await;
    }

    async fn multipart_finished(&self, object_key: &str, upload_id: &str, completed: bool) {
        self.meter
            .multipart_finished(self.destination, object_key, upload_id, completed)
            .await;
    }
}

#[async_trait]
impl AudioStore for MeteredAudioStore {
    async fn put(
        &self,
        key: &str,
        reader: &mut (dyn AsyncRead + Unpin + Send),
    ) -> Result<AudioMetadata, AudioStoreError> {
        let observer = UploadMeter {
            meter: &self.meter,
            destination: &self.name,
            remote: self.inner.is_remote(),
        };
        self.inner.put_with_observer(key, reader, &observer).await
    }

    async fn get(&self, key: &str) -> Result<ByteStream, AudioStoreError> {
        let stream = self.inner.get(key).await?;
        self.meter
            .object_request(&self.name, key, ObjectRequestKind::Read, 0, None)
            .await;
        if self.inner.is_remote() {
            Ok(Box::new(MeteredReader {
                inner: stream,
                meter: Arc::clone(&self.meter),
                destination: self.name.clone(),
                object_key: key.to_owned(),
                bytes: 0,
                reported: false,
            }))
        } else {
            Ok(stream)
        }
    }

    async fn head(&self, key: &str) -> Result<AudioMetadata, AudioStoreError> {
        let metadata = self.inner.head(key).await?;
        self.meter
            .object_request(&self.name, key, ObjectRequestKind::Read, 0, None)
            .await;
        Ok(metadata)
    }

    async fn delete(&self, key: &str) -> Result<(), AudioStoreError> {
        let result = self.inner.delete(key).await;
        self.meter
            .object_request(&self.name, key, ObjectRequestKind::Write, 0, None)
            .await;
        result
    }

    async fn list(&self, prefix: Option<&str>) -> Result<Vec<AudioMetadata>, AudioStoreError> {
        let result = self.inner.list(prefix).await;
        self.meter
            .object_request(
                &self.name,
                prefix.unwrap_or(""),
                ObjectRequestKind::List,
                0,
                None,
            )
            .await;
        result
    }

    async fn signed_get_url(&self, key: &str) -> Result<Option<String>, AudioStoreError> {
        // Presigned URL generation is a local signature operation; bytes fetched
        // directly from the destination are a documented known gap.
        self.inner.signed_get_url(key).await
    }

    fn is_remote(&self) -> bool {
        self.inner.is_remote()
    }

    async fn abort_multipart(&self, key: &str, upload_id: &str) -> Result<(), AudioStoreError> {
        let result = self.inner.abort_multipart(key, upload_id).await;
        self.meter
            .object_request(&self.name, key, ObjectRequestKind::Write, 0, None)
            .await;
        result
    }
}

struct MeteredReader {
    inner: ByteStream,
    meter: Arc<dyn AudioStoreMeter>,
    destination: String,
    object_key: String,
    bytes: u64,
    reported: bool,
}

impl MeteredReader {
    fn report(&mut self) {
        if self.reported || self.bytes == 0 {
            self.reported = true;
            return;
        }
        self.reported = true;
        let meter = Arc::clone(&self.meter);
        let destination = self.destination.clone();
        let object_key = self.object_key.clone();
        let bytes = self.bytes;
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                meter
                    .object_transfer(&destination, &object_key, NetworkDirection::In, bytes)
                    .await;
            });
        }
    }
}

impl Drop for MeteredReader {
    fn drop(&mut self) {
        self.report();
    }
}

impl AsyncRead for MeteredReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        match Pin::new(&mut self.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                let read = buf.filled().len().saturating_sub(before);
                if read == 0 {
                    self.report();
                } else {
                    self.bytes = self.bytes.saturating_add(read as u64);
                }
                Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}
