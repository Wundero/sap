//! Central metering seams for storage requests, network bytes, temporary disk,
//! shared overhead, external lifecycle correction, and multipart cleanup.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use sap_audio_store::{AudioStoreError, AudioStoreMeter, AudioStoreRegistry};
use sap_domain::{
    AppId, NetworkClass, NetworkClassifier, NetworkDirection, ObjectRequestKind, ResourceOwner,
    TenantId,
};
use sap_store::{NetworkTransfer, StorageObjectKind, Store};

use uuid::Uuid;

/// Audio-store metering adapter writing through the durable usage ledger.
pub struct StoreAudioMeter {
    store: Store,
    classifier: NetworkClassifier,
    destination_classes: HashMap<String, NetworkClass>,
    machine: Option<String>,
}

impl StoreAudioMeter {
    /// Creates a metering adapter for the configured destinations.
    #[must_use]
    pub fn from_registry(
        store: Store,
        registry: &AudioStoreRegistry,
        classifier: NetworkClassifier,
        machine: Option<String>,
    ) -> Self {
        let destination_classes = registry
            .destination_names()
            .into_iter()
            .map(|name| (name.clone(), registry.destination_class(&name)))
            .collect();
        Self {
            store,
            classifier,
            destination_classes,
            machine,
        }
    }

    /// Returns the destination network class used for byte transfers.
    fn destination_class(&self, destination: &str) -> NetworkClass {
        self.destination_classes
            .get(destination)
            .copied()
            .unwrap_or_else(|| self.classifier.classify_host(destination))
    }

    async fn record_read_transfer(
        &self,
        destination: &str,
        object_key: &str,
        direction: NetworkDirection,
        bytes: u64,
    ) {
        let Ok(Some(object)) = self
            .store
            .storage_object_by_key(destination, object_key)
            .await
        else {
            return;
        };
        let transfer = NetworkTransfer {
            owner: ResourceOwner {
                tenant_id: object.tenant_id,
                app_id: object.app_id,
            },
            category: "object_storage".into(),
            direction,
            class: self.destination_class(destination),
            bytes,
            destination: Some(destination.to_owned()),
            user_ref: object.user_ref,
            job_id: None,
            session_id: object.session_id,
            recording_id: object.recording_id,
            conversation_id: None,
            idempotency_key: format!("network:storage:{}", Uuid::now_v7()),
            occurred_at: None,
            machine: self.machine.clone(),
            model: None,
            quality: sap_domain::UsageQuality::Measured,
        };
        if let Err(error) = self.store.record_network_transfer(&transfer).await {
            tracing::warn!(%error, "storage network metering failed");
        }
    }
}

#[async_trait]
impl AudioStoreMeter for StoreAudioMeter {
    async fn object_request(
        &self,
        destination: &str,
        object_key: &str,
        request_type: ObjectRequestKind,
        transfer_bytes: u64,
        transfer_direction: Option<NetworkDirection>,
    ) {
        let class = transfer_direction.map(|_| self.destination_class(destination));
        if let Err(error) = self
            .store
            .record_audio_store_request(
                destination,
                object_key,
                request_type,
                transfer_bytes,
                transfer_direction,
                class,
                self.machine.as_deref(),
                None,
            )
            .await
        {
            tracing::warn!(%error, destination, object_key, "object request metering failed");
        }
    }

    async fn object_transfer(
        &self,
        destination: &str,
        object_key: &str,
        direction: NetworkDirection,
        bytes: u64,
    ) {
        self.record_read_transfer(destination, object_key, direction, bytes)
            .await;
    }

    async fn multipart_started(&self, destination: &str, object_key: &str, upload_id: &str) {
        if let Err(error) = self
            .store
            .begin_multipart_for_object(destination, object_key, upload_id)
            .await
        {
            tracing::warn!(%error, "multipart start metering failed");
        }
    }

    async fn multipart_part(
        &self,
        destination: &str,
        object_key: &str,
        upload_id: &str,
        bytes: u64,
    ) {
        if let Err(error) = self
            .store
            .record_multipart_part(destination, object_key, upload_id, bytes)
            .await
        {
            tracing::warn!(%error, "multipart part metering failed");
        }
    }

    async fn multipart_finished(
        &self,
        destination: &str,
        object_key: &str,
        upload_id: &str,
        completed: bool,
    ) {
        if let Err(error) = self
            .store
            .finish_multipart_upload(destination, object_key, upload_id, completed, None)
            .await
        {
            tracing::warn!(%error, "multipart finish metering failed");
        }
    }
}

/// Records client-facing upload/download or protocol network bytes.
#[allow(clippy::too_many_arguments)]
pub async fn record_network(
    store: &Store,
    owner: ResourceOwner,
    category: &str,
    direction: NetworkDirection,
    class: NetworkClass,
    bytes: u64,
    destination: Option<&str>,
    user_ref: Option<&str>,
    job_id: Option<Uuid>,
    session_id: Option<Uuid>,
    recording_id: Option<Uuid>,
    conversation_id: Option<Uuid>,
    machine: Option<&str>,
    idempotency_key: String,
) {
    record_network_quality(
        store,
        owner,
        category,
        direction,
        class,
        bytes,
        destination,
        user_ref,
        job_id,
        session_id,
        recording_id,
        conversation_id,
        machine,
        idempotency_key,
        sap_domain::UsageQuality::Measured,
    )
    .await;
}

/// Records network bytes with an explicit measured/estimated quality.
#[allow(clippy::too_many_arguments)]
pub async fn record_network_quality(
    store: &Store,
    owner: ResourceOwner,
    category: &str,
    direction: NetworkDirection,
    class: NetworkClass,
    bytes: u64,
    destination: Option<&str>,
    user_ref: Option<&str>,
    job_id: Option<Uuid>,
    session_id: Option<Uuid>,
    recording_id: Option<Uuid>,
    conversation_id: Option<Uuid>,
    machine: Option<&str>,
    idempotency_key: String,
    quality: sap_domain::UsageQuality,
) {
    if bytes == 0 {
        return;
    }
    let transfer = NetworkTransfer {
        owner,
        category: category.to_owned(),
        direction,
        class,
        bytes,
        destination: destination.map(str::to_owned),
        user_ref: user_ref.map(str::to_owned),
        job_id,
        session_id,
        recording_id,
        conversation_id,
        idempotency_key,
        occurred_at: None,
        machine: machine.map(str::to_owned),
        model: None,
        quality,
    };
    if let Err(error) = store.record_network_transfer(&transfer).await {
        tracing::warn!(%error, category, "network metering failed");
    }
}

/// Pre-registers an object before writing it and aborts the registration on failure.
#[allow(clippy::too_many_arguments)]
pub async fn begin_object_upload(
    store: &Store,
    owner: ResourceOwner,
    user_ref: Option<&str>,
    destination: &str,
    key: &str,
    kind: StorageObjectKind,
    session_id: Option<sap_domain::SessionId>,
    recording_id: Option<Uuid>,
) {
    if let Err(error) = store
        .begin_storage_object(
            owner,
            user_ref,
            destination,
            key,
            kind,
            session_id,
            recording_id,
        )
        .await
    {
        tracing::warn!(%error, "failed to pre-register storage object");
    }
}

/// Runs one storage lifecycle, settlement, and multipart cleanup sweep.
pub async fn storage_lifecycle_once(store: &Store, audio_stores: &AudioStoreRegistry) {
    for name in audio_stores.destination_names() {
        if let Some(info) = audio_stores.destination_info(&name)
            && let Some(seconds) = info.lifecycle_seconds
        {
            let Ok(seconds) = i64::try_from(seconds) else {
                continue;
            };
            if let Err(error) = store.set_storage_lifecycle_policy(&name, seconds).await {
                tracing::warn!(%error, destination = %name, "failed to set lifecycle policy");
            }
        }
    }
    if let Err(error) = store.settle_storage_usage(None).await {
        tracing::warn!(%error, "storage byte-hour settlement failed");
    }
    if let Ok(objects) = store.active_storage_objects(200).await {
        for object in objects {
            let Some(destination) = audio_stores.get(&object.destination) else {
                continue;
            };
            match destination.head(&object.object_key).await {
                Ok(_) => {
                    if let Err(error) = store.touch_storage_object(object.id, None).await {
                        tracing::warn!(%error, "failed to update storage last_seen_at");
                    }
                }
                Err(AudioStoreError::NotFound(_)) => {
                    match store.mark_storage_object_missing(object.id).await {
                        Ok(Some(outcome)) => tracing::info!(
                            storage_id = %object.id,
                            corrected_byte_hours = outcome.corrected_byte_hours,
                            deleted_at = ?outcome.deleted_at,
                            "external storage deletion detected"
                        ),
                        Ok(None) => {}
                        Err(error) => {
                            tracing::warn!(%error, "failed to record external deletion")
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        destination = %object.destination,
                        "storage lifecycle check failed"
                    );
                }
            }
        }
    }
    if let Ok(uploads) = store.abandoned_multipart_uploads(3600, 100).await {
        for upload in uploads {
            let Some(destination) = audio_stores.get(&upload.destination) else {
                continue;
            };
            match destination
                .abort_multipart(&upload.object_key, &upload.upload_id)
                .await
            {
                Ok(())
                | Err(AudioStoreError::NotFound(_))
                | Err(AudioStoreError::Unsupported(_)) => {
                    if let Err(error) = store.abort_multipart_upload(upload.id, None).await {
                        tracing::warn!(%error, "failed to mark multipart upload aborted");
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, upload_id = %upload.upload_id, "multipart abort failed");
                }
            }
        }
    }
}

/// Periodically settles storage usage, detects external deletions, cleans up
/// abandoned multipart uploads, and samples shared database/model-cache storage.
pub async fn run_storage_metering(
    store: Store,
    audio_stores: AudioStoreRegistry,
    model_cache_dir: Option<std::path::PathBuf>,
    shutdown: crate::shutdown::Shutdown,
) {
    let mut drain = shutdown.subscribe();
    let mut tick = tokio::time::interval(Duration::from_secs(300));
    let mut shared_tick: u64 = 0;
    loop {
        tokio::select! {
            () = crate::shutdown::wait_for_drain(&mut drain) => return,
            _ = tick.tick() => {}
        }
        storage_lifecycle_once(&store, &audio_stores).await;
        shared_tick += 1;
        if shared_tick.is_multiple_of(5) {
            if let Ok(bytes) = store.database_size_bytes().await
                && let Err(error) = store.sample_shared_storage("database", bytes, None).await
            {
                tracing::warn!(%error, "database shared storage sampling failed");
            }
            if let Some(path) = &model_cache_dir {
                let bytes = directory_size(path);
                if let Err(error) = store
                    .sample_shared_storage("model_cache", bytes, None)
                    .await
                {
                    tracing::warn!(%error, "model cache shared storage sampling failed");
                }
            }
        }
    }
}

fn directory_size(root: &Path) -> u64 {
    let mut total = 0_u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(entry.path());
            } else if file_type.is_file() {
                total = total.saturating_add(entry.metadata().map(|meta| meta.len()).unwrap_or(0));
            }
        }
    }
    total
}

/// Candidate tenant attribution helpers shared by transport wrappers.
#[must_use]
pub fn owner_from_ids(tenant_id: Uuid, app_id: Uuid) -> ResourceOwner {
    ResourceOwner {
        tenant_id: TenantId(tenant_id),
        app_id: AppId(app_id),
    }
}

/// Wraps a live socket and counts client/protocol bytes in and out.
pub(crate) struct MeteredSocket<'a, S: ?Sized> {
    inner: &'a mut S,
    store: Store,
    owner: ResourceOwner,
    user_ref: Option<String>,
    session_id: Option<Uuid>,
    recording_id: Option<Uuid>,
    class: NetworkClass,
    bytes_in: u64,
    bytes_out: u64,
    reported: bool,
}

impl<'a, S: ?Sized> MeteredSocket<'a, S> {
    pub(crate) fn new(
        inner: &'a mut S,
        store: Store,
        owner: ResourceOwner,
        user_ref: Option<String>,
        session_id: Option<Uuid>,
        recording_id: Option<Uuid>,
        class: NetworkClass,
    ) -> Self {
        Self {
            inner,
            store,
            owner,
            user_ref,
            session_id,
            recording_id,
            class,
            bytes_in: 0,
            bytes_out: 0,
            reported: false,
        }
    }

    fn report(&mut self) {
        if self.reported {
            return;
        }
        self.reported = true;
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let store = self.store.clone();
        let owner = self.owner;
        let user_ref = self.user_ref.clone();
        let session_id = self.session_id;
        let recording_id = self.recording_id;
        let class = self.class;
        let bytes_in = self.bytes_in;
        let bytes_out = self.bytes_out;
        let event = Uuid::now_v7();
        handle.spawn(async move {
            for (direction, bytes) in [
                (NetworkDirection::In, bytes_in),
                (NetworkDirection::Out, bytes_out),
            ] {
                if bytes == 0 {
                    continue;
                }
                record_network(
                    &store,
                    owner,
                    "websocket",
                    direction,
                    class,
                    bytes,
                    None,
                    user_ref.as_deref(),
                    None,
                    session_id,
                    recording_id,
                    None,
                    None,
                    format!("network:websocket:{event}:{}", direction.as_str()),
                )
                .await;
            }
        });
    }
}

impl<S: ?Sized> Drop for MeteredSocket<'_, S> {
    fn drop(&mut self) {
        self.report();
    }
}

#[async_trait]
impl<S: crate::forward::LiveSocket + ?Sized> crate::forward::LiveSocket for MeteredSocket<'_, S> {
    async fn recv(&mut self) -> Option<Result<axum::extract::ws::Message, ()>> {
        let message = self.inner.recv().await;
        if let Some(Ok(message)) = &message {
            self.bytes_in = self.bytes_in.saturating_add(message_size(message));
        }
        message
    }

    async fn send(&mut self, message: axum::extract::ws::Message) -> Result<(), ()> {
        let size = message_size(&message);
        let result = self.inner.send(message).await;
        if result.is_ok() {
            self.bytes_out = self.bytes_out.saturating_add(size);
        }
        result
    }
}

fn message_size(message: &axum::extract::ws::Message) -> u64 {
    match message {
        axum::extract::ws::Message::Text(text) => text.len() as u64,
        axum::extract::ws::Message::Binary(bytes) => bytes.len() as u64,
        axum::extract::ws::Message::Ping(bytes) | axum::extract::ws::Message::Pong(bytes) => {
            bytes.len() as u64
        }
        axum::extract::ws::Message::Close(frame) => frame
            .as_ref()
            .map_or(2, |frame| 2 + frame.reason.as_str().len() as u64),
    }
}

struct NetworkStreamGuard {
    store: Store,
    owner: ResourceOwner,
    category: String,
    direction: NetworkDirection,
    class: NetworkClass,
    destination: Option<String>,
    user_ref: Option<String>,
    conversation_id: Option<Uuid>,
    idempotency_key: String,
    bytes: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl Drop for NetworkStreamGuard {
    fn drop(&mut self) {
        let bytes = self.bytes.load(std::sync::atomic::Ordering::Relaxed);
        if bytes == 0 {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let store = self.store.clone();
        let owner = self.owner;
        let category = self.category.clone();
        let direction = self.direction;
        let class = self.class;
        let destination = self.destination.clone();
        let user_ref = self.user_ref.clone();
        let conversation_id = self.conversation_id;
        let idempotency_key = self.idempotency_key.clone();
        handle.spawn(async move {
            record_network(
                &store,
                owner,
                &category,
                direction,
                class,
                bytes,
                destination.as_deref(),
                user_ref.as_deref(),
                None,
                None,
                None,
                conversation_id,
                None,
                idempotency_key,
            )
            .await;
        });
    }
}

/// Wraps a response byte stream and records the inbound network bytes when the
/// stream completes or is dropped.
#[allow(clippy::too_many_arguments)]
pub(crate) fn metered_network_stream(
    inner: std::pin::Pin<
        Box<dyn futures_util::Stream<Item = Result<bytes::Bytes, std::io::Error>> + Send>,
    >,
    store: Store,
    owner: ResourceOwner,
    category: &str,
    direction: NetworkDirection,
    class: NetworkClass,
    destination: Option<String>,
    user_ref: Option<String>,
    conversation_id: Option<Uuid>,
    idempotency_key: String,
) -> std::pin::Pin<Box<dyn futures_util::Stream<Item = Result<bytes::Bytes, std::io::Error>> + Send>>
{
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;
    let bytes = Arc::new(AtomicU64::new(0));
    let guard = NetworkStreamGuard {
        store,
        owner,
        category: category.to_owned(),
        direction,
        class,
        destination,
        user_ref,
        conversation_id,
        idempotency_key,
        bytes: Arc::clone(&bytes),
    };
    Box::pin(async_stream::try_stream! {
        let _guard = guard;
        let mut inner = inner;
        while let Some(chunk) = futures_util::StreamExt::next(&mut inner).await {
            let chunk = chunk?;
            bytes.fetch_add(chunk.len() as u64, std::sync::atomic::Ordering::Relaxed);
            yield chunk;
        }
    })
}
