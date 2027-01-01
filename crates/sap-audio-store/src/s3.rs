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
use object_store::ObjectStore;
use object_store::ObjectStoreExt;
use object_store::aws::AmazonS3;
use object_store::aws::AmazonS3Builder;
use object_store::aws::AmazonS3ConfigKey;
use object_store::multipart::MultipartStore;
use object_store::path::Path as ObjectPath;
use object_store::signer::{Method, Signer};
use tokio::io::{AsyncRead, ReadBuf};

use crate::{
    AudioMetadata, AudioStore, AudioStoreError, ByteStream, NoopUploadObserver, UploadObserver,
    validate_key,
};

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
    pub fn new(
        endpoint: impl Into<String>,
        bucket: impl Into<String>,
        region: impl Into<String>,
        credentials: S3Credentials,
    ) -> Result<Self, AudioStoreError> {
        Self::new_with_optional_credentials(endpoint, bucket, region, Some(credentials))
    }

    /// Creates a store from endpoint, bucket, region, and optional static credentials.
    ///
    /// When `credentials` is `None`, standard AWS environment variables and the
    /// default credential chain are used: static environment keys, EKS web identity
    /// or pod identity, ECS task role, or EC2 instance role. Temporary credentials
    /// are fetched lazily and refreshed automatically as requests are made.
    ///
    /// The endpoint must include a scheme (for example `http://localhost:9000`
    /// or `https://s3.example.com`). Plain HTTP is allowed for local providers;
    /// static credentials, when supplied, are validated as non-empty. Path-style
    /// requests are used so custom endpoints work across S3-compatible providers.
    #[tracing::instrument(level = "debug", skip_all, fields(endpoint, bucket, region))]
    pub fn new_with_optional_credentials(
        endpoint: impl Into<String>,
        bucket: impl Into<String>,
        region: impl Into<String>,
        credentials: Option<S3Credentials>,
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
        if let Some(credentials) = &credentials {
            validate_credentials(credentials)?;
        }

        let env = |name: &str| std::env::var(name).ok();
        let store = build_store(&endpoint, &bucket, &region, credentials.as_ref(), &env)?;
        Ok(Self {
            store: Arc::new(store),
        })
    }

    fn object_path(key: &str) -> Result<ObjectPath, AudioStoreError> {
        validate_key(key)?;
        ObjectPath::parse(key).map_err(|_| AudioStoreError::InvalidKey(key.to_owned()))
    }
}

fn validate_credentials(credentials: &S3Credentials) -> Result<(), AudioStoreError> {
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
    Ok(())
}

type EnvLookup<'a> = &'a dyn Fn(&str) -> Option<String>;

fn build_store(
    endpoint: &str,
    bucket: &str,
    region: &str,
    credentials: Option<&S3Credentials>,
    env: EnvLookup<'_>,
) -> Result<AmazonS3, AudioStoreError> {
    let allow_http = endpoint.starts_with("http://");
    let mut builder = AmazonS3Builder::new();
    if let Some(credentials) = credentials {
        builder = builder
            .with_access_key_id(credentials.access_key_id.clone())
            .with_secret_access_key(credentials.secret_access_key.clone());
        if let Some(token) = &credentials.session_token {
            builder = builder.with_token(token.clone());
        }
    } else {
        builder = with_environment_credentials(builder, env)?;
    }
    builder = builder
        .with_bucket_name(bucket)
        .with_region(region)
        .with_endpoint(endpoint)
        .with_allow_http(allow_http)
        .with_virtual_hosted_style_request(false);
    builder
        .build()
        .map_err(|err| AudioStoreError::InvalidConfig(err.to_string()))
}

fn with_environment_credentials(
    mut builder: AmazonS3Builder,
    env: EnvLookup<'_>,
) -> Result<AmazonS3Builder, AudioStoreError> {
    fn non_empty(env: EnvLookup<'_>, name: &str) -> Option<String> {
        env(name).filter(|value| !value.trim().is_empty())
    }

    let access_key_id = non_empty(env, "AWS_ACCESS_KEY_ID");
    let secret_access_key = non_empty(env, "AWS_SECRET_ACCESS_KEY");
    match (&access_key_id, &secret_access_key) {
        (Some(access_key_id), Some(secret_access_key)) => {
            builder = builder
                .with_access_key_id(access_key_id.clone())
                .with_secret_access_key(secret_access_key.clone());
            if let Some(token) = non_empty(env, "AWS_SESSION_TOKEN") {
                builder = builder.with_token(token);
            }
        }
        (Some(_), None) | (None, Some(_)) => {
            return Err(AudioStoreError::InvalidConfig(
                "AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY must be set together".to_owned(),
            ));
        }
        (None, None) => {}
    }

    for (name, key) in [
        ("AWS_METADATA_ENDPOINT", AmazonS3ConfigKey::MetadataEndpoint),
        (
            "AWS_EC2_METADATA_SERVICE_ENDPOINT",
            AmazonS3ConfigKey::MetadataEndpoint,
        ),
        (
            "AWS_WEB_IDENTITY_TOKEN_FILE",
            AmazonS3ConfigKey::WebIdentityTokenFile,
        ),
        ("AWS_ROLE_ARN", AmazonS3ConfigKey::RoleArn),
        ("AWS_ROLE_SESSION_NAME", AmazonS3ConfigKey::RoleSessionName),
        ("AWS_ENDPOINT_URL_STS", AmazonS3ConfigKey::StsEndpoint),
        (
            "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
            AmazonS3ConfigKey::ContainerCredentialsRelativeUri,
        ),
        (
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
            AmazonS3ConfigKey::ContainerCredentialsFullUri,
        ),
        (
            "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
            AmazonS3ConfigKey::ContainerAuthorizationTokenFile,
        ),
    ] {
        if let Some(value) = non_empty(env, name) {
            builder = builder.with_config(key, value);
        }
    }
    Ok(builder)
}

fn map_object_store_error(key: &str, err: object_store::Error) -> AudioStoreError {
    match err {
        object_store::Error::NotFound { .. } => AudioStoreError::NotFound(key.to_owned()),
        other => AudioStoreError::Io(io::Error::other(other)),
    }
}

impl S3AudioStore {
    async fn put_with_observer_inner(
        &self,
        key: &str,
        reader: &mut (dyn AsyncRead + Unpin + Send),
        observer: &dyn UploadObserver,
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
            let result = self.store.put(&path, payload.into()).await;
            match result {
                Ok(_) => {
                    observer.request(key, total).await;
                    Ok(AudioMetadata {
                        key: key.to_owned(),
                        size: total,
                    })
                }
                Err(err) => {
                    observer.request(key, total).await;
                    Err(map_object_store_error(key, err))
                }
            }
        } else {
            let upload_id = self
                .store
                .create_multipart(&path)
                .await
                .map_err(|err| map_object_store_error(key, err))?;
            observer.request(key, 0).await;
            observer.multipart_started(key, &upload_id).await;
            let mut parts = Vec::new();
            let mut part = buffer.freeze();
            let mut part_index = 0_usize;
            let result = async {
                loop {
                    let part_len = part.len() as u64;
                    let id = self
                        .store
                        .put_part(&path, &upload_id, part_index, part.into())
                        .await
                        .map_err(|err| AudioStoreError::Io(io::Error::other(err)))?;
                    observer.request(key, part_len).await;
                    observer.multipart_part(key, &upload_id, part_len).await;
                    parts.push(id);
                    part_index += 1;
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
                    if next.is_empty() {
                        break;
                    }
                    part = next.freeze();
                }
                self.store
                    .complete_multipart(&path, &upload_id, parts)
                    .await
                    .map_err(|err| AudioStoreError::Io(io::Error::other(err)))?;
                Ok::<(), AudioStoreError>(())
            }
            .await;
            match result {
                Ok(()) => {
                    observer.request(key, 0).await;
                    observer.multipart_finished(key, &upload_id, true).await;
                    Ok(AudioMetadata {
                        key: key.to_owned(),
                        size: total,
                    })
                }
                Err(err) => {
                    let _ = self.store.abort_multipart(&path, &upload_id).await;
                    observer.request(key, 0).await;
                    observer.multipart_finished(key, &upload_id, false).await;
                    Err(err)
                }
            }
        }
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
        self.put_with_observer_inner(key, reader, &NoopUploadObserver)
            .await
    }

    #[tracing::instrument(level = "debug", skip_all, fields(key))]
    async fn put_with_observer(
        &self,
        key: &str,
        reader: &mut (dyn AsyncRead + Unpin + Send),
        observer: &dyn UploadObserver,
    ) -> Result<AudioMetadata, AudioStoreError> {
        self.put_with_observer_inner(key, reader, observer).await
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

    fn is_remote(&self) -> bool {
        true
    }

    #[tracing::instrument(level = "debug", skip_all, fields(prefix))]
    async fn list(&self, prefix: Option<&str>) -> Result<Vec<AudioMetadata>, AudioStoreError> {
        let path = prefix.map(ObjectPath::from);
        let mut stream = self.store.list(path.as_ref());
        let mut objects = Vec::new();
        loop {
            let next = std::future::poll_fn(|cx| Pin::new(&mut stream).poll_next(cx)).await;
            let Some(item) = next else { break };
            match item {
                Ok(meta) => objects.push(AudioMetadata {
                    key: meta.location.to_string(),
                    size: meta.size,
                }),
                Err(err) => return Err(AudioStoreError::Io(io::Error::other(err))),
            }
        }
        Ok(objects)
    }

    #[tracing::instrument(level = "debug", skip_all, fields(key))]
    async fn abort_multipart(&self, key: &str, upload_id: &str) -> Result<(), AudioStoreError> {
        let path = Self::object_path(key)?;
        self.store
            .abort_multipart(&path, &upload_id.to_owned())
            .await
            .map_err(|err| map_object_store_error(key, err))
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
    use std::collections::HashMap;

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

    #[test]
    fn optional_credentials_are_validated_only_when_present() {
        assert!(
            S3AudioStore::new_with_optional_credentials(
                "http://localhost:9000",
                "audio",
                "us-east-1",
                None
            )
            .is_ok()
        );
        assert!(matches!(
            S3AudioStore::new_with_optional_credentials(
                "http://localhost:9000",
                "audio",
                "us-east-1",
                Some(S3Credentials::new("", "secret"))
            ),
            Err(AudioStoreError::InvalidConfig(_))
        ));
        assert!(matches!(
            S3AudioStore::new_with_optional_credentials(
                "http://localhost:9000",
                "audio",
                "us-east-1",
                Some(S3Credentials::new("key", " "))
            ),
            Err(AudioStoreError::InvalidConfig(_))
        ));
    }

    fn ambient_store(env: &[(&str, &str)]) -> Result<S3AudioStore, AudioStoreError> {
        let values: HashMap<&str, &str> = env.iter().copied().collect();
        let lookup = |name: &str| values.get(name).map(|value| (*value).to_owned());
        build_store(
            "https://s3.example.com",
            "audio",
            "us-east-1",
            None,
            &lookup,
        )
        .map(|store| S3AudioStore {
            store: Arc::new(store),
        })
    }

    #[test]
    fn selects_ambient_credential_provider_from_environment() {
        let static_keys = ambient_store(&[
            ("AWS_ACCESS_KEY_ID", "key"),
            ("AWS_SECRET_ACCESS_KEY", "secret"),
            ("AWS_SESSION_TOKEN", "token"),
        ])
        .expect("static env store");
        assert!(
            format!("{:?}", static_keys.store.credentials()).contains("StaticCredentialProvider")
        );

        let web_identity = ambient_store(&[
            ("AWS_WEB_IDENTITY_TOKEN_FILE", "/tmp/token"),
            ("AWS_ROLE_ARN", "arn:aws:iam::123456789012:role/sap"),
        ])
        .expect("web identity store");
        assert!(format!("{:?}", web_identity.store.credentials()).contains("WebIdentityProvider"));

        let ecs = ambient_store(&[(
            "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
            "/v2/credentials/abc",
        )])
        .expect("ecs store");
        assert!(format!("{:?}", ecs.store.credentials()).contains("TaskCredentialProvider"));

        let eks = ambient_store(&[
            (
                "AWS_CONTAINER_CREDENTIALS_FULL_URI",
                "http://127.0.0.1:8080/credentials",
            ),
            ("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE", "/tmp/eks-token"),
        ])
        .expect("eks store");
        assert!(format!("{:?}", eks.store.credentials()).contains("EKSPodCredentialProvider"));

        let ec2 = ambient_store(&[]).expect("instance role store");
        assert!(format!("{:?}", ec2.store.credentials()).contains("InstanceCredentialProvider"));
    }

    #[test]
    fn environment_static_credentials_require_both_keys() {
        assert!(matches!(
            ambient_store(&[("AWS_ACCESS_KEY_ID", "key")]),
            Err(AudioStoreError::InvalidConfig(_))
        ));
        assert!(matches!(
            ambient_store(&[("AWS_SECRET_ACCESS_KEY", "secret")]),
            Err(AudioStoreError::InvalidConfig(_))
        ));
    }

    #[tokio::test]
    async fn environment_credentials_are_used_when_static_config_is_absent() {
        let store = ambient_store(&[
            ("AWS_ACCESS_KEY_ID", "env-key"),
            ("AWS_SECRET_ACCESS_KEY", "env-secret"),
            ("AWS_SESSION_TOKEN", "env-token"),
        ])
        .expect("static env store");
        let credential = store
            .store
            .credentials()
            .get_credential()
            .await
            .expect("credential");
        assert_eq!(credential.key_id, "env-key");
        assert_eq!(credential.secret_key, "env-secret");
        assert_eq!(credential.token.as_deref(), Some("env-token"));
    }

    #[tokio::test]
    async fn explicit_static_credentials_take_precedence_over_environment() {
        let values = HashMap::from([
            ("AWS_ACCESS_KEY_ID", "env-key"),
            ("AWS_SECRET_ACCESS_KEY", "env-secret"),
        ]);
        let lookup = |name: &str| values.get(name).map(|value| (*value).to_owned());
        let credentials = S3Credentials::new("configured-key", "configured-secret");
        let store = build_store(
            "https://s3.example.com",
            "audio",
            "us-east-1",
            Some(&credentials),
            &lookup,
        )
        .expect("static store");
        let credential = store
            .credentials()
            .get_credential()
            .await
            .expect("credential");
        assert_eq!(credential.key_id, "configured-key");
        assert_eq!(credential.secret_key, "configured-secret");
        assert_eq!(credential.token, None);
    }

    #[tokio::test]
    async fn signed_get_url_includes_temporary_session_token() {
        let credentials = S3Credentials::new("key", "secret").with_session_token("temp-token");
        let store = S3AudioStore::new("https://s3.example.com", "audio", "us-east-1", credentials)
            .expect("store");
        let url = store
            .signed_get_url("a/clip.wav")
            .await
            .expect("signed url")
            .expect("some url");
        assert!(url.contains("X-Amz-Security-Token=temp-token"), "{url}");
        assert!(url.contains("X-Amz-Signature="), "{url}");
    }
}
