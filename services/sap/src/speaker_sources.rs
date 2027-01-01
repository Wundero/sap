//! Named external speaker sources and snippet retrieval.
//!
//! Administrators configure named HTTP API and Postgres sources in the server
//! configuration file and allow them per app. Job policies carry only the source
//! name and caller-owned user identifiers; credentials, URLs, connection strings
//! and table names never enter policy JSON, API responses or logs.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::http::header;
use sap_domain::ResourceOwner;
use sap_domain::{NetworkClassifier, NetworkDirection};
use sap_processing::{
    AudioInput, BackendKind, ComplianceData, ComplianceDeclaration, ComplianceRequirements,
    Embedder, MAX_SPEAKER_IDS, ModelCompliance, NamedSpeakerSource, SpeakerCandidate,
};
use sap_store::Store;
use serde::Deserialize;
use serde_json::Value;
use sqlx::{Connection, Row};
use uuid::Uuid;

use crate::api::{ApiError, AppState};

/// Default cache lifetime for fetched API snippets when `Cache-Control` is absent (2 hours).
pub const DEFAULT_CACHE_TTL_SECONDS: u64 = 7200;
/// Maximum accepted cache lifetime for configured and response TTLs (24 hours).
pub const MAX_CACHE_TTL_SECONDS: u64 = 24 * 60 * 60;
/// Maximum size of one fetched audio snippet.
pub const MAX_SNIPPET_BYTES: usize = 10 * 1024 * 1024;
/// Maximum length of a source name.
pub const MAX_SOURCE_NAME_LENGTH: usize = 128;
/// Maximum length of one speaker or user identifier.
pub const MAX_SPEAKER_ID_LENGTH: usize = 512;
/// Outbound HTTP response timeout for external API snippets.
pub const API_TIMEOUT: Duration = Duration::from_secs(30);
/// Outbound HTTP connect timeout for external API snippets.
pub const API_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Timeout for connecting to an external Postgres source.
pub const POSTGRES_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Timeout for an external Postgres query.
pub const POSTGRES_QUERY_TIMEOUT: Duration = Duration::from_secs(15);
/// Maximum total audio bytes read from one external Postgres source per request.
pub const MAX_POSTGRES_SNIPPETS_BYTES: usize = 64 * 1024 * 1024;

/// Source configuration loaded from the server TOML file.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SpeakerSourcesConfig {
    /// Deployment-wide fallback cache lifetime in seconds when `Cache-Control` is absent.
    pub default_cache_ttl_seconds: Option<u64>,
    /// Named source definitions keyed by source name.
    #[serde(default)]
    pub sources: HashMap<String, SpeakerSourceConfig>,
}

/// One named speaker source definition.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SpeakerSourceConfig {
    /// HTTP JSON-free snippet API.
    #[serde(alias = "external_api")]
    Api {
        /// Base URL; snippets are fetched from `/api/user-audio-snippets/{user_id}`.
        base_url: String,
        /// Approved hostnames; defaults to the base URL host.
        #[serde(default)]
        allowed_hosts: Vec<String>,
        /// Optional bearer token sent to the source.
        #[serde(default)]
        token: Option<String>,
        /// Optional per-source cache lifetime override, when `Cache-Control` is absent.
        #[serde(default)]
        cache_ttl_seconds: Option<u64>,
        /// Compliance profile declared for this source.
        #[serde(default)]
        compliance: ComplianceDeclaration,
    },
    /// External Postgres `bytea` snippet table.
    #[serde(alias = "external_postgres")]
    Postgres {
        /// Read-only connection URL. Kept only in configuration.
        url: String,
        /// Table containing user id and audio snippet columns.
        table_name: String,
        /// Column holding the caller's user identifier.
        user_id_column: String,
        /// Column holding raw audio bytes (`bytea`).
        audio_snippet_column: String,
        /// Compliance profile declared for this source.
        #[serde(default)]
        compliance: ComplianceDeclaration,
    },
}

/// Errors returned by a speaker source.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SpeakerSourceError(pub String);

impl SpeakerSourceError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// Resolved speaker candidates and identifiers that could not be used.
#[derive(Debug, Clone, Default)]
pub struct SpeakerResolution {
    /// Candidates with embeddings ready for cosine matching.
    pub candidates: Vec<SpeakerCandidate>,
    /// Requested identifiers whose snippets were missing or undecodable.
    pub skipped_speaker_ids: Vec<String>,
}

/// A source of reference speaker candidates for a transcription job.
#[async_trait]
pub trait SpeakerSource: Send + Sync {
    /// Returns the compliance profile for this source.
    fn compliance(&self) -> ModelCompliance;

    /// Resolves `ids` into speaker candidate embeddings, skipping missing or invalid snippets.
    async fn resolve(
        &self,
        owner: ResourceOwner,
        ids: &[String],
        embedder: &dyn Embedder,
        requirements: ComplianceRequirements,
    ) -> Result<SpeakerResolution, SpeakerSourceError>;
}

#[derive(Clone, Default)]
struct SpeakerNetworkMeter {
    inner: Arc<RwLock<Option<(Store, NetworkClassifier)>>>,
}

impl SpeakerNetworkMeter {
    fn attach(&self, store: Store, classifier: NetworkClassifier) {
        *self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((store, classifier));
    }

    async fn record(
        &self,
        owner: ResourceOwner,
        source: &str,
        direction: NetworkDirection,
        url: &str,
        bytes: u64,
    ) {
        if bytes == 0 {
            return;
        }
        let pair = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some((store, classifier)) = pair else {
            return;
        };
        let class = classifier.classify_url(url);
        crate::metering::record_network(
            &store,
            owner,
            "speaker_source",
            direction,
            class,
            bytes,
            Some(source),
            None,
            None,
            None,
            None,
            None,
            None,
            format!("network:speaker_source:{}", Uuid::now_v7()),
        )
        .await;
    }
}

/// Registry of configured named speaker sources.
#[derive(Clone, Default)]
pub struct SpeakerSourceRegistry {
    sources: HashMap<String, Arc<dyn SpeakerSource>>,
    network: SpeakerNetworkMeter,
}

impl SpeakerSourceRegistry {
    /// Creates a registry from named sources.
    #[must_use]
    pub fn new(sources: HashMap<String, Arc<dyn SpeakerSource>>) -> Self {
        Self {
            sources,
            network: SpeakerNetworkMeter::default(),
        }
    }

    /// Attaches the durable network metering sink for configured sources.
    pub fn attach_network_meter(&self, store: Store, classifier: NetworkClassifier) {
        self.network.attach(store, classifier);
    }

    /// Looks up a configured source by name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<Arc<dyn SpeakerSource>> {
        self.sources.get(name).cloned()
    }

    /// Whether a source with `name` is configured.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.sources.contains_key(name)
    }
}

/// Stored speakers already enrolled in sap with retained sample embeddings.
pub struct StoredSpeakerSource {
    store: Store,
}

impl StoredSpeakerSource {
    /// Creates a stored speaker source backed by the platform store.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self { store }
    }
}

#[async_trait]
impl SpeakerSource for StoredSpeakerSource {
    fn compliance(&self) -> ModelCompliance {
        ModelCompliance::local()
    }

    async fn resolve(
        &self,
        owner: ResourceOwner,
        ids: &[String],
        embedder: &dyn Embedder,
        _requirements: ComplianceRequirements,
    ) -> Result<SpeakerResolution, SpeakerSourceError> {
        let speakers = self
            .store
            .list_speakers_with_embeddings(owner, &embedder.model_id())
            .await
            .map_err(|error| SpeakerSourceError::new(error.to_string()))?;
        let restricted = !ids.is_empty();
        let found: HashSet<String> = speakers
            .iter()
            .map(|entry| entry.speaker.external_id.clone())
            .collect();
        let mut candidates = Vec::new();
        let mut skipped_speaker_ids = Vec::new();
        for entry in speakers {
            let external_id = entry.speaker.external_id;
            if restricted && !ids.contains(&external_id) {
                continue;
            }
            if entry.embeddings.is_empty() {
                if restricted {
                    skipped_speaker_ids.push(external_id);
                }
                continue;
            }
            candidates.push(SpeakerCandidate {
                external_id,
                display_name: entry.speaker.display_name,
                candidate_names: entry.speaker.candidate_names,
                embeddings: entry.embeddings,
            });
        }
        if restricted {
            let mut reported = HashSet::new();
            for id in ids {
                if !found.contains(id) && reported.insert(id.clone()) {
                    skipped_speaker_ids.push(id.clone());
                }
            }
        }
        Ok(SpeakerResolution {
            candidates,
            skipped_speaker_ids,
        })
    }
}

/// Parsed `Cache-Control` directives relevant to snippet caching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheControl {
    /// `no-store`: never cache the response.
    pub no_store: bool,
    /// `no-cache`: revalidate before reuse; this cache refetches instead of storing.
    pub no_cache: bool,
    /// `max-age=N`: cache for `N` seconds.
    pub max_age_seconds: Option<u64>,
    /// `must-revalidate`: re-check with the server once past `max-age`.
    pub must_revalidate: bool,
}

impl CacheControl {
    /// Parse a `Cache-Control` header value.
    #[must_use]
    pub fn parse(header: &str) -> Self {
        let mut no_store = false;
        let mut no_cache = false;
        let mut max_age_seconds = None;
        let mut must_revalidate = false;
        for part in header.split(',') {
            let part = part.trim();
            let (name, value) = match part.split_once('=') {
                Some((n, v)) => (n.trim(), Some(v.trim().trim_matches('"'))),
                None => (part, None),
            };
            match name.to_ascii_lowercase().as_str() {
                "no-store" => no_store = true,
                "no-cache" => no_cache = true,
                "must-revalidate" => must_revalidate = true,
                "max-age" => max_age_seconds = value.and_then(|v| v.parse::<u64>().ok()),
                _ => {}
            }
        }
        Self {
            no_store,
            no_cache,
            max_age_seconds,
            must_revalidate,
        }
    }

    /// Effective cache TTL: `None` when `no-store` is set, otherwise
    /// `max-age` or the supplied `default` fallback.
    #[must_use]
    pub fn ttl(&self, default: u64) -> Option<u64> {
        if self.no_store || self.no_cache {
            None
        } else {
            Some(self.max_age_seconds.unwrap_or(default))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SnippetCacheKey {
    tenant_id: Uuid,
    app_id: Uuid,
    source: String,
    user_id: String,
}

impl SnippetCacheKey {
    fn new(owner: ResourceOwner, source: &str, user_id: &str) -> Self {
        Self {
            tenant_id: owner.tenant_id.0,
            app_id: owner.app_id.0,
            source: source.to_owned(),
            user_id: user_id.to_owned(),
        }
    }
}

#[derive(Debug, Clone)]
struct CachedSnippet {
    bytes: Vec<u8>,
    media_type: String,
    expires_at: Instant,
}

struct CacheState {
    entries: HashMap<SnippetCacheKey, CachedSnippet>,
    bytes: usize,
    max_bytes: usize,
    max_entries: usize,
}

/// Process-memory cache for fetched voice snippets, isolated by app and source.
///
/// Entries never touch Postgres or disk, expire according to `Cache-Control`, and are
/// bypassed for zero-retention requests.
pub struct SnippetCache {
    state: Mutex<CacheState>,
}

impl Default for SnippetCache {
    fn default() -> Self {
        Self::new(64 * 1024 * 1024, 1024)
    }
}

impl SnippetCache {
    /// Creates a cache bounded by total bytes and entry count.
    #[must_use]
    pub fn new(max_bytes: usize, max_entries: usize) -> Self {
        Self {
            state: Mutex::new(CacheState {
                entries: HashMap::new(),
                bytes: 0,
                max_bytes,
                max_entries: max_entries.max(1),
            }),
        }
    }

    fn get(&self, key: &SnippetCacheKey) -> Option<(Vec<u8>, String)> {
        self.get_at(key, Instant::now())
    }

    fn get_at(&self, key: &SnippetCacheKey, now: Instant) -> Option<(Vec<u8>, String)> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        Self::purge_expired(&mut state, now);
        let entry = state.entries.get(key)?;
        Some((entry.bytes.clone(), entry.media_type.clone()))
    }

    fn insert(&self, key: SnippetCacheKey, bytes: Vec<u8>, media_type: String, ttl: Duration) {
        self.insert_at(key, bytes, media_type, ttl, Instant::now());
    }

    fn insert_at(
        &self,
        key: SnippetCacheKey,
        bytes: Vec<u8>,
        media_type: String,
        ttl: Duration,
        now: Instant,
    ) {
        if ttl.is_zero() || bytes.len() > 64 * 1024 * 1024 {
            return;
        }
        let Some(expires_at) = now.checked_add(ttl) else {
            return;
        };
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        Self::purge_expired(&mut state, now);
        if bytes.len() > state.max_bytes {
            return;
        }
        if let Some(previous) = state.entries.remove(&key) {
            state.bytes = state.bytes.saturating_sub(previous.bytes.len());
        }
        while state.entries.len() >= state.max_entries
            || state.bytes + bytes.len() > state.max_bytes
        {
            let Some(oldest) = state
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(removed) = state.entries.remove(&oldest) {
                state.bytes = state.bytes.saturating_sub(removed.bytes.len());
            }
        }
        state.bytes += bytes.len();
        state.entries.insert(
            key,
            CachedSnippet {
                bytes,
                media_type,
                expires_at,
            },
        );
    }

    fn purge_expired(state: &mut CacheState, now: Instant) {
        let mut removed = 0_usize;
        state.entries.retain(|_, entry| {
            if entry.expires_at <= now {
                removed += entry.bytes.len();
                false
            } else {
                true
            }
        });
        state.bytes = state.bytes.saturating_sub(removed);
    }
}

/// External HTTP API speaker source with approved-host, redirect, size and time limits.
pub struct ExternalApiSource {
    name: String,
    base_url: reqwest::Url,
    allowed_hosts: Vec<String>,
    token: Option<String>,
    cache: Arc<SnippetCache>,
    default_cache_ttl_seconds: u64,
    override_cache_ttl_seconds: Option<u64>,
    client: reqwest::Client,
    compliance: ModelCompliance,
    network: SpeakerNetworkMeter,
}

impl ExternalApiSource {
    /// Validates configuration and builds an API speaker source.
    pub fn new(
        name: &str,
        base_url: &str,
        allowed_hosts: &[String],
        token: Option<String>,
        default_cache_ttl_seconds: u64,
        override_cache_ttl_seconds: Option<u64>,
        compliance: ComplianceDeclaration,
    ) -> Result<Self, String> {
        validate_source_name(name)?;
        let parsed = reqwest::Url::parse(base_url)
            .map_err(|_| format!("speaker source '{name}': base_url must be a valid URL"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(format!(
                "speaker source '{name}': base_url must use http or https"
            ));
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(format!(
                "speaker source '{name}': base_url must not contain credentials"
            ));
        }
        if parsed.query().is_some() || parsed.fragment().is_some() {
            return Err(format!(
                "speaker source '{name}': base_url must not contain a query or fragment"
            ));
        }
        let host = parsed
            .host_str()
            .ok_or_else(|| format!("speaker source '{name}': base_url must include a host"))?
            .to_ascii_lowercase();
        let mut allowed = if allowed_hosts.is_empty() {
            vec![host.clone()]
        } else {
            allowed_hosts
                .iter()
                .map(|value| {
                    let value = value.trim().to_ascii_lowercase();
                    if value.is_empty()
                        || value.contains('/')
                        || value.contains('@')
                        || value.contains(char::is_whitespace)
                    {
                        return Err(format!(
                            "speaker source '{name}': invalid approved host '{value}'"
                        ));
                    }
                    Ok(value)
                })
                .collect::<Result<Vec<_>, _>>()?
        };
        allowed.sort();
        allowed.dedup();
        if !allowed.contains(&host) {
            return Err(format!(
                "speaker source '{name}': base_url host '{host}' is not in allowed_hosts"
            ));
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(API_CONNECT_TIMEOUT)
            .timeout(API_TIMEOUT)
            .no_proxy()
            .build()
            .map_err(|error| format!("speaker source '{name}': build HTTP client: {error}"))?;
        Ok(Self {
            name: name.to_owned(),
            base_url: parsed,
            allowed_hosts: allowed,
            token,
            cache: Arc::new(SnippetCache::default()),
            default_cache_ttl_seconds,
            override_cache_ttl_seconds,
            client,
            compliance: compliance.resolve(BackendKind::Sidecar),
            network: SpeakerNetworkMeter::default(),
        })
    }

    fn with_network_meter(mut self, network: SpeakerNetworkMeter) -> Self {
        self.network = network;
        self
    }

    fn url_for(&self, user_id: &str) -> Result<reqwest::Url, SpeakerSourceError> {
        let mut url = self.base_url.clone();
        {
            let mut segments = url.path_segments_mut().map_err(|()| {
                SpeakerSourceError::new("speaker source base URL cannot be a base")
            })?;
            segments.pop_if_empty();
            segments.push("api");
            segments.push("user-audio-snippets");
            segments.push(user_id);
        }
        let host = url
            .host_str()
            .map(str::to_ascii_lowercase)
            .ok_or_else(|| SpeakerSourceError::new("speaker source URL has no host"))?;
        if !self.allowed_hosts.contains(&host) {
            return Err(SpeakerSourceError::new(format!(
                "speaker source '{}' host is not approved",
                self.name
            )));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(SpeakerSourceError::new(
                "speaker source URL has credentials",
            ));
        }
        Ok(url)
    }

    fn cache_ttl(&self) -> u64 {
        self.override_cache_ttl_seconds
            .unwrap_or(self.default_cache_ttl_seconds)
    }

    async fn fetch_snippet(
        &self,
        owner: ResourceOwner,
        user_id: &str,
    ) -> Result<Option<FetchedSnippet>, SpeakerSourceError> {
        let url = self.url_for(user_id)?;
        let mut request = self.client.get(url.clone());
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.map_err(|error| {
            SpeakerSourceError::new(format!(
                "speaker source '{}' fetch failed: {error}",
                self.name
            ))
        })?;
        let status = response.status();
        if matches!(status.as_u16(), 404 | 410) {
            tracing::warn!(source = %self.name, status = status.as_u16(), "speaker snippet missing; skipping");
            return Ok(None);
        }
        if !status.is_success() {
            return Err(SpeakerSourceError::new(format!(
                "speaker source '{}' returned {status}",
                self.name
            )));
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_SNIPPET_BYTES as u64)
        {
            tracing::warn!(source = %self.name, "speaker snippet exceeds size limit; skipping");
            return Ok(None);
        }
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("audio/wav")
            .to_ascii_lowercase();
        let base_media_type = content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned();
        if base_media_type.starts_with("application/json")
            || base_media_type.starts_with("text/html")
        {
            tracing::warn!(
                source = %self.name,
                content_type = %base_media_type,
                "speaker snippet has non-audio content type; skipping"
            );
            return Ok(None);
        }
        let cache_control = response
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok())
            .map(CacheControl::parse);
        let cache_ttl = cache_control
            .as_ref()
            .and_then(|control| control.ttl(self.cache_ttl()))
            .map(|ttl| ttl.min(MAX_CACHE_TTL_SECONDS));
        let mut response = response;
        let mut bytes = Vec::new();
        loop {
            let chunk = response.chunk().await.map_err(|error| {
                SpeakerSourceError::new(format!(
                    "speaker source '{}' read failed: {error}",
                    self.name
                ))
            })?;
            let Some(chunk) = chunk else { break };
            if bytes.len() + chunk.len() > MAX_SNIPPET_BYTES {
                tracing::warn!(source = %self.name, "speaker snippet exceeds size limit; skipping");
                return Ok(None);
            }
            bytes.extend_from_slice(&chunk);
        }
        self.network
            .record(
                owner,
                &self.name,
                NetworkDirection::In,
                url.as_str(),
                bytes.len() as u64,
            )
            .await;
        Ok(Some(FetchedSnippet {
            bytes,
            media_type: base_media_type,
            cache_ttl_seconds: cache_ttl,
        }))
    }
}

struct FetchedSnippet {
    bytes: Vec<u8>,
    media_type: String,
    cache_ttl_seconds: Option<u64>,
}

#[async_trait]
impl SpeakerSource for ExternalApiSource {
    fn compliance(&self) -> ModelCompliance {
        self.compliance
    }

    async fn resolve(
        &self,
        owner: ResourceOwner,
        ids: &[String],
        embedder: &dyn Embedder,
        requirements: ComplianceRequirements,
    ) -> Result<SpeakerResolution, SpeakerSourceError> {
        validate_external_ids(ids)?;
        let mut candidates = Vec::new();
        let mut skipped_speaker_ids = Vec::new();
        for user_id in ids {
            let key = SnippetCacheKey::new(owner, &self.name, user_id);
            let cached = if requirements.zero_retention {
                None
            } else {
                self.cache.get(&key)
            };
            let (bytes, media_type, cache_ttl_seconds) = if let Some((bytes, media_type)) = cached {
                (bytes, media_type, None)
            } else {
                let Some(fetched) = self.fetch_snippet(owner, user_id).await? else {
                    skipped_speaker_ids.push(user_id.clone());
                    continue;
                };
                (fetched.bytes, fetched.media_type, fetched.cache_ttl_seconds)
            };
            if sap_processing::decode_pcm16k(&bytes, &media_type)
                .await
                .is_err()
            {
                tracing::warn!(
                    source = %self.name,
                    user_id = %user_id,
                    "speaker snippet is not decodable audio; skipping"
                );
                skipped_speaker_ids.push(user_id.clone());
                continue;
            }
            if !requirements.zero_retention
                && let Some(ttl_seconds) = cache_ttl_seconds
            {
                self.cache.insert(
                    key,
                    bytes.clone(),
                    media_type.clone(),
                    Duration::from_secs(ttl_seconds),
                );
            }
            let embedding = embedder
                .embed(AudioInput {
                    bytes: &bytes,
                    media_type: &media_type,
                })
                .await
                .map_err(|error| {
                    SpeakerSourceError::new(format!(
                        "speaker source '{}' embedding failed: {error}",
                        self.name
                    ))
                })?;
            candidates.push(SpeakerCandidate {
                external_id: user_id.clone(),
                display_name: Some(user_id.clone()),
                candidate_names: Vec::new(),
                embeddings: vec![embedding],
            });
        }
        Ok(SpeakerResolution {
            candidates,
            skipped_speaker_ids,
        })
    }
}

/// External Postgres speaker source with validated identifiers and read-only access.
pub struct ExternalPostgresSource {
    name: String,
    url: String,
    table_name: String,
    user_id_column: String,
    audio_snippet_column: String,
    compliance: ModelCompliance,
    network: SpeakerNetworkMeter,
}

impl ExternalPostgresSource {
    /// Validates identifiers and builds an external Postgres source.
    pub fn new(
        name: &str,
        url: &str,
        table_name: &str,
        user_id_column: &str,
        audio_snippet_column: &str,
        compliance: ComplianceDeclaration,
    ) -> Result<Self, String> {
        validate_source_name(name)?;
        validate_identifier("table_name", table_name)
            .map_err(|error| format!("speaker source '{name}': {error}"))?;
        validate_identifier("user_id_column", user_id_column)
            .map_err(|error| format!("speaker source '{name}': {error}"))?;
        validate_identifier("audio_snippet_column", audio_snippet_column)
            .map_err(|error| format!("speaker source '{name}': {error}"))?;
        if url.trim().is_empty() {
            return Err(format!("speaker source '{name}': url is required"));
        }
        Ok(Self {
            name: name.to_owned(),
            url: url.to_owned(),
            table_name: table_name.to_owned(),
            user_id_column: user_id_column.to_owned(),
            audio_snippet_column: audio_snippet_column.to_owned(),
            compliance: compliance.resolve(BackendKind::Sidecar),
            network: SpeakerNetworkMeter::default(),
        })
    }

    fn with_network_meter(mut self, network: SpeakerNetworkMeter) -> Self {
        self.network = network;
        self
    }

    async fn fetch_rows(
        &self,
        user_ids: &[String],
    ) -> Result<Vec<(String, Vec<u8>)>, SpeakerSourceError> {
        validate_identifier("table_name", &self.table_name)
            .map_err(|error| SpeakerSourceError::new(error.to_string()))?;
        validate_identifier("user_id_column", &self.user_id_column)
            .map_err(|error| SpeakerSourceError::new(error.to_string()))?;
        validate_identifier("audio_snippet_column", &self.audio_snippet_column)
            .map_err(|error| SpeakerSourceError::new(error.to_string()))?;
        let sql = format!(
            "SELECT \"{}\", \"{}\" FROM \"{}\" WHERE \"{}\" = ANY($1)",
            self.audio_snippet_column, self.user_id_column, self.table_name, self.user_id_column
        );
        let mut connection = tokio::time::timeout(
            POSTGRES_CONNECT_TIMEOUT,
            sqlx::PgConnection::connect(&self.url),
        )
        .await
        .map_err(|_| {
            SpeakerSourceError::new(format!(
                "speaker source '{}': postgres connection timed out",
                self.name
            ))
        })?
        .map_err(|_| {
            SpeakerSourceError::new(format!(
                "speaker source '{}': postgres connection failed",
                self.name
            ))
        })?;
        let mut tx = tokio::time::timeout(POSTGRES_QUERY_TIMEOUT, async {
            let mut tx = connection.begin().await.map_err(|_| {
                SpeakerSourceError::new(format!(
                    "speaker source '{}': postgres transaction failed",
                    self.name
                ))
            })?;
            sqlx::query("SET TRANSACTION READ ONLY")
                .execute(&mut *tx)
                .await
                .map_err(|_| {
                    SpeakerSourceError::new(format!(
                        "speaker source '{}': postgres read-only transaction failed",
                        self.name
                    ))
                })?;
            sqlx::query("SET LOCAL statement_timeout = '15s'")
                .execute(&mut *tx)
                .await
                .map_err(|_| {
                    SpeakerSourceError::new(format!(
                        "speaker source '{}': postgres timeout setup failed",
                        self.name
                    ))
                })?;
            Ok::<_, SpeakerSourceError>(tx)
        })
        .await
        .map_err(|_| {
            SpeakerSourceError::new(format!(
                "speaker source '{}': postgres transaction setup timed out",
                self.name
            ))
        })??;
        let output = tokio::time::timeout(POSTGRES_QUERY_TIMEOUT, async {
            let mut output = Vec::new();
            let mut total_bytes = 0_usize;
            {
                let mut rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                    .bind(user_ids)
                    .fetch(&mut *tx);
                while let Some(row) = futures_util::TryStreamExt::try_next(&mut rows)
                    .await
                    .map_err(|_| {
                        SpeakerSourceError::new(format!(
                            "speaker source '{}': postgres query failed",
                            self.name
                        ))
                    })?
                {
                    let user_id: String = row.try_get(1).map_err(|_| {
                        SpeakerSourceError::new(format!(
                            "speaker source '{}': invalid user id column",
                            self.name
                        ))
                    })?;
                    let audio: Vec<u8> = row.try_get(0).map_err(|_| {
                        SpeakerSourceError::new(format!(
                            "speaker source '{}': audio column is not bytea",
                            self.name
                        ))
                    })?;
                    if audio.len() > MAX_SNIPPET_BYTES {
                        tracing::warn!(
                            source = %self.name,
                            user_id = %user_id,
                            "speaker snippet exceeds size limit; skipping"
                        );
                        continue;
                    }
                    if total_bytes.saturating_add(audio.len()) > MAX_POSTGRES_SNIPPETS_BYTES {
                        tracing::warn!(
                            source = %self.name,
                            "speaker snippets exceed total size limit; stopping"
                        );
                        break;
                    }
                    total_bytes += audio.len();
                    output.push((user_id, audio));
                }
            }
            Ok::<_, SpeakerSourceError>(output)
        })
        .await
        .map_err(|_| {
            SpeakerSourceError::new(format!(
                "speaker source '{}': postgres query timed out",
                self.name
            ))
        })??;
        if tokio::time::timeout(POSTGRES_QUERY_TIMEOUT, tx.rollback())
            .await
            .is_err()
        {
            tracing::warn!(source = %self.name, "postgres rollback timed out");
        }
        drop(connection);
        Ok(output)
    }
}

#[async_trait]
impl SpeakerSource for ExternalPostgresSource {
    fn compliance(&self) -> ModelCompliance {
        self.compliance
    }

    async fn resolve(
        &self,
        owner: ResourceOwner,
        ids: &[String],
        embedder: &dyn Embedder,
        _requirements: ComplianceRequirements,
    ) -> Result<SpeakerResolution, SpeakerSourceError> {
        validate_external_ids(ids)?;
        let rows = self.fetch_rows(ids).await?;
        let row_bytes: u64 = rows.iter().map(|(_, bytes)| bytes.len() as u64).sum();
        self.network
            .record(
                owner,
                &self.name,
                NetworkDirection::In,
                &self.url,
                row_bytes,
            )
            .await;
        let mut grouped: HashMap<String, Vec<Vec<u8>>> = HashMap::new();
        for (user_id, bytes) in rows {
            grouped.entry(user_id).or_default().push(bytes);
        }
        let mut candidates = Vec::new();
        let mut skipped_speaker_ids = Vec::new();
        for user_id in ids {
            let Some(snippets) = grouped.remove(user_id) else {
                skipped_speaker_ids.push(user_id.clone());
                continue;
            };
            let mut embeddings = Vec::new();
            for bytes in snippets {
                if sap_processing::decode_pcm16k(&bytes, "audio/wav")
                    .await
                    .is_err()
                {
                    continue;
                }
                let embedding = embedder
                    .embed(AudioInput {
                        bytes: &bytes,
                        media_type: "audio/wav",
                    })
                    .await
                    .map_err(|error| {
                        SpeakerSourceError::new(format!(
                            "speaker source '{}' embedding failed: {error}",
                            self.name
                        ))
                    })?;
                embeddings.push(embedding);
            }
            if embeddings.is_empty() {
                skipped_speaker_ids.push(user_id.clone());
                continue;
            }
            candidates.push(SpeakerCandidate {
                external_id: user_id.clone(),
                display_name: Some(user_id.clone()),
                candidate_names: Vec::new(),
                embeddings,
            });
        }
        Ok(SpeakerResolution {
            candidates,
            skipped_speaker_ids,
        })
    }
}

/// Validates a SQL identifier against the strict allowlist `^[A-Za-z_][A-Za-z0-9_]*$`.
///
/// Invalid identifiers are rejected outright, never escaped or transformed.
pub fn validate_identifier(name: &str, value: &str) -> Result<(), SpeakerSourceError> {
    if is_valid_identifier(value) {
        Ok(())
    } else {
        Err(SpeakerSourceError::new(format!(
            "invalid SQL identifier for {name}: '{value}' (must match ^[A-Za-z_][A-Za-z0-9_]*$)"
        )))
    }
}

/// Manual equivalent of the allowlist regex `^[A-Za-z_][A-Za-z0-9_]*$`.
#[must_use]
pub fn is_valid_identifier(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn validate_source_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > MAX_SOURCE_NAME_LENGTH
        || name.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("invalid speaker source name '{name}'"));
    }
    Ok(())
}

pub(crate) fn validate_external_ids(ids: &[String]) -> Result<(), SpeakerSourceError> {
    if ids.is_empty() {
        return Err(SpeakerSourceError::new(
            "speaker source requires at least one user id",
        ));
    }
    if ids.len() > MAX_SPEAKER_IDS {
        return Err(SpeakerSourceError::new(format!(
            "too many speaker ids: maximum is {MAX_SPEAKER_IDS}"
        )));
    }
    for id in ids {
        if id.is_empty() || id.len() > MAX_SPEAKER_ID_LENGTH {
            return Err(SpeakerSourceError::new(
                "speaker ids must be non-empty and at most 512 bytes",
            ));
        }
    }
    Ok(())
}

pub(crate) fn build_registry(
    config: SpeakerSourcesConfig,
) -> Result<SpeakerSourceRegistry, String> {
    let default_ttl = config
        .default_cache_ttl_seconds
        .unwrap_or(DEFAULT_CACHE_TTL_SECONDS);
    if default_ttl > MAX_CACHE_TTL_SECONDS {
        return Err(format!(
            "speaker_sources.default_cache_ttl_seconds must be at most {MAX_CACHE_TTL_SECONDS}"
        ));
    }
    let mut sources: HashMap<String, Arc<dyn SpeakerSource>> = HashMap::new();
    let network = SpeakerNetworkMeter::default();
    for (name, source) in config.sources {
        validate_source_name(&name)?;
        let built: Arc<dyn SpeakerSource> = match source {
            SpeakerSourceConfig::Api {
                base_url,
                allowed_hosts,
                token,
                cache_ttl_seconds,
                compliance,
            } => {
                if cache_ttl_seconds.is_some_and(|ttl| ttl > MAX_CACHE_TTL_SECONDS) {
                    return Err(format!(
                        "speaker source '{name}': cache_ttl_seconds must be at most {MAX_CACHE_TTL_SECONDS}"
                    ));
                }
                Arc::new(
                    ExternalApiSource::new(
                        &name,
                        &base_url,
                        &allowed_hosts,
                        token,
                        default_ttl,
                        cache_ttl_seconds,
                        compliance,
                    )?
                    .with_network_meter(network.clone()),
                )
            }
            SpeakerSourceConfig::Postgres {
                url,
                table_name,
                user_id_column,
                audio_snippet_column,
                compliance,
            } => Arc::new(
                ExternalPostgresSource::new(
                    &name,
                    &url,
                    &table_name,
                    &user_id_column,
                    &audio_snippet_column,
                    compliance,
                )?
                .with_network_meter(network.clone()),
            ),
        };
        sources.insert(name, built);
    }
    Ok(SpeakerSourceRegistry { sources, network })
}

/// Validates and normalizes the speaker selection in a request policy.
///
/// Enforces that requests carry only a configured source name and bounded user ids (or
/// stored `speaker_ids`), that the app is allowed to use the source, and that the source
/// satisfies the session's compliance requirements.
pub(crate) async fn validate_policy(
    state: &AppState,
    owner: ResourceOwner,
    policy: &mut Value,
    requirements: &ComplianceRequirements,
) -> Result<(), ApiError> {
    let object = policy
        .as_object_mut()
        .ok_or_else(|| ApiError::BadRequest("policy must be a JSON object".into()))?;
    for legacy in [
        "api_base_url",
        "postgres_url",
        "table_name",
        "user_id_column",
        "audio_snippet_column",
    ] {
        if object.contains_key(legacy) {
            return Err(ApiError::BadRequest(format!(
                "policy field '{legacy}' is not accepted; configure named speaker sources on the server"
            )));
        }
    }

    let mut stored_ids = Vec::new();
    if let Some(value) = object.get("speaker_ids").filter(|value| !value.is_null()) {
        stored_ids = serde_json::from_value::<Vec<String>>(value.clone())
            .map_err(|_| ApiError::BadRequest("speaker_ids must be an array of strings".into()))?;
        validate_stored_ids(&stored_ids)?;
    }

    let Some(raw_source) = object.remove("speaker_source") else {
        return Ok(());
    };
    if raw_source.is_null() {
        return Ok(());
    }
    let source = serde_json::from_value::<NamedSpeakerSource>(raw_source)
        .map_err(|error| ApiError::BadRequest(format!("invalid speaker_source: {error}")))?;
    if !stored_ids.is_empty() {
        return Err(ApiError::BadRequest(
            "speaker_ids and speaker_source cannot be combined".into(),
        ));
    }
    if source.name.is_empty() || source.name.len() > MAX_SOURCE_NAME_LENGTH {
        return Err(ApiError::BadRequest(
            "speaker_source.name must be a non-empty source name".into(),
        ));
    }
    validate_external_ids(&source.user_ids)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let configured = state
        .speaker_sources
        .get(&source.name)
        .ok_or_else(|| ApiError::BadRequest(format!("unknown speaker source '{}'", source.name)))?;
    if !state
        .store
        .speaker_source_allowed(owner.app_id, &source.name)
        .await?
    {
        return Err(ApiError::Forbidden);
    }
    for data in [ComplianceData::Audio, ComplianceData::Embeddings] {
        configured
            .compliance()
            .check(requirements, data)
            .map_err(|reason| {
                ApiError::BadRequest(format!(
                    "speaker source '{}' is not permitted by the session compliance policy: {reason}",
                    source.name
                ))
            })?;
    }
    let normalized =
        serde_json::to_value(&source).map_err(|error| ApiError::Internal(error.to_string()))?;
    object.insert("speaker_source".into(), normalized);
    Ok(())
}

fn validate_stored_ids(ids: &[String]) -> Result<(), ApiError> {
    if ids.len() > MAX_SPEAKER_IDS {
        return Err(ApiError::BadRequest(format!(
            "too many speaker ids: maximum is {MAX_SPEAKER_IDS}"
        )));
    }
    for id in ids {
        if id.is_empty() || id.len() > MAX_SPEAKER_ID_LENGTH {
            return Err(ApiError::BadRequest(
                "speaker ids must be non-empty and at most 512 bytes".into(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_processing::ComplianceLevel;

    fn key(user_id: &str) -> SnippetCacheKey {
        SnippetCacheKey {
            tenant_id: Uuid::from_u128(1),
            app_id: Uuid::from_u128(2),
            source: "directory".into(),
            user_id: user_id.into(),
        }
    }

    #[test]
    fn parse_no_store() {
        let cc = CacheControl::parse("no-store");
        assert!(cc.no_store);
        assert_eq!(cc.ttl(7200), None);
    }

    #[test]
    fn parse_max_age() {
        let cc = CacheControl::parse("max-age=3600");
        assert_eq!(cc.max_age_seconds, Some(3600));
        assert_eq!(cc.ttl(7200), Some(3600));
    }

    #[test]
    fn parse_must_revalidate() {
        let cc = CacheControl::parse("max-age=60, must-revalidate");
        assert!(cc.must_revalidate);
        assert_eq!(cc.max_age_seconds, Some(60));
        assert_eq!(cc.ttl(7200), Some(60));
    }

    #[test]
    fn parse_multiple_directives() {
        let cc = CacheControl::parse("max-age=120, public, must-revalidate");
        assert_eq!(cc.max_age_seconds, Some(120));
        assert!(cc.must_revalidate);
        assert!(!cc.no_store);
    }

    #[test]
    fn parse_no_store_wins_over_max_age() {
        let cc = CacheControl::parse("no-store, max-age=60");
        assert!(cc.no_store);
        assert_eq!(cc.ttl(7200), None);
    }

    #[test]
    fn parse_case_insensitive_and_unknown() {
        let cc = CacheControl::parse("MAX-AGE=30, immutable, private");
        assert_eq!(cc.max_age_seconds, Some(30));
        assert_eq!(cc.ttl(7200), Some(30));
    }

    #[test]
    fn parse_no_cache_skips_storage() {
        let cc = CacheControl::parse("no-cache");
        assert!(cc.no_cache);
        assert_eq!(cc.ttl(7200), None);
    }

    #[test]
    fn ttl_falls_back_to_default() {
        let cc = CacheControl::parse("public");
        assert_eq!(cc.ttl(7200), Some(7200));
    }

    #[test]
    fn valid_identifiers_pass() {
        for id in [
            "users",
            "user_id",
            "audio_snippet",
            "MyTable",
            "column_1",
            "_private",
        ] {
            assert!(is_valid_identifier(id), "{id} should be valid");
            assert!(validate_identifier("table_name", id).is_ok());
        }
    }

    #[test]
    fn invalid_identifiers_rejected() {
        for id in [
            "table; DROP TABLE users--",
            "\"quoted\"",
            "table name",
            "1table",
            "",
            "col@bad",
        ] {
            assert!(!is_valid_identifier(id), "{id} should be invalid");
            let err = validate_identifier("table_name", id).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains(id), "error names the value: {msg}");
        }
    }

    #[test]
    fn validate_identifier_names_field() {
        let err = validate_identifier("audio_snippet_column", "bad column").unwrap_err();
        assert!(
            err.to_string().contains("audio_snippet_column"),
            "error names field"
        );
    }

    #[test]
    fn cache_entries_are_scoped_and_expire() {
        let cache = SnippetCache::new(1024, 4);
        let now = Instant::now();
        let entry_key = key("u1");
        cache.insert_at(
            entry_key.clone(),
            b"audio".to_vec(),
            "audio/wav".into(),
            Duration::from_secs(60),
            now,
        );
        assert_eq!(cache.get_at(&entry_key, now).unwrap().0, b"audio");
        let other_app = SnippetCacheKey {
            app_id: Uuid::from_u128(3),
            ..entry_key.clone()
        };
        assert!(cache.get_at(&other_app, now).is_none());
        assert!(
            cache
                .get_at(&entry_key, now + Duration::from_secs(61))
                .is_none()
        );
    }

    #[test]
    fn zero_ttl_does_not_cache() {
        let cache = SnippetCache::new(1024, 4);
        let now = Instant::now();
        let entry_key = key("u1");
        cache.insert_at(
            entry_key.clone(),
            b"audio".to_vec(),
            "audio/wav".into(),
            Duration::ZERO,
            now,
        );
        assert!(cache.get_at(&entry_key, now).is_none());
    }

    #[test]
    fn rejects_credentials_and_unapproved_hosts_in_api_config() {
        let err = ExternalApiSource::new(
            "bad",
            "https://user:pass@example.com",
            &[],
            None,
            7200,
            None,
            ComplianceDeclaration::default(),
        )
        .err()
        .unwrap();
        assert!(err.contains("credentials"), "{err}");
        let err = ExternalApiSource::new(
            "bad",
            "https://example.com",
            &["other.example.com".into()],
            None,
            7200,
            None,
            ComplianceDeclaration::default(),
        )
        .err()
        .unwrap();
        assert!(err.contains("allowed_hosts"), "{err}");
    }

    struct FixedEmbedder;

    #[async_trait]
    impl Embedder for FixedEmbedder {
        async fn embed(
            &self,
            _audio: AudioInput<'_>,
        ) -> Result<Vec<f32>, sap_processing::TranscribeError> {
            Ok(vec![1.0, 0.0])
        }
    }

    fn wav() -> Vec<u8> {
        sap_processing::pcm16k_to_wav(&vec![0_i16; 1600]).unwrap()
    }

    fn owner() -> ResourceOwner {
        ResourceOwner {
            tenant_id: sap_domain::TenantId(Uuid::from_u128(10)),
            app_id: sap_domain::AppId(Uuid::from_u128(11)),
        }
    }

    fn open_requirements() -> ComplianceRequirements {
        ComplianceRequirements::for_level(ComplianceLevel::Open)
    }

    #[tokio::test]
    async fn api_source_caches_respects_cache_control_and_skips_missing_or_invalid() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/user-audio-snippets/u1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Content-Type", "audio/wav")
                    .insert_header("Cache-Control", "max-age=3600")
                    .set_body_bytes(wav()),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/user-audio-snippets/nostore"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Content-Type", "audio/wav")
                    .insert_header("Cache-Control", "no-store")
                    .set_body_bytes(wav()),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/user-audio-snippets/invalid"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Content-Type", "audio/wav")
                    .set_body_bytes(b"not audio".to_vec()),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/user-audio-snippets/html"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Content-Type", "text/html")
                    .set_body_string("<html>login</html>"),
            )
            .mount(&server)
            .await;
        let source = ExternalApiSource::new(
            "directory",
            &server.uri(),
            &[],
            None,
            7200,
            None,
            ComplianceDeclaration::default(),
        )
        .unwrap();
        let ids = vec![
            "u1".to_owned(),
            "nostore".to_owned(),
            "missing".to_owned(),
            "invalid".to_owned(),
            "html".to_owned(),
        ];
        let first = source
            .resolve(owner(), &ids, &FixedEmbedder, open_requirements())
            .await
            .unwrap();
        assert_eq!(first.candidates.len(), 2);
        assert_eq!(
            first.skipped_speaker_ids,
            vec!["missing", "invalid", "html"]
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 5);

        let second = source
            .resolve(
                owner(),
                &["u1".to_owned(), "nostore".to_owned()],
                &FixedEmbedder,
                open_requirements(),
            )
            .await
            .unwrap();
        assert_eq!(second.candidates.len(), 2);
        assert_eq!(server.received_requests().await.unwrap().len(), 6);

        let zero_retention = ComplianceRequirements {
            zero_retention: true,
            ..open_requirements()
        };
        source
            .resolve(owner(), &["u1".to_owned()], &FixedEmbedder, zero_retention)
            .await
            .unwrap();
        assert_eq!(server.received_requests().await.unwrap().len(), 7);
    }

    #[tokio::test]
    async fn api_source_does_not_follow_redirects() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/user-audio-snippets/u1"))
            .respond_with(
                ResponseTemplate::new(302).insert_header("Location", "/api/user-audio-snippets/u2"),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/user-audio-snippets/u2"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Content-Type", "audio/wav")
                    .set_body_bytes(wav()),
            )
            .mount(&server)
            .await;
        let source = ExternalApiSource::new(
            "directory",
            &server.uri(),
            &[],
            None,
            7200,
            None,
            ComplianceDeclaration::default(),
        )
        .unwrap();
        let error = source
            .resolve(
                owner(),
                &["u1".to_owned()],
                &FixedEmbedder,
                open_requirements(),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("302"), "{error}");
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].url.path().ends_with("/u1"));
    }

    #[test]
    fn api_url_encodes_user_id_path_segments() {
        let source = ExternalApiSource::new(
            "directory",
            "https://snippets.example.com",
            &[],
            None,
            7200,
            None,
            ComplianceDeclaration::default(),
        )
        .unwrap();
        let url = source.url_for("../admin?x=1#frag").unwrap();
        assert_eq!(url.host_str(), Some("snippets.example.com"));
        assert!(url.path().starts_with("/api/user-audio-snippets/"));
        assert!(url.query().is_none());
        assert!(url.fragment().is_none());
        assert!(!url.path().contains("/admin"));
    }

    #[test]
    fn overflow_ttl_is_not_cached_and_does_not_panic() {
        let cache = SnippetCache::new(1024, 4);
        let now = Instant::now();
        let entry_key = key("u1");
        cache.insert_at(
            entry_key.clone(),
            b"audio".to_vec(),
            "audio/wav".into(),
            Duration::MAX,
            now,
        );
        assert!(cache.get_at(&entry_key, now).is_none());
    }

    #[test]
    fn source_config_rejects_unknown_fields_and_excessive_ttl() {
        let typo: Result<SpeakerSourcesConfig, _> = toml::from_str(
            r#"
            [sources.directory]
            type = "api"
            base_url = "https://snippets.example.com"
            allowed_host = ["snippets.example.com"]
            "#,
        );
        assert!(typo.is_err());

        let excessive: SpeakerSourcesConfig = toml::from_str(
            r#"
            default_cache_ttl_seconds = 999999999999
            [sources.directory]
            type = "api"
            base_url = "https://snippets.example.com"
            "#,
        )
        .unwrap();
        let error = build_registry(excessive).err().unwrap();
        assert!(error.contains("default_cache_ttl_seconds"), "{error}");

        let excessive_source: SpeakerSourcesConfig = toml::from_str(
            r#"
            [sources.directory]
            type = "api"
            base_url = "https://snippets.example.com"
            cache_ttl_seconds = 999999999999
            "#,
        )
        .unwrap();
        let error = build_registry(excessive_source).err().unwrap();
        assert!(error.contains("cache_ttl_seconds"), "{error}");
    }

    #[tokio::test]
    async fn api_source_handles_huge_max_age_and_oversized_snippet() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/user-audio-snippets/huge"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Content-Type", "audio/wav")
                    .insert_header("Cache-Control", "max-age=18446744073709551615")
                    .set_body_bytes(wav()),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/user-audio-snippets/oversized"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Content-Type", "audio/wav")
                    .set_body_bytes(vec![0_u8; MAX_SNIPPET_BYTES + 1]),
            )
            .mount(&server)
            .await;
        let source = ExternalApiSource::new(
            "directory",
            &server.uri(),
            &[],
            None,
            7200,
            None,
            ComplianceDeclaration::default(),
        )
        .unwrap();
        let resolution = source
            .resolve(
                owner(),
                &["huge".to_owned(), "oversized".to_owned()],
                &FixedEmbedder,
                open_requirements(),
            )
            .await
            .unwrap();
        assert_eq!(resolution.candidates.len(), 1);
        assert_eq!(resolution.candidates[0].external_id, "huge");
        assert_eq!(resolution.skipped_speaker_ids, vec!["oversized"]);
    }

    #[test]
    fn policy_rejects_urls_connection_strings_and_table_names() {
        for payload in [
            serde_json::json!({"speaker_source": {"name": "crm", "user_ids": ["u1"], "api_base_url": "https://evil"}}),
            serde_json::json!({"speaker_source": {"name": "crm", "user_ids": ["u1"], "postgres_url": "postgres://x"}}),
            serde_json::json!({"speaker_source": {"name": "crm", "user_ids": ["u1"], "table_name": "users"}}),
            serde_json::json!({"speaker_source": {"type": "external_api", "user_ids": ["u1"]}}),
        ] {
            let parsed =
                serde_json::from_value::<NamedSpeakerSource>(payload["speaker_source"].clone());
            assert!(parsed.is_err(), "{payload} must be rejected");
        }
    }
}
