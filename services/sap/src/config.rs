use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::email::{
    EmailBackendConfig, EmailBranding, EmailConfig, EmailMessagesConfig, SecretSource, SesConfig,
    SmtpConfig, SmtpTlsMode, catalog::normalize_base_url,
};
use sap_audio_store::{AudioDestinationInfo, AudioStore, AudioStoreRegistry, LocalAudioStore};
use sap_cluster::{ModelPolicy, ReplicaCount};
use sap_domain::{NetworkClass, NetworkClassifier};
use sap_processing::{
    ComplianceLevel, CompliancePolicy, ConfidenceConfig, DeploymentCompliance, LoudnessConfig,
    ModelRegistry, PipelineSpec, S3WeightConfig, ValidatedPipeline,
};
use serde::Deserialize;

pub struct Config {
    pub database_url: String,
    pub bind: SocketAddr,
    /// Optional separate listener address for private admin routes.
    pub admin_bind: Option<SocketAddr>,
    pub auth_mode: crate::auth::AuthMode,
    pub oidc: Option<crate::auth::OidcConfig>,
    pub oauth_issuer: String,
    /// Optional override for the STS endpoint used to verify AWS role callers.
    pub oauth_aws_sts_endpoint: Option<String>,
    pub oauth_client_metadata_enabled: bool,
    pub oauth_max_clients_per_app: i64,
    pub oauth_registrations_per_minute: i64,
    pub oauth_unused_client_ttl_seconds: i64,
    pub audio_stores: AudioStoreRegistry,
    pub speaker_sources: crate::speaker_sources::SpeakerSourceRegistry,
    pub api: bool,
    pub live: bool,
    pub correction: bool,
    pub recordings: bool,
    pub worker: bool,
    pub roles: crate::scheduling::Roles,
    pub live_max_sessions: usize,
    pub recordings_concurrency: usize,
    pub recordings_queues: Vec<String>,
    pub correction_concurrency: usize,
    pub correction_max_pending: usize,
    pub correction_max_age_ms: u64,
    pub asr_url: Option<String>,
    pub asr_primary_url: Option<String>,
    pub asr_tertiary_url: Option<String>,
    pub live_models: sap_processing::StreamingModelConfig,
    pub asr_primary_weight: f32,
    pub asr_secondary_weight: f32,
    pub asr_tertiary_weight: f32,
    pub asr_window_ms: u64,
    pub asr_batch: sap_processing::BatchConfig,
    pub qa_flag_threshold: f64,
    pub echo: sap_processing::EchoConfig,
    pub confidence: ConfidenceConfig,
    pub speech_second_check: LoudnessConfig,
    pub filter_invented_text: bool,
    pub diarization: Option<DiarizationBackendConfig>,
    pub embedding_url: Option<String>,
    pub embedding_model: Option<String>,
    pub tts_primary_url: Option<String>,
    pub tts_fallback_url: Option<String>,
    pub tts_default_voice: String,
    pub llm_url: Option<String>,
    pub llm_model: String,
    pub llm_api_key: Option<String>,
    pub llm_system_prompt: String,
    pub wake_backend: String,
    pub wake_model_path: Option<String>,
    pub retention_seconds: u64,
    pub retention_conversations_seconds: u64,
    pub retention_speech_requests_seconds: u64,
    pub retention_speaker_samples_seconds: u64,
    pub shutdown_timeout: std::time::Duration,
    pub worker_id: String,
    pub worker_concurrency: usize,
    pub rolling_correction_concurrency: usize,
    pub worker_queues: Vec<String>,
    pub log_filter: Option<String>,
    pub log_format: String,
    pub model_pipeline: Option<ModelPipelineConfig>,
    pub compliance: DeploymentCompliance,
    pub audit: AuditConfig,
    pub cluster: Option<ClusterConfig>,
    pub tenant_default_limits: BTreeMap<String, i64>,
    /// Setting keys or prefixes locked to this deployment file.
    pub settings_locked: Vec<String>,
    pub usage: UsageConfig,
    pub network: NetworkClassifier,
    pub costs: sap_domain::cost::PriceBook,
    pub reporting: ReportingConfig,
    pub email: Option<EmailConfig>,
    pub signup: SignupConfig,
    pub gpu_worker: GpuWorkerConfig,
    pub health_bind: Option<SocketAddr>,
}

/// Deployment-configured tenant sign-up mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignupMode {
    /// New tenants require a single-use admin invite (default).
    Invite,
    /// New tenants are created pending until an admin approves them.
    Approval,
    /// New tenants activate after email verification with low starting limits.
    Open,
    /// No public sign-up.
    Closed,
}

impl SignupMode {
    /// Returns the configured value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Invite => "invite",
            Self::Approval => "approval",
            Self::Open => "open",
            Self::Closed => "closed",
        }
    }

    /// Parses a configured value.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "invite" => Some(Self::Invite),
            "approval" => Some(Self::Approval),
            "open" => Some(Self::Open),
            "closed" => Some(Self::Closed),
            _ => None,
        }
    }
}

/// Minimum admin invite lifetime in seconds.
pub const MIN_INVITE_TTL_SECONDS: u64 = 60;
/// Maximum admin invite lifetime in seconds (90 days).
pub const MAX_INVITE_TTL_SECONDS: u64 = 90 * 24 * 60 * 60;

/// Deployment sign-up mode, open-mode bounds, rate limits, and notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignupConfig {
    /// Sign-up mode.
    pub mode: SignupMode,
    /// Low quota limits applied to open-mode sign-ups.
    pub open_limits: BTreeMap<String, i64>,
    /// Optional admin spend limit applied to open-mode sign-ups.
    pub open_spend_limit_usd: Option<String>,
    /// Maximum number of open-mode tenants that may be created.
    pub open_cap: i64,
    /// Sign-up requests allowed per source address per hour.
    pub rate_limit_per_hour: i64,
    /// Sign-up requests allowed per email address per hour.
    pub address_rate_limit_per_hour: i64,
    /// Sign-up requests allowed deployment-wide per hour.
    pub deployment_rate_limit_per_hour: i64,
    /// Default admin invite lifetime.
    pub invite_ttl_seconds: u64,
    /// Optional deployment admin webhook URL for new sign-up notices.
    pub admin_webhook_url: Option<String>,
}

impl Default for SignupConfig {
    fn default() -> Self {
        Self {
            mode: SignupMode::Invite,
            open_limits: BTreeMap::from([
                ("concurrent_jobs".into(), 2),
                ("concurrent_live_sessions".into(), 2),
                ("uploaded_bytes_month".into(), 104_857_600),
                ("processed_audio_seconds_month".into(), 3_600),
                ("llm_tokens_month".into(), 100_000),
                ("tts_characters_month".into(), 10_000),
                ("stored_bytes".into(), 536_870_912),
                ("ws_connections".into(), 4),
                ("requests_per_minute".into(), 120),
            ]),
            open_spend_limit_usd: None,
            open_cap: 100,
            rate_limit_per_hour: 20,
            address_rate_limit_per_hour: 5,
            deployment_rate_limit_per_hour: 200,
            invite_ttl_seconds: 86_400 * 7,
            admin_webhook_url: None,
        }
    }
}

impl SignupConfig {
    /// Parses the effective sign-up settings document, keeping defaults for absent keys.
    #[must_use]
    pub fn from_document(document: &serde_json::Value) -> Self {
        let defaults = Self::default();
        let mode = document
            .get("signup.mode")
            .and_then(serde_json::Value::as_str)
            .and_then(SignupMode::parse)
            .unwrap_or(defaults.mode);
        let open_limits = document
            .get("signup.open_limits")
            .and_then(serde_json::Value::as_object)
            .map(|object| {
                object
                    .iter()
                    .filter_map(|(key, value)| value.as_i64().map(|limit| (key.clone(), limit)))
                    .collect()
            })
            .unwrap_or(defaults.open_limits);
        let open_spend_limit_usd = match document.get("signup.open_spend_limit_usd") {
            Some(serde_json::Value::String(value)) => Some(value.clone()),
            Some(serde_json::Value::Number(value)) => Some(value.to_string()),
            _ => None,
        };
        let open_cap = document
            .get("signup.open_cap")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(defaults.open_cap);
        let rate_limit_per_hour = document
            .get("signup.rate_limit_per_hour")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(defaults.rate_limit_per_hour);
        let address_rate_limit_per_hour = document
            .get("signup.address_rate_limit_per_hour")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(defaults.address_rate_limit_per_hour);
        let deployment_rate_limit_per_hour = document
            .get("signup.deployment_rate_limit_per_hour")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(defaults.deployment_rate_limit_per_hour);
        let invite_ttl_seconds = document
            .get("signup.invite_ttl_seconds")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(defaults.invite_ttl_seconds);
        let admin_webhook_url = document
            .get("signup.admin_webhook_url")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        Self {
            mode,
            open_limits,
            open_spend_limit_usd,
            open_cap,
            rate_limit_per_hour,
            address_rate_limit_per_hour,
            deployment_rate_limit_per_hour,
            invite_ttl_seconds,
            admin_webhook_url,
        }
    }

    /// Returns the open starting limits parsed as integers.
    #[must_use]
    pub fn open_limit_map(&self) -> BTreeMap<String, i64> {
        self.open_limits.clone()
    }

    /// Returns the open admin spend limit in USD, when valid.
    #[must_use]
    pub fn open_spend_limit(&self) -> Option<rust_decimal::Decimal> {
        self.open_spend_limit_usd
            .as_deref()
            .and_then(|value| sap_domain::cost::parse_decimal(value.trim()).ok())
            .filter(|value| *value >= rust_decimal::Decimal::ZERO)
    }
}

/// Deployment-wide reporting behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReportingConfig {
    /// Whether tenant reporting endpoints may return dollar amounts.
    pub dollars_enabled: bool,
}

impl Default for ReportingConfig {
    fn default() -> Self {
        Self {
            dollars_enabled: true,
        }
    }
}

/// Usage-ledger detail and rollup retention settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageConfig {
    /// Retain detail records for this many seconds; zero keeps them indefinitely.
    pub detail_retention_seconds: u64,
    /// Retain hourly/daily rollups for this many seconds; zero keeps them indefinitely.
    pub rollup_retention_seconds: u64,
}

/// Cluster membership and placement settings for this node.
#[derive(Debug, Clone)]
pub struct ClusterConfig {
    /// Gossip topic shared by the cluster.
    pub topic: String,
    /// Static seed peers (`node_id` or `node_id@addr`).
    pub seeds: Vec<String>,
    /// DNS TXT record names used for platform discovery.
    pub discovery_dns: Vec<String>,
    /// Explicitly admitted peer node ids.
    pub allowed_peers: Vec<String>,
    /// Shared join secret for nodes not in `allowed_peers`.
    pub secret: Option<String>,
    /// Optional stable iroh endpoint secret key.
    pub key: Option<String>,
    /// Whether iroh relay servers are disabled.
    pub relay_disabled: bool,
    /// Optional local iroh bind address.
    pub bind: Option<SocketAddr>,
    /// Peer heartbeat interval in milliseconds.
    pub heartbeat_ms: u64,
    /// Platform discovery refresh interval in milliseconds.
    pub discovery_interval_ms: u64,
    /// Peer liveness timeout in milliseconds.
    pub peer_timeout_ms: u64,
    /// Optional availability zone advertised for replica spreading.
    pub zone: Option<String>,
    /// Per-model replica copy policies keyed by `model@version` or model id.
    pub model_copies: BTreeMap<String, ModelPolicy>,
}

/// Default model audit retention: six years.
pub const DEFAULT_AUDIT_RETENTION_SECONDS: u64 = 6 * 365 * 24 * 60 * 60;

/// Model audit retention and export sink configuration.
#[derive(Debug, Clone)]
pub struct AuditConfig {
    /// Retention period for audit records and delivered outbox rows.
    pub retention_seconds: u64,
    /// Configured export sinks fed through the transactional outbox.
    pub sinks: Vec<AuditSinkConfig>,
}

impl Default for AuditConfig {
    fn default() -> Self {
        Self {
            retention_seconds: DEFAULT_AUDIT_RETENTION_SECONDS,
            sinks: Vec::new(),
        }
    }
}

impl AuditConfig {
    /// Returns configured sink names exported in the outbox.
    #[must_use]
    pub fn sink_names(&self) -> Vec<String> {
        self.sinks
            .iter()
            .map(AuditSinkConfig::name)
            .map(str::to_owned)
            .collect()
    }
}

/// One configured audit export sink.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AuditSinkConfig {
    /// AWS CloudTrail Lake partner ingestion (`PutAuditEvents`).
    CloudtrailLake {
        /// Unique sink name written to outbox rows.
        name: String,
        /// CloudTrail Lake data API endpoint, for example `https://cloudtrail-data.us-east-1.amazonaws.com`.
        endpoint: String,
        /// AWS region used for SigV4 signing.
        region: String,
        /// CloudTrail Lake channel ARN.
        channel_arn: String,
        /// Required external id for the channel integration.
        external_id: String,
        /// AWS access key id; falls back to `AWS_ACCESS_KEY_ID`.
        #[serde(default)]
        access_key_id: Option<String>,
        /// AWS secret access key; falls back to `AWS_SECRET_ACCESS_KEY`.
        #[serde(default)]
        secret_access_key: Option<String>,
        /// Optional AWS session token; falls back to `AWS_SESSION_TOKEN`.
        #[serde(default)]
        session_token: Option<String>,
    },
    /// Generic HTTPS webhook that receives audit record JSON.
    Webhook {
        /// Unique sink name written to outbox rows.
        name: String,
        /// Destination URL.
        url: String,
        /// Optional bearer token sent in the Authorization header.
        #[serde(default)]
        bearer_token: Option<String>,
    },
}

impl AuditSinkConfig {
    /// Returns the configured sink name.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::CloudtrailLake { name, .. } | Self::Webhook { name, .. } => name,
        }
    }
}

/// Crash-isolated shared GPU worker settings.
#[derive(Debug, Clone, PartialEq)]
pub struct GpuWorkerConfig {
    /// Default compute backend requested from `transcribe-cpp` (`auto`, `cpu`, `cuda`, ...).
    pub backend: String,
    /// Optional exact device selector.
    pub device: Option<String>,
    /// Shared child for all models or one child per model.
    pub isolation: sap_gpu_worker::IsolationMode,
    /// Child startup and model load timeout in seconds.
    pub load_timeout_seconds: u64,
    /// Per-request transcribe timeout in seconds.
    pub transcribe_timeout_seconds: u64,
    /// Consecutive child crashes before the circuit breaker opens.
    pub max_consecutive_crashes: u32,
    /// Maximum crashes attributed to one clip before it fails without retry.
    pub max_clip_crashes: u32,
    /// Delay before restarting a crashed child.
    pub restart_backoff_ms: u64,
    /// Optional GPU memory override in MiB for startup fit validation.
    pub gpu_memory_mb: Option<u64>,
}

impl Default for GpuWorkerConfig {
    fn default() -> Self {
        Self {
            backend: "auto".into(),
            device: None,
            isolation: sap_gpu_worker::IsolationMode::Shared,
            load_timeout_seconds: 300,
            transcribe_timeout_seconds: 120,
            max_consecutive_crashes: 3,
            max_clip_crashes: 2,
            restart_backoff_ms: 100,
            gpu_memory_mb: None,
        }
    }
}

/// Validated model registry and pipeline configuration for this node.
#[derive(Clone)]
pub struct ModelPipelineConfig {
    /// Manifest files reloaded for new sessions.
    pub manifests: Vec<PathBuf>,
    /// Verified weight cache directory.
    pub cache_dir: PathBuf,
    /// Deployment licence policy.
    pub compliance: CompliancePolicy,
    /// Raw pipeline specification reloaded with manifests.
    pub spec: PipelineSpec,
    /// Validated pipeline bindings.
    pub pipeline: ValidatedPipeline,
    /// S3 bucket that stores model weights.
    pub s3: S3WeightConfig,
    /// Worker ASR window bound.
    pub window_ms: u64,
    /// Per-model single-model review calibration.
    pub confidence: ConfidenceConfig,
    /// Loudness second-check thresholds used when earshot finds no speech.
    pub speech_second_check: LoudnessConfig,
    /// Whether invented model output filters run on raw segments.
    pub filter_invented_text: bool,
    /// Segment batching and parallelism settings.
    pub asr_batch: sap_processing::BatchConfig,
    /// Shared GPU worker child settings.
    pub gpu_worker: GpuWorkerConfig,
    /// Whether this process runs the worker role (GPU memory preflight applies).
    pub worker_role: bool,
}

/// Diarization backend selected in configuration.
#[derive(Debug, Clone, PartialEq)]
pub enum DiarizationBackendConfig {
    /// Existing HTTP diarization service using the `/diarize` protocol.
    Http {
        /// Base URL of the service.
        url: String,
    },
    /// In-process speakrs backend with chunking for long recordings.
    Speakrs {
        /// Directory containing the pinned speakrs model files.
        model_dir: PathBuf,
        /// `cpu`, `cuda`, `cuda-fast`, `coreml`, `coreml-fast`, or `migraphx`.
        execution_mode: String,
        /// Maximum audio per speakrs run in seconds.
        max_chunk_seconds: u64,
        /// Overlap context past each chunk boundary in seconds.
        overlap_seconds: u64,
        /// AHC merge threshold passed to speakrs.
        ahc_threshold: f32,
        /// Minimum cosine similarity for matching speakers across chunks.
        cross_chunk_threshold: f32,
    },
}

#[derive(Default, Deserialize)]
struct FileConfig {
    #[serde(default)]
    server: ServerConfig,
    #[serde(default)]
    database: DatabaseConfig,
    #[serde(default)]
    audio: AudioConfig,
    #[serde(default)]
    speaker_sources: crate::speaker_sources::SpeakerSourcesConfig,
    #[serde(default)]
    worker: WorkerConfig,
    #[serde(default)]
    recordings: RecordingsFileConfig,
    #[serde(default)]
    correction: CorrectionFileConfig,
    #[serde(default)]
    embedding: EmbeddingConfig,
    #[serde(default)]
    diarization: DiarizationFileConfig,
    #[serde(default)]
    tts: TtsConfig,
    #[serde(default)]
    agent: AgentConfig,
    #[serde(default)]
    wake: WakeConfig,
    #[serde(default)]
    retention: RetentionConfig,
    #[serde(default)]
    logging: LoggingConfig,
    #[serde(default)]
    live: LiveConfigFile,
    #[serde(default)]
    models: ModelsConfig,
    #[serde(default)]
    compliance: ComplianceConfig,
    #[serde(default)]
    audit: AuditFileConfig,
    pipeline: Option<PipelineSpec>,
    #[serde(default)]
    cluster: ClusterFileConfig,
    #[serde(default)]
    tenants: TenantsFileConfig,
    #[serde(default)]
    settings: SettingsFileConfig,
    #[serde(default)]
    usage: UsageFileConfig,
    #[serde(default)]
    network: NetworkFileConfig,
    #[serde(default)]
    costs: sap_domain::cost::PriceBook,
    #[serde(default)]
    reporting: ReportingFileConfig,
    #[serde(default)]
    email: EmailFileConfig,
    #[serde(default)]
    signup: SignupFileConfig,
    #[serde(default)]
    gpu_worker: GpuWorkerFileConfig,
}

#[derive(Default, Deserialize)]
struct ReportingFileConfig {
    dollars_enabled: Option<bool>,
}

#[derive(Default, Deserialize)]
struct NetworkFileConfig {
    region: Option<String>,
    #[serde(default)]
    same_region_hosts: Vec<String>,
    client_class: Option<String>,
}

#[derive(Default, Deserialize)]
struct SettingsFileConfig {
    #[serde(default)]
    locked: Vec<String>,
}

#[derive(Default, Deserialize)]
struct TenantsFileConfig {
    #[serde(default)]
    default_limits: BTreeMap<String, i64>,
}

#[derive(Default, Deserialize)]
struct SignupFileConfig {
    mode: Option<String>,
    #[serde(default)]
    open_limits: BTreeMap<String, i64>,
    open_spend_limit_usd: Option<String>,
    open_cap: Option<i64>,
    rate_limit_per_hour: Option<i64>,
    address_rate_limit_per_hour: Option<i64>,
    deployment_rate_limit_per_hour: Option<i64>,
    invite_ttl_seconds: Option<u64>,
    admin_webhook_url: Option<String>,
}

#[derive(Default, Deserialize)]
struct UsageFileConfig {
    detail_retention_seconds: Option<u64>,
    rollup_retention_seconds: Option<u64>,
}

#[derive(Default, Deserialize)]
struct EmailFileConfig {
    backend: Option<String>,
    from_address: Option<String>,
    reply_to_address: Option<String>,
    rate_limit_per_second: Option<u32>,
    retention_days: Option<u64>,
    brand_name: Option<String>,
    brand_logo_url: Option<String>,
    brand_primary_color: Option<String>,
    brand_background_color: Option<String>,
    brand_text_color: Option<String>,
    panel_url: Option<String>,
    admin_url: Option<String>,
    support_url: Option<String>,
    verification_ttl_seconds: Option<u64>,
    verification_resend_seconds: Option<u64>,
    verification_resend_limit: Option<u32>,
    address_hourly_limit: Option<u32>,
    tenant_hourly_limit: Option<u32>,
    #[serde(default)]
    admin_addresses: Vec<String>,
    locale: Option<String>,
    #[serde(default)]
    ses: SesFileConfig,
    #[serde(default)]
    smtp: SmtpFileConfig,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SesFileConfig {
    region: Option<String>,
    configuration_set: Option<String>,
    notification_topic_arn: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SmtpFileConfig {
    host: Option<String>,
    port: Option<u16>,
    tls: Option<String>,
    username: Option<String>,
    password_env: Option<String>,
    password_file: Option<PathBuf>,
    password_command: Option<String>,
    ca_file: Option<PathBuf>,
}

#[derive(Default, Deserialize)]
struct ClusterFileConfig {
    enabled: Option<bool>,
    topic: Option<String>,
    seeds: Option<Vec<String>>,
    discovery_dns: Option<Vec<String>>,
    allowed_peers: Option<Vec<String>>,
    secret: Option<String>,
    key: Option<String>,
    relay: Option<String>,
    bind: Option<String>,
    heartbeat_ms: Option<u64>,
    discovery_interval_ms: Option<u64>,
    peer_timeout_ms: Option<u64>,
    zone: Option<String>,
    #[serde(default)]
    model_copies: BTreeMap<String, ModelCopiesFileConfig>,
}

#[derive(Default, Deserialize)]
struct ModelCopiesFileConfig {
    #[serde(default)]
    min: Option<u32>,
    #[serde(default)]
    max: Option<ReplicaCount>,
}

#[derive(Default, Deserialize)]
struct ModelsConfig {
    manifest_dir: Option<PathBuf>,
    manifests: Option<Vec<PathBuf>>,
    cache_dir: Option<PathBuf>,
    commercial_use: Option<bool>,
    s3: Option<S3WeightConfig>,
}

#[derive(Default, Deserialize)]
struct ServerConfig {
    bind: Option<String>,
    admin_bind: Option<String>,
    health_bind: Option<String>,
    roles: Option<Vec<String>>,
    shutdown_timeout_seconds: Option<u64>,
}

#[derive(Default, Deserialize)]
struct GpuWorkerFileConfig {
    backend: Option<String>,
    device: Option<String>,
    isolation: Option<String>,
    load_timeout_seconds: Option<u64>,
    transcribe_timeout_seconds: Option<u64>,
    max_consecutive_crashes: Option<u32>,
    max_clip_crashes: Option<u32>,
    restart_backoff_ms: Option<u64>,
    gpu_memory_mb: Option<u64>,
}

#[derive(Default, Deserialize)]
struct DatabaseConfig {
    url: Option<String>,
}

#[derive(Default, Deserialize)]
struct AudioConfig {
    default_destination: Option<String>,
    #[serde(default)]
    destinations: HashMap<String, DestinationConfig>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum DestinationConfig {
    Local {
        root: PathBuf,
        #[serde(default)]
        lifecycle_days: Option<u64>,
    },
    S3 {
        endpoint: String,
        bucket: String,
        region: String,
        access_key_id: Option<String>,
        secret_access_key: Option<String>,
        session_token: Option<String>,
        #[serde(default)]
        lifecycle_days: Option<u64>,
    },
}

#[derive(Default, Deserialize)]
struct EmbeddingConfig {
    url: Option<String>,
    model: Option<String>,
}

#[derive(Default, Deserialize)]
struct DiarizationFileConfig {
    backend: Option<String>,
    url: Option<String>,
    model_dir: Option<PathBuf>,
    execution_mode: Option<String>,
    max_chunk_seconds: Option<u64>,
    overlap_seconds: Option<u64>,
    ahc_threshold: Option<f32>,
    cross_chunk_threshold: Option<f32>,
}

#[derive(Default, Deserialize)]
struct TtsConfig {
    primary_url: Option<String>,
    fallback_url: Option<String>,
    default_voice: Option<String>,
}

#[derive(Default, Deserialize)]
struct AgentConfig {
    llm_url: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    system_prompt: Option<String>,
}

#[derive(Default, Deserialize)]
struct WakeConfig {
    backend: Option<String>,
    model_path: Option<String>,
}

#[derive(Default, Deserialize)]
struct RetentionConfig {
    seconds: Option<u64>,
    conversations_seconds: Option<u64>,
    speech_requests_seconds: Option<u64>,
    speaker_samples_seconds: Option<u64>,
}

#[derive(Default, Deserialize)]
struct LoggingConfig {
    filter: Option<String>,
    format: Option<String>,
}

#[derive(Default, Deserialize)]
struct LiveConfigFile {
    fallback_url: Option<String>,
    max_sessions: Option<usize>,
    #[serde(default)]
    fast_languages: HashMap<String, String>,
}

#[derive(Default, Deserialize)]
struct RecordingsFileConfig {
    concurrency: Option<usize>,
    queues: Option<Vec<String>>,
}

#[derive(Default, Deserialize)]
struct CorrectionFileConfig {
    concurrency: Option<usize>,
    max_pending: Option<usize>,
    max_age_ms: Option<u64>,
}

#[derive(Default, Deserialize)]
struct AuditFileConfig {
    retention_seconds: Option<u64>,
    #[serde(default)]
    sinks: Vec<AuditSinkConfig>,
}

#[derive(Default, Deserialize)]
struct ComplianceConfig {
    default_level: Option<String>,
    #[serde(alias = "max_level", alias = "loosest_allowed_level")]
    loosest_level: Option<String>,
    require_override_reason: Option<bool>,
}

#[derive(Default, Deserialize)]
struct WorkerConfig {
    asr_url: Option<String>,
    asr_primary_url: Option<String>,
    asr_tertiary_url: Option<String>,
    asr_primary_weight: Option<f32>,
    asr_secondary_weight: Option<f32>,
    asr_tertiary_weight: Option<f32>,
    asr_window_ms: Option<u64>,
    asr_batch_size: Option<usize>,
    asr_batch_wait_ms: Option<u64>,
    asr_max_parallel_segments: Option<usize>,
    qa_flag_threshold: Option<f64>,
    echo_max_delay_ms: Option<u64>,
    echo_max_level_db: Option<f32>,
    echo_max_residual_ratio: Option<f32>,
    echo_min_envelope_correlation: Option<f32>,
    echo_min_text_similarity: Option<f32>,
    echo_text_window_ms: Option<u64>,
    confidence: Option<ConfidenceConfig>,
    second_check: Option<SecondCheckFileConfig>,
    filter_invented_text: Option<bool>,
    diarization_url: Option<String>,
    id: Option<String>,
    concurrency: Option<usize>,
    rolling_correction_concurrency: Option<usize>,
    queues: Option<Vec<String>>,
}

#[derive(Default, Deserialize)]
struct SecondCheckFileConfig {
    margin_db: Option<f32>,
    raised_floor_db: Option<f32>,
    min_run_ms: Option<u64>,
    loud_frame_share: Option<f32>,
}

fn build_confidence(
    configured: Option<ConfidenceConfig>,
    qa_flag_threshold: f64,
) -> Result<ConfidenceConfig, String> {
    let mut confidence = configured.unwrap_or_default();
    confidence.default.threshold = qa_flag_threshold;
    confidence.validate()?;
    Ok(confidence)
}

fn build_filter_invented_text(configured: Option<bool>) -> Result<bool, String> {
    Ok(parse_env_bool("SAP_FILTER_INVENTED_TEXT")?
        .or(configured)
        .unwrap_or(true))
}

fn build_second_check(configured: Option<SecondCheckFileConfig>) -> Result<LoudnessConfig, String> {
    let configured = configured.unwrap_or_default();
    let mut second_check = LoudnessConfig::default();
    if let Some(value) =
        env_parse("SAP_SPEECH_SECOND_CHECK_RAISED_FLOOR_DB")?.or(configured.raised_floor_db)
    {
        second_check.raised_floor_db = value;
    }
    if let Some(value) = env_parse("SAP_SPEECH_SECOND_CHECK_MARGIN_DB")?.or(configured.margin_db) {
        second_check.margin_db = value;
    }
    if let Some(value) = env_parse("SAP_SPEECH_SECOND_CHECK_MIN_RUN_MS")?.or(configured.min_run_ms)
    {
        second_check.min_run_ms = value;
    }
    if let Some(value) =
        env_parse("SAP_SPEECH_SECOND_CHECK_LOUD_FRAME_SHARE")?.or(configured.loud_frame_share)
    {
        second_check.loud_frame_share = value;
    }
    second_check.validate()?;
    Ok(second_check)
}

/// Loads only the email configuration for the `sap email` command.
pub fn email_config_from_environment() -> Result<Option<EmailConfig>, String> {
    let (file, _) = load_file()?;
    build_email_config(file.email)
}

impl Config {
    pub fn load() -> Result<Self, String> {
        let (file, config_dir) = load_file()?;
        let database_url = std::env::var("DATABASE_URL")
            .ok()
            .or(file.database.url)
            .ok_or("DATABASE_URL or database.url is required")?;
        let bind: SocketAddr = std::env::var("SAP_BIND")
            .ok()
            .or(file.server.bind)
            .unwrap_or_else(|| "0.0.0.0:8080".into())
            .parse()
            .map_err(|error| format!("invalid bind address: {error}"))?;
        let admin_bind = build_admin_bind(
            std::env::var("SAP_ADMIN_BIND").ok(),
            file.server.admin_bind,
            bind,
        )?;
        let auth_mode = match std::env::var("SAP_AUTH_MODE").ok().as_deref() {
            None | Some("api_key") | Some("oidc") => crate::auth::AuthMode::Required,
            Some("disabled") => {
                let explicitly_allowed = std::env::var("SAP_ALLOW_INSECURE_LOCAL")
                    .is_ok_and(|value| value == "1" || value.eq_ignore_ascii_case("true"));
                if !explicitly_allowed
                    || !bind.ip().is_loopback()
                    || admin_bind.is_some_and(|address| !address.ip().is_loopback())
                {
                    return Err(
                        "SAP_AUTH_MODE=disabled requires SAP_ALLOW_INSECURE_LOCAL=1 and loopback bind addresses"
                            .into(),
                    );
                }
                crate::auth::AuthMode::Disabled
            }
            Some(other) => return Err(format!("unknown SAP_AUTH_MODE: {other}")),
        };
        let oidc_issuer = std::env::var("SAP_OIDC_ISSUER").ok();
        let oidc_audience = std::env::var("SAP_OIDC_AUDIENCE").ok();
        let oidc_jwks_uri = std::env::var("SAP_OIDC_JWKS_URL").ok();
        let oidc = match (oidc_issuer, oidc_audience, oidc_jwks_uri) {
            (None, None, None) => None,
            (Some(issuer), Some(audience), Some(jwks_uri)) => Some(crate::auth::OidcConfig {
                issuer,
                audience,
                jwks_uri,
                cache_ttl: std::time::Duration::from_secs(
                    env_parse("SAP_OIDC_JWKS_TTL_SECONDS")?.unwrap_or(300_u64),
                ),
            }),
            _ => {
                return Err(
                    "SAP_OIDC_ISSUER, SAP_OIDC_AUDIENCE, and SAP_OIDC_JWKS_URL are required together"
                        .into(),
                );
            }
        };
        if std::env::var("SAP_AUTH_MODE").as_deref() == Ok("oidc") && oidc.is_none() {
            return Err("SAP_AUTH_MODE=oidc requires OIDC configuration".into());
        }
        let oauth_issuer = std::env::var("SAP_OAUTH_ISSUER")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "https://sap.local".into());
        let oauth_aws_sts_endpoint = std::env::var("SAP_AWS_STS_ENDPOINT")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        if let Some(endpoint) = oauth_aws_sts_endpoint.as_deref() {
            let url = reqwest::Url::parse(endpoint)
                .map_err(|error| format!("invalid SAP_AWS_STS_ENDPOINT: {error}"))?;
            if url.scheme() != "https"
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
                || !matches!(url.path(), "" | "/")
                || url.host().is_none()
            {
                return Err(
                    "SAP_AWS_STS_ENDPOINT must be an https origin without credentials, query, fragment, or path"
                        .into(),
                );
            }
        }
        let oauth_client_metadata_enabled =
            parse_env_bool("SAP_OAUTH_CLIENT_METADATA_ENABLED")?.unwrap_or(false);
        let oauth_max_clients_per_app = env_parse("SAP_OAUTH_MAX_CLIENTS_PER_APP")?
            .unwrap_or(100_i64)
            .max(1);
        let oauth_registrations_per_minute = env_parse("SAP_OAUTH_REGISTRATIONS_PER_MINUTE")?
            .unwrap_or(10_i64)
            .max(1);
        let oauth_unused_client_ttl_seconds = env_parse("SAP_OAUTH_UNUSED_CLIENT_TTL_SECONDS")?
            .unwrap_or(30 * 24 * 60 * 60_i64)
            .max(0);
        let role_names = std::env::var("SAP_ROLES")
            .ok()
            .map(|roles| roles.split(',').map(str::trim).map(str::to_owned).collect())
            .or(file.server.roles);
        let roles = match role_names {
            Some(names) => crate::scheduling::Roles::parse(&names)?,
            None => crate::scheduling::Roles::all(),
        };
        let api = roles.http();
        let live = roles.live;
        let correction = roles.correction;
        let recordings = roles.recordings;
        let worker = roles.worker();
        let live_max_sessions = env_parse("SAP_LIVE_MAX_SESSIONS")?
            .or(file.live.max_sessions)
            .unwrap_or(64);
        let health_bind = match env_nonempty("SAP_HEALTH_BIND").or(file.server.health_bind) {
            Some(value) => Some(
                value
                    .parse::<SocketAddr>()
                    .map_err(|error| format!("invalid health_bind/SAP_HEALTH_BIND: {error}"))?,
            ),
            None => None,
        };
        if api && health_bind == Some(bind) {
            return Err("health_bind/SAP_HEALTH_BIND must differ from the API bind address".into());
        }
        let gpu_worker = build_gpu_worker(file.gpu_worker)?;
        let embedding_url = env_nonempty("SAP_EMBEDDING_URL").or(file.embedding.url);
        let embedding_model = env_nonempty("SAP_EMBEDDING_MODEL").or(file.embedding.model);
        let tts_primary_url = env_nonempty("SAP_TTS_PRIMARY_URL").or(file.tts.primary_url);
        let tts_fallback_url = env_nonempty("SAP_TTS_FALLBACK_URL").or(file.tts.fallback_url);
        let tts_default_voice = std::env::var("SAP_TTS_DEFAULT_VOICE")
            .ok()
            .or(file.tts.default_voice)
            .unwrap_or_else(|| "default".into());
        let llm_url = std::env::var("SAP_LLM_URL").ok().or(file.agent.llm_url);
        let llm_model = std::env::var("SAP_LLM_MODEL")
            .ok()
            .or(file.agent.model)
            .unwrap_or_else(|| "default".into());
        let llm_api_key = std::env::var("SAP_LLM_API_KEY").ok().or(file.agent.api_key);
        let llm_system_prompt = std::env::var("SAP_LLM_SYSTEM_PROMPT")
            .ok()
            .or(file.agent.system_prompt)
            .unwrap_or_else(|| "You are a concise, helpful voice assistant.".into());
        let wake_backend = std::env::var("SAP_WAKE_BACKEND")
            .ok()
            .or(file.wake.backend)
            .unwrap_or_else(|| "text".into());
        let wake_model_path = std::env::var("SAP_WAKE_MODEL_PATH")
            .ok()
            .or(file.wake.model_path);
        let asr_batch = build_asr_batch(&file.worker)?;
        let legacy_worker_queues = std::env::var("SAP_WORKER_QUEUES")
            .ok()
            .map(|value| split_queue_list(&value))
            .or(file.worker.queues.clone());
        let worker_queues = legacy_worker_queues
            .clone()
            .unwrap_or_else(|| vec!["default".into()]);
        let explicit_recordings_queues = std::env::var("SAP_RECORDINGS_QUEUES")
            .ok()
            .map(|value| split_queue_list(&value))
            .or(file.recordings.queues);
        let recordings_queues =
            resolve_recordings_queues(explicit_recordings_queues, legacy_worker_queues);
        validate_queues(&recordings_queues)?;
        let retention_seconds = env_parse("SAP_RETENTION_SECONDS")?
            .or(file.retention.seconds)
            .unwrap_or(0);
        let retention_conversations_seconds = env_parse("SAP_RETENTION_CONVERSATIONS_SECONDS")?
            .or(file.retention.conversations_seconds)
            .unwrap_or(0);
        let retention_speech_requests_seconds = env_parse("SAP_RETENTION_SPEECH_REQUESTS_SECONDS")?
            .or(file.retention.speech_requests_seconds)
            .unwrap_or(0);
        let retention_speaker_samples_seconds = env_parse("SAP_RETENTION_SPEAKER_SAMPLES_SECONDS")?
            .or(file.retention.speaker_samples_seconds)
            .unwrap_or(0);
        let shutdown_timeout_seconds = env_parse("SAP_SHUTDOWN_TIMEOUT_SECONDS")?
            .or(file.server.shutdown_timeout_seconds)
            .unwrap_or(25);
        if shutdown_timeout_seconds == 0 {
            return Err("shutdown timeout must be at least 1 second".into());
        }
        let log_filter = std::env::var("SAP_LOG_FILTER").ok().or(file.logging.filter);
        let log_format = std::env::var("SAP_LOG_FORMAT")
            .ok()
            .or(file.logging.format)
            .unwrap_or_else(|| "text".into());
        if !log_format.eq_ignore_ascii_case("text") && !log_format.eq_ignore_ascii_case("json") {
            return Err("SAP_LOG_FORMAT/logging.format must be 'text' or 'json'".into());
        }
        let worker_concurrency = env_parse("SAP_WORKER_CONCURRENCY")?
            .or(file.worker.concurrency)
            .unwrap_or(1);
        let recordings_concurrency = env_parse("SAP_RECORDINGS_CONCURRENCY")?
            .or(file.recordings.concurrency)
            .unwrap_or(worker_concurrency);
        if worker_concurrency == 0 || recordings_concurrency == 0 {
            return Err("worker/recordings concurrency must be at least 1".into());
        }
        let rolling_correction_concurrency = env_parse("SAP_ROLLING_CORRECTION_CONCURRENCY")?
            .or(env_parse("SAP_ROLLING_CORRECTION_MAX_CONCURRENCY")?)
            .or(file.worker.rolling_correction_concurrency)
            .unwrap_or(1);
        let correction_concurrency = env_parse("SAP_CORRECTION_CONCURRENCY")?
            .or(file.correction.concurrency)
            .unwrap_or(rolling_correction_concurrency);
        if rolling_correction_concurrency == 0 || correction_concurrency == 0 {
            return Err("rolling/correction concurrency must be at least 1".into());
        }
        let correction_max_pending = env_parse("SAP_CORRECTION_MAX_PENDING")?
            .or(file.correction.max_pending)
            .unwrap_or(64);
        let correction_max_age_ms = env_parse("SAP_CORRECTION_MAX_AGE_MS")?
            .or(file.correction.max_age_ms)
            .unwrap_or(30_000);
        let asr_url = env_nonempty("SAP_ASR_URL").or(file.worker.asr_url);
        let asr_primary_url = env_nonempty("SAP_ASR_PRIMARY_URL").or(file.worker.asr_primary_url);
        let asr_tertiary_url =
            env_nonempty("SAP_ASR_TERTIARY_URL").or(file.worker.asr_tertiary_url);
        let asr_primary_weight = env_parse("SAP_ASR_PRIMARY_WEIGHT")?
            .or(file.worker.asr_primary_weight)
            .unwrap_or(1.0);
        let asr_secondary_weight = env_parse("SAP_ASR_SECONDARY_WEIGHT")?
            .or(file.worker.asr_secondary_weight)
            .unwrap_or(0.8);
        let asr_tertiary_weight = env_parse("SAP_ASR_TERTIARY_WEIGHT")?
            .or(file.worker.asr_tertiary_weight)
            .unwrap_or(1.0);
        let asr_window_ms = env_parse("SAP_ASR_WINDOW_MS")?
            .or(file.worker.asr_window_ms)
            .unwrap_or(30_000);
        let qa_flag_threshold = env_parse("SAP_QA_FLAG_THRESHOLD")?
            .or(file.worker.qa_flag_threshold)
            .unwrap_or(0.7);
        if !qa_flag_threshold.is_finite() || !(0.0..=1.0).contains(&qa_flag_threshold) {
            return Err(
                "SAP_QA_FLAG_THRESHOLD/worker.qa_flag_threshold must be between 0 and 1".into(),
            );
        }
        let echo_defaults = sap_processing::EchoConfig::default();
        let echo = sap_processing::EchoConfig {
            max_delay_ms: env_parse("SAP_ECHO_MAX_DELAY_MS")?
                .or(file.worker.echo_max_delay_ms)
                .unwrap_or(echo_defaults.max_delay_ms),
            max_level_db: env_parse("SAP_ECHO_MAX_LEVEL_DB")?
                .or(file.worker.echo_max_level_db)
                .unwrap_or(echo_defaults.max_level_db),
            max_residual_ratio: env_parse("SAP_ECHO_MAX_RESIDUAL_RATIO")?
                .or(file.worker.echo_max_residual_ratio)
                .unwrap_or(echo_defaults.max_residual_ratio),
            min_envelope_correlation: env_parse("SAP_ECHO_MIN_ENVELOPE_CORRELATION")?
                .or(file.worker.echo_min_envelope_correlation)
                .unwrap_or(echo_defaults.min_envelope_correlation),
            min_text_similarity: env_parse("SAP_ECHO_MIN_TEXT_SIMILARITY")?
                .or(file.worker.echo_min_text_similarity)
                .unwrap_or(echo_defaults.min_text_similarity),
            text_window_ms: env_parse("SAP_ECHO_TEXT_WINDOW_MS")?
                .or(file.worker.echo_text_window_ms)
                .unwrap_or(echo_defaults.text_window_ms),
        };
        echo.validate()?;
        let confidence = build_confidence(file.worker.confidence, qa_flag_threshold)?;
        let speech_second_check = build_second_check(file.worker.second_check)?;
        let filter_invented_text = build_filter_invented_text(file.worker.filter_invented_text)?;
        let diarization_backend = env_nonempty("SAP_DIARIZATION_BACKEND")
            .or(file.diarization.backend)
            .unwrap_or_else(|| "http".into());
        let diarization = match diarization_backend.trim().to_ascii_lowercase().as_str() {
            "http" | "onnx" | "sherpa" => env_nonempty("SAP_DIARIZATION_URL")
                .or(file.diarization.url)
                .or(file.worker.diarization_url)
                .map(|url| DiarizationBackendConfig::Http { url }),
            "speakrs" => {
                let model_dir = env_nonempty("SAP_SPEAKRS_MODEL_DIR")
                    .map(PathBuf::from)
                    .or(file.diarization.model_dir)
                    .ok_or(
                        "SAP_SPEAKRS_MODEL_DIR or diarization.model_dir is required when diarization.backend = 'speakrs'",
                    )?;
                let execution_mode = env_nonempty("SAP_SPEAKRS_MODE")
                    .or(file.diarization.execution_mode)
                    .unwrap_or_else(|| "cpu".into());
                let max_chunk_seconds = env_parse::<u64>("SAP_DIARIZATION_MAX_CHUNK_SECONDS")?
                    .or(file.diarization.max_chunk_seconds)
                    .unwrap_or(1_800);
                let overlap_seconds = env_parse::<u64>("SAP_DIARIZATION_OVERLAP_SECONDS")?
                    .or(file.diarization.overlap_seconds)
                    .unwrap_or(10);
                let ahc_threshold = env_parse::<f32>("SAP_DIARIZATION_AHC_THRESHOLD")?
                    .or(file.diarization.ahc_threshold)
                    .unwrap_or(0.6);
                let cross_chunk_threshold =
                    env_parse::<f32>("SAP_DIARIZATION_CROSS_CHUNK_THRESHOLD")?
                        .or(file.diarization.cross_chunk_threshold)
                        .unwrap_or(0.6);
                Some(DiarizationBackendConfig::Speakrs {
                    model_dir,
                    execution_mode,
                    max_chunk_seconds,
                    overlap_seconds,
                    ahc_threshold,
                    cross_chunk_threshold,
                })
            }
            other => {
                return Err(format!(
                    "unknown SAP_DIARIZATION_BACKEND/diarization.backend: {other}"
                ));
            }
        };
        let compliance = build_compliance(file.compliance)?;
        let audit = build_audit(file.audit)?;
        let mut model_pipeline = build_model_pipeline(
            file.models,
            file.pipeline,
            config_dir.as_deref(),
            asr_window_ms,
            confidence.clone(),
            speech_second_check,
            asr_batch.clone(),
        )?;
        if let Some(model_pipeline) = &mut model_pipeline {
            model_pipeline.filter_invented_text = filter_invented_text;
            model_pipeline.gpu_worker = gpu_worker.clone();
            model_pipeline.worker_role = worker;
        }
        let cluster = build_cluster_config(file.cluster)?;
        let tenant_default_limits = build_tenant_default_limits(file.tenants.default_limits)?;
        let settings_locked = build_settings_locked(file.settings.locked);
        if let Some(entry) = settings_locked
            .iter()
            .find(|entry| !crate::settings::valid_lock_prefix(entry))
        {
            return Err(format!("settings.locked names unknown setting '{entry}'"));
        }
        let usage = build_usage_config(file.usage)?;
        let network = build_network_config(file.network)?;
        let costs = build_costs_config(file.costs, network.region.as_deref())?;
        let reporting = build_reporting_config(file.reporting)?;
        let email = build_email_config(file.email)?;
        let signup = build_signup_config(file.signup)?;
        if worker
            && model_pipeline.is_none()
            && asr_url.is_none()
            && asr_primary_url.is_none()
            && asr_tertiary_url.is_none()
        {
            return Err(
                "worker role requires a model pipeline or at least one of SAP_ASR_URL, SAP_ASR_PRIMARY_URL, or SAP_ASR_TERTIARY_URL"
                    .into(),
            );
        }
        let speaker_sources = crate::speaker_sources::build_registry(file.speaker_sources)?;
        let live_fallback_url = std::env::var("SAP_LIVE_FALLBACK_URL")
            .ok()
            .or_else(|| std::env::var("SAP_LIVE_MODEL_URL").ok())
            .filter(|value| !value.trim().is_empty())
            .or(file.live.fallback_url)
            .filter(|value| !value.trim().is_empty());
        let mut live_fast_languages = normalize_fast_languages(file.live.fast_languages);
        if let Ok(value) = std::env::var("SAP_LIVE_FAST_LANGUAGES") {
            live_fast_languages.extend(parse_live_fast_languages(&value)?);
        }
        let live_models = sap_processing::StreamingModelConfig {
            fallback_url: live_fallback_url,
            fast_languages: live_fast_languages.into_iter().collect(),
        };
        Ok(Self {
            database_url,
            bind,
            admin_bind,
            auth_mode,
            oidc,
            oauth_issuer,
            oauth_aws_sts_endpoint,
            oauth_client_metadata_enabled,
            oauth_max_clients_per_app,
            oauth_registrations_per_minute,
            oauth_unused_client_ttl_seconds,
            audio_stores: build_stores(file.audio, &network)?,
            speaker_sources,
            api,
            live,
            correction,
            recordings,
            worker,
            roles,
            live_max_sessions,
            recordings_concurrency,
            recordings_queues,
            correction_concurrency,
            correction_max_pending,
            correction_max_age_ms,
            asr_url,
            asr_primary_url,
            asr_tertiary_url,
            live_models,
            asr_primary_weight,
            asr_secondary_weight,
            asr_tertiary_weight,
            asr_window_ms,
            asr_batch,
            qa_flag_threshold,
            echo,
            confidence,
            speech_second_check,
            filter_invented_text,
            diarization,
            embedding_url,
            embedding_model,
            tts_primary_url,
            tts_fallback_url,
            tts_default_voice,
            llm_url,
            llm_model,
            llm_api_key,
            llm_system_prompt,
            wake_backend,
            wake_model_path,
            retention_seconds,
            retention_conversations_seconds,
            retention_speech_requests_seconds,
            retention_speaker_samples_seconds,
            shutdown_timeout: std::time::Duration::from_secs(shutdown_timeout_seconds),
            worker_id: std::env::var("SAP_WORKER_ID")
                .ok()
                .or(file.worker.id)
                .unwrap_or_else(|| format!("worker-{}", std::process::id())),
            worker_concurrency,
            rolling_correction_concurrency,
            worker_queues,
            log_filter,
            log_format,
            model_pipeline,
            compliance,
            audit,
            cluster,
            tenant_default_limits,
            settings_locked,
            usage,
            network,
            costs,
            reporting,
            email,
            signup,
            gpu_worker,
            health_bind,
        })
    }
}

fn build_admin_bind(
    env_value: Option<String>,
    file_value: Option<String>,
    bind: SocketAddr,
) -> Result<Option<SocketAddr>, String> {
    let admin_bind: Option<SocketAddr> = env_value
        .or(file_value)
        .filter(|value| !value.trim().is_empty())
        .map(|value| {
            value
                .parse()
                .map_err(|error| format!("invalid admin bind address: {error}"))
        })
        .transpose()?;
    if admin_bind == Some(bind) {
        return Err(
            "SAP_ADMIN_BIND/server.admin_bind must differ from the API bind address".into(),
        );
    }
    Ok(admin_bind)
}

fn build_tenant_default_limits(
    configured: BTreeMap<String, i64>,
) -> Result<BTreeMap<String, i64>, String> {
    let mut limits = configured;
    if let Ok(value) = std::env::var("SAP_TENANT_DEFAULT_LIMITS")
        && !value.trim().is_empty()
    {
        for entry in value.split(',') {
            let entry = entry.trim();
            let (dimension, limit) = entry
                .split_once('=')
                .ok_or_else(|| format!("invalid SAP_TENANT_DEFAULT_LIMITS entry {entry:?}"))?;
            let dimension = dimension.trim();
            let limit: i64 = limit.trim().parse().map_err(|_| {
                format!("invalid limit in SAP_TENANT_DEFAULT_LIMITS entry {entry:?}")
            })?;
            limits.insert(dimension.to_owned(), limit);
        }
    }
    for (dimension, limit) in &limits {
        if !crate::quotas::valid_dimension(dimension) {
            return Err(format!(
                "unknown tenant default limit dimension '{dimension}'"
            ));
        }
        if *limit < -1 {
            return Err(format!(
                "tenant default limit for '{dimension}' must be -1 or greater"
            ));
        }
    }
    Ok(limits)
}

fn build_settings_locked(configured: Vec<String>) -> Vec<String> {
    let mut locked = Vec::new();
    for entry in configured {
        let entry = entry.trim();
        if !entry.is_empty() && !locked.iter().any(|existing| existing == entry) {
            locked.push(entry.to_owned());
        }
    }
    locked
}

fn build_costs_config(
    mut costs: sap_domain::cost::PriceBook,
    network_region: Option<&str>,
) -> Result<sap_domain::cost::PriceBook, String> {
    if let Some(value) = env_parse::<bool>("SAP_COSTS_AWS_ENABLED")? {
        costs.aws.enabled = value;
    }
    if let Ok(provider) = std::env::var("SAP_COSTS_PROVIDER")
        && !provider.trim().is_empty()
    {
        costs.aws.provider = Some(provider.trim().to_owned());
    }
    if let Ok(region) = std::env::var("SAP_COSTS_AWS_REGION")
        && !region.trim().is_empty()
    {
        costs.aws.region = Some(region.trim().to_owned());
    }
    if let Ok(purchase) = std::env::var("SAP_COSTS_AWS_PURCHASE_TYPE")
        && !purchase.trim().is_empty()
    {
        costs.aws.purchase_type = sap_domain::cost::PurchaseType::parse(&purchase)
            .ok_or_else(|| format!("invalid SAP_COSTS_AWS_PURCHASE_TYPE value: {purchase}"))?;
    }
    if let Ok(discount) = std::env::var("SAP_COSTS_AWS_DISCOUNT_PERCENT")
        && !discount.trim().is_empty()
    {
        costs.aws.discount_percent = sap_domain::cost::parse_decimal(&discount)
            .map_err(|error| format!("invalid SAP_COSTS_AWS_DISCOUNT_PERCENT: {error}"))?;
    }
    if costs.aws.region.is_none() {
        costs.aws.region = network_region.map(str::to_owned);
    }
    costs
        .validate()
        .map_err(|error| format!("invalid costs configuration: {error}"))?;
    Ok(costs)
}

fn build_reporting_config(config: ReportingFileConfig) -> Result<ReportingConfig, String> {
    let dollars_enabled = parse_env_bool("SAP_REPORTING_DOLLARS_ENABLED")?
        .or(config.dollars_enabled)
        .unwrap_or(true);
    Ok(ReportingConfig { dollars_enabled })
}

fn build_signup_config(config: SignupFileConfig) -> Result<SignupConfig, String> {
    let defaults = SignupConfig::default();
    let mode_raw = env_nonempty("SAP_SIGNUP_MODE").or(config.mode);
    let mode = match mode_raw {
        Some(value) => {
            SignupMode::parse(value.trim().to_ascii_lowercase().as_str()).ok_or_else(|| {
                format!("signup mode must be invite, approval, open, or closed, got '{value}'")
            })?
        }
        None => defaults.mode,
    };
    let mut open_limits = defaults.open_limits.clone();
    open_limits.extend(config.open_limits);
    if let Ok(value) = std::env::var("SAP_SIGNUP_OPEN_LIMITS")
        && !value.trim().is_empty()
    {
        for entry in value.split(',') {
            let entry = entry.trim();
            let (dimension, limit) = entry
                .split_once('=')
                .ok_or_else(|| format!("invalid SAP_SIGNUP_OPEN_LIMITS entry {entry:?}"))?;
            let dimension = dimension.trim();
            let limit: i64 = limit
                .trim()
                .parse()
                .map_err(|_| format!("invalid limit in SAP_SIGNUP_OPEN_LIMITS entry {entry:?}"))?;
            open_limits.insert(dimension.to_owned(), limit);
        }
    }
    for (dimension, limit) in &open_limits {
        if !crate::quotas::valid_dimension(dimension) {
            return Err(format!("unknown signup open limit dimension '{dimension}'"));
        }
        if *limit < -1 {
            return Err(format!(
                "signup open limit for '{dimension}' must be -1 or greater"
            ));
        }
    }
    let open_spend_limit_usd = env_nonempty("SAP_SIGNUP_OPEN_SPEND_LIMIT_USD")
        .or(config.open_spend_limit_usd)
        .map(|value| -> Result<String, String> {
            let parsed = sap_domain::cost::parse_decimal(value.trim())
                .map_err(|error| format!("invalid signup open spend limit: {error}"))?;
            if parsed < rust_decimal::Decimal::ZERO {
                return Err("signup open spend limit must not be negative".into());
            }
            Ok(parsed.normalize().to_string())
        })
        .transpose()?;
    let open_cap = env_parse::<i64>("SAP_SIGNUP_OPEN_CAP")?
        .or(config.open_cap)
        .unwrap_or(defaults.open_cap);
    if open_cap < 0 {
        return Err("signup open cap must not be negative".into());
    }
    let rate_limit_per_hour = env_parse::<i64>("SAP_SIGNUP_RATE_LIMIT_PER_HOUR")?
        .or(config.rate_limit_per_hour)
        .unwrap_or(defaults.rate_limit_per_hour);
    let address_rate_limit_per_hour = env_parse::<i64>("SAP_SIGNUP_ADDRESS_RATE_LIMIT_PER_HOUR")?
        .or(config.address_rate_limit_per_hour)
        .unwrap_or(defaults.address_rate_limit_per_hour);
    let deployment_rate_limit_per_hour =
        env_parse::<i64>("SAP_SIGNUP_DEPLOYMENT_RATE_LIMIT_PER_HOUR")?
            .or(config.deployment_rate_limit_per_hour)
            .unwrap_or(defaults.deployment_rate_limit_per_hour);
    if rate_limit_per_hour < 1
        || address_rate_limit_per_hour < 1
        || deployment_rate_limit_per_hour < 1
    {
        return Err("signup rate limits must be at least 1".into());
    }
    let invite_ttl_seconds = env_parse::<u64>("SAP_SIGNUP_INVITE_TTL_SECONDS")?
        .or(config.invite_ttl_seconds)
        .unwrap_or(defaults.invite_ttl_seconds);
    if !(MIN_INVITE_TTL_SECONDS..=MAX_INVITE_TTL_SECONDS).contains(&invite_ttl_seconds) {
        return Err(format!(
            "signup invite_ttl_seconds must be between {MIN_INVITE_TTL_SECONDS} and {MAX_INVITE_TTL_SECONDS}"
        ));
    }
    let admin_webhook_url = env_nonempty("SAP_SIGNUP_ADMIN_WEBHOOK_URL")
        .or(config.admin_webhook_url)
        .map(|value| {
            crate::email::catalog::normalize_base_url(&value)
                .map_err(|error| error.replace("email URL", "signup.admin_webhook_url"))
        })
        .transpose()?;
    Ok(SignupConfig {
        mode,
        open_limits,
        open_spend_limit_usd,
        open_cap,
        rate_limit_per_hour,
        address_rate_limit_per_hour,
        deployment_rate_limit_per_hour,
        invite_ttl_seconds,
        admin_webhook_url,
    })
}

fn build_email_config(config: EmailFileConfig) -> Result<Option<EmailConfig>, String> {
    let backend_raw = env_nonempty("SAP_EMAIL_BACKEND").or(config.backend);
    let Some(backend_raw) = backend_raw else {
        let has_settings = config.from_address.is_some()
            || config.reply_to_address.is_some()
            || config.rate_limit_per_second.is_some()
            || config.retention_days.is_some()
            || config.ses.region.is_some()
            || config.ses.configuration_set.is_some()
            || config.ses.notification_topic_arn.is_some()
            || config.smtp.host.is_some()
            || config.smtp.port.is_some()
            || config.smtp.tls.is_some()
            || config.smtp.username.is_some()
            || config.smtp.password_env.is_some()
            || config.smtp.password_file.is_some()
            || config.smtp.password_command.is_some()
            || config.smtp.ca_file.is_some()
            || config.brand_name.is_some()
            || config.brand_logo_url.is_some()
            || config.brand_primary_color.is_some()
            || config.brand_background_color.is_some()
            || config.brand_text_color.is_some()
            || config.panel_url.is_some()
            || config.admin_url.is_some()
            || config.support_url.is_some()
            || config.verification_ttl_seconds.is_some()
            || config.verification_resend_seconds.is_some()
            || config.verification_resend_limit.is_some()
            || config.address_hourly_limit.is_some()
            || config.tenant_hourly_limit.is_some()
            || !config.admin_addresses.is_empty()
            || config.locale.is_some();
        if has_settings {
            return Err(
                "email.backend must be explicitly set to ses or smtp when email settings are present"
                    .into(),
            );
        }
        return Ok(None);
    };
    let backend_raw = backend_raw.trim().to_ascii_lowercase();
    if matches!(backend_raw.as_str(), "off" | "none" | "disabled") {
        return Ok(None);
    }
    let from_address = env_nonempty("SAP_EMAIL_FROM")
        .or(config.from_address)
        .ok_or("email.from_address or SAP_EMAIL_FROM is required when email is enabled")?;
    let from_address = sap_store::normalize_email_address(&from_address)
        .map_err(|error| format!("invalid email.from_address: {error}"))?;
    let reply_to_address = env_nonempty("SAP_EMAIL_REPLY_TO")
        .or(config.reply_to_address)
        .map(|value| {
            sap_store::normalize_email_address(&value)
                .map_err(|error| format!("invalid email.reply_to_address: {error}"))
        })
        .transpose()?;
    let rate_limit_per_second = env_parse("SAP_EMAIL_RATE_LIMIT_PER_SECOND")?
        .or(config.rate_limit_per_second)
        .unwrap_or(1);
    if rate_limit_per_second == 0 {
        return Err("email.rate_limit_per_second must be at least 1".into());
    }
    let retention_days = env_parse("SAP_EMAIL_RETENTION_DAYS")?
        .or(config.retention_days)
        .unwrap_or(30);
    let retention_seconds = retention_days
        .checked_mul(86_400)
        .ok_or("email.retention_days is too large")?;
    let backend = match backend_raw.as_str() {
        "ses" => {
            let region = env_nonempty("SAP_SES_REGION")
                .or_else(|| config.ses.region.clone())
                .or_else(|| env_nonempty("AWS_REGION"))
                .or_else(|| env_nonempty("AWS_DEFAULT_REGION"))
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
                .ok_or("email.ses.region, SAP_SES_REGION, or AWS_REGION is required for SES")?;
            let configuration_set = env_nonempty("SAP_SES_CONFIGURATION_SET")
                .or(config.ses.configuration_set)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty());
            let notification_topic_arn = env_nonempty("SAP_SES_NOTIFICATION_TOPIC_ARN")
                .or(config.ses.notification_topic_arn)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty());
            if let Some(topic) = &notification_topic_arn
                && !topic.starts_with("arn:")
            {
                return Err("email.ses.notification_topic_arn must be an SNS topic ARN".into());
            }
            EmailBackendConfig::Ses(SesConfig {
                region,
                configuration_set,
                notification_topic_arn,
            })
        }
        "smtp" => {
            let host = env_nonempty("SAP_SMTP_HOST")
                .or_else(|| config.smtp.host.clone())
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
                .ok_or("email.smtp.host or SAP_SMTP_HOST is required for SMTP")?;
            let tls_raw = env_nonempty("SAP_SMTP_TLS")
                .or_else(|| config.smtp.tls.clone())
                .unwrap_or_else(|| "starttls".into());
            let tls = match tls_raw.trim().to_ascii_lowercase().as_str() {
                "starttls" | "start_tls" => SmtpTlsMode::StartTls,
                "implicit" | "tls" | "wrapper" => SmtpTlsMode::Implicit,
                other => {
                    return Err(format!(
                        "email.smtp.tls/SAP_SMTP_TLS must be starttls or implicit, got '{other}'"
                    ));
                }
            };
            let port = env_parse("SAP_SMTP_PORT")?
                .or(config.smtp.port)
                .unwrap_or(match tls {
                    SmtpTlsMode::StartTls => 587,
                    SmtpTlsMode::Implicit => 465,
                });
            let username = env_nonempty("SAP_SMTP_USERNAME")
                .or_else(|| config.smtp.username.clone())
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty());
            let ca_file = env_nonempty("SAP_SMTP_CA_FILE")
                .map(PathBuf::from)
                .or_else(|| config.smtp.ca_file.clone())
                .filter(|path| !path.as_os_str().is_empty());
            let password = build_smtp_secret_source(config.smtp)?;
            if let Some(path) = &ca_file
                && !path.exists()
            {
                return Err(format!(
                    "email.smtp.ca_file/SAP_SMTP_CA_FILE {} does not exist",
                    path.display()
                ));
            }
            EmailBackendConfig::Smtp(SmtpConfig {
                host,
                port,
                tls,
                username,
                password,
                ca_file,
            })
        }
        other => {
            return Err(format!(
                "email.backend/SAP_EMAIL_BACKEND must be ses or smtp, got '{other}'"
            ));
        }
    };
    let optional_url = |field: &str, env_key: &str, value: Option<String>| {
        env_nonempty(env_key)
            .or(value)
            .map(|raw| normalize_base_url(&raw).map_err(|error| format!("{field}: {error}")))
            .transpose()
    };
    let branding = EmailBranding {
        name: env_nonempty("SAP_EMAIL_BRAND_NAME")
            .or(config.brand_name)
            .unwrap_or_else(|| "SAP".into())
            .trim()
            .to_owned(),
        logo_url: optional_url(
            "email.brand_logo_url",
            "SAP_EMAIL_BRAND_LOGO_URL",
            config.brand_logo_url,
        )?,
        primary_color: env_nonempty("SAP_EMAIL_BRAND_PRIMARY_COLOR")
            .or(config.brand_primary_color)
            .unwrap_or_else(|| "#0f766e".into())
            .trim()
            .to_owned(),
        background_color: env_nonempty("SAP_EMAIL_BRAND_BACKGROUND_COLOR")
            .or(config.brand_background_color)
            .unwrap_or_else(|| "#f8fafc".into())
            .trim()
            .to_owned(),
        text_color: env_nonempty("SAP_EMAIL_BRAND_TEXT_COLOR")
            .or(config.brand_text_color)
            .unwrap_or_else(|| "#111827".into())
            .trim()
            .to_owned(),
    };
    let panel_url = optional_url("email.panel_url", "SAP_EMAIL_PANEL_URL", config.panel_url)?;
    let admin_url = optional_url("email.admin_url", "SAP_EMAIL_ADMIN_URL", config.admin_url)?;
    let support_url = optional_url(
        "email.support_url",
        "SAP_EMAIL_SUPPORT_URL",
        config.support_url,
    )?;
    let verification_ttl_seconds = env_parse("SAP_EMAIL_VERIFICATION_TTL_SECONDS")?
        .or(config.verification_ttl_seconds)
        .unwrap_or(86_400);
    let verification_resend_seconds = env_parse("SAP_EMAIL_VERIFICATION_RESEND_SECONDS")?
        .or(config.verification_resend_seconds)
        .unwrap_or(300);
    let verification_resend_limit = env_parse::<u32>("SAP_EMAIL_VERIFICATION_RESEND_LIMIT")?
        .or(config.verification_resend_limit)
        .unwrap_or(3);
    let address_hourly_limit = env_parse::<u32>("SAP_EMAIL_ADDRESS_HOURLY_LIMIT")?
        .or(config.address_hourly_limit)
        .unwrap_or(5);
    let tenant_hourly_limit = env_parse::<u32>("SAP_EMAIL_TENANT_HOURLY_LIMIT")?
        .or(config.tenant_hourly_limit)
        .unwrap_or(100);
    let admin_addresses_raw = env_nonempty("SAP_EMAIL_ADMIN_ADDRESSES").map(|value| {
        value
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    });
    let admin_addresses = admin_addresses_raw.unwrap_or(config.admin_addresses);
    let mut normalized_admin_addresses = Vec::with_capacity(admin_addresses.len());
    for address in admin_addresses {
        let normalized = sap_store::normalize_email_address(&address)
            .map_err(|error| format!("invalid email.admin_addresses entry: {error}"))?;
        if !normalized_admin_addresses.contains(&normalized) {
            normalized_admin_addresses.push(normalized);
        }
    }
    let locale = env_nonempty("SAP_EMAIL_LOCALE")
        .or(config.locale)
        .unwrap_or_else(|| "en".into())
        .trim()
        .to_owned();
    let messages = EmailMessagesConfig {
        branding,
        panel_url,
        admin_url,
        support_url,
        verification_ttl_seconds,
        verification_resend_seconds,
        verification_resend_limit,
        address_hourly_limit,
        tenant_hourly_limit,
        admin_addresses: normalized_admin_addresses,
        locale,
    };
    messages
        .validate()
        .map_err(|error| format!("invalid email configuration: {error}"))?;
    Ok(Some(EmailConfig {
        backend,
        from_address,
        reply_to_address,
        rate_limit_per_second,
        retention_seconds,
        messages,
    }))
}

fn build_smtp_secret_source(config: SmtpFileConfig) -> Result<SecretSource, String> {
    let env_password = env_nonempty("SAP_SMTP_PASSWORD");
    let env_file = env_nonempty("SAP_SMTP_PASSWORD_FILE").map(PathBuf::from);
    let env_command = env_nonempty("SAP_SMTP_PASSWORD_COMMAND");
    let configured = [
        config.password_env.is_some()
            && !(config.password_env.as_deref() == Some("SAP_SMTP_PASSWORD")
                && env_password.is_some()),
        config.password_file.is_some(),
        config.password_command.is_some(),
    ]
    .into_iter()
    .filter(|present| *present)
    .count();
    let from_env = [
        env_password.is_some(),
        env_file.is_some(),
        env_command.is_some(),
    ]
    .into_iter()
    .filter(|present| *present)
    .count();
    if configured + from_env > 1 {
        return Err(
            "configure only one SMTP password secret source (env, file, or command)".into(),
        );
    }
    if env_password.is_some() {
        return Ok(SecretSource::Env("SAP_SMTP_PASSWORD".into()));
    }
    if let Some(path) = env_file {
        return Ok(SecretSource::File(path));
    }
    if let Some(command) = env_command {
        return Ok(SecretSource::Command(command));
    }
    if let Some(name) = config.password_env {
        return Ok(SecretSource::Env(name));
    }
    if let Some(path) = config.password_file {
        return Ok(SecretSource::File(path));
    }
    if let Some(command) = config.password_command {
        return Ok(SecretSource::Command(command));
    }
    Ok(SecretSource::Env("SAP_SMTP_PASSWORD".into()))
}

fn build_usage_config(config: UsageFileConfig) -> Result<UsageConfig, String> {
    Ok(UsageConfig {
        detail_retention_seconds: env_parse("SAP_USAGE_DETAIL_RETENTION_SECONDS")?
            .or(config.detail_retention_seconds)
            .unwrap_or(0),
        rollup_retention_seconds: env_parse("SAP_USAGE_ROLLUP_RETENTION_SECONDS")?
            .or(config.rollup_retention_seconds)
            .unwrap_or(0),
    })
}

fn build_audit(config: AuditFileConfig) -> Result<AuditConfig, String> {
    let retention_seconds = env_parse("SAP_AUDIT_RETENTION_SECONDS")?
        .or(config.retention_seconds)
        .unwrap_or(DEFAULT_AUDIT_RETENTION_SECONDS);
    let mut names = std::collections::HashSet::new();
    for sink in &config.sinks {
        let name = sink.name();
        if name.trim().is_empty() {
            return Err("audit sink name must not be empty".into());
        }
        if !names.insert(name.to_owned()) {
            return Err(format!("duplicate audit sink name '{name}'"));
        }
        match sink {
            AuditSinkConfig::Webhook { url, .. } => {
                if !url.starts_with("https://") {
                    return Err(format!("audit webhook sink '{name}' must use https://"));
                }
            }
            AuditSinkConfig::CloudtrailLake {
                endpoint,
                region,
                channel_arn,
                external_id,
                ..
            } => {
                let endpoint = url::Url::parse(endpoint).map_err(|error| {
                    format!("audit cloudtrail_lake sink '{name}' has invalid endpoint: {error}")
                })?;
                if endpoint.scheme() != "https" {
                    return Err(format!(
                        "audit cloudtrail_lake sink '{name}' endpoint must use https://"
                    ));
                }
                if region.trim().is_empty() {
                    return Err(format!(
                        "audit cloudtrail_lake sink '{name}' requires a non-empty region"
                    ));
                }
                if !channel_arn.starts_with("arn:")
                    || !channel_arn.contains(":cloudtrail:")
                    || !channel_arn.contains(":channel/")
                {
                    return Err(format!(
                        "audit cloudtrail_lake sink '{name}' channel_arn must be a CloudTrail channel ARN"
                    ));
                }
                if external_id.trim().is_empty() {
                    return Err(format!(
                        "audit cloudtrail_lake sink '{name}' requires a non-empty external_id"
                    ));
                }
            }
        }
    }
    Ok(AuditConfig {
        retention_seconds,
        sinks: config.sinks,
    })
}

fn build_cluster_config(file: ClusterFileConfig) -> Result<Option<ClusterConfig>, String> {
    let has_file_settings = file.topic.is_some()
        || file.seeds.as_ref().is_some_and(|seeds| !seeds.is_empty())
        || file
            .discovery_dns
            .as_ref()
            .is_some_and(|names| !names.is_empty())
        || file
            .allowed_peers
            .as_ref()
            .is_some_and(|peers| !peers.is_empty())
        || file.secret.is_some()
        || file.key.is_some()
        || file.relay.is_some()
        || file.bind.is_some()
        || file.heartbeat_ms.is_some()
        || file.discovery_interval_ms.is_some()
        || file.peer_timeout_ms.is_some()
        || file.zone.is_some()
        || !file.model_copies.is_empty();
    let enabled = parse_env_bool("SAP_CLUSTER_ENABLED")?
        .or(file.enabled)
        .unwrap_or(has_file_settings);
    if !enabled {
        return Ok(None);
    }
    let topic = std::env::var("SAP_CLUSTER_TOPIC")
        .ok()
        .or(file.topic)
        .unwrap_or_else(|| "sap".into());
    let topic = topic.trim().to_owned();
    if topic.is_empty() || topic.len() > 128 {
        return Err("cluster topic must be 1..=128 characters".into());
    }
    let seeds = std::env::var("SAP_CLUSTER_SEEDS")
        .ok()
        .map(|value| split_csv(&value))
        .or(file.seeds)
        .unwrap_or_default();
    let discovery_dns = std::env::var("SAP_CLUSTER_DISCOVERY_DNS")
        .ok()
        .map(|value| split_csv(&value))
        .or(file.discovery_dns)
        .unwrap_or_default();
    let allowed_peers = std::env::var("SAP_CLUSTER_ALLOWED_PEERS")
        .ok()
        .map(|value| split_csv(&value))
        .or(file.allowed_peers)
        .unwrap_or_default();
    let secret = std::env::var("SAP_CLUSTER_SECRET")
        .ok()
        .or(file.secret)
        .filter(|value| !value.is_empty());
    if allowed_peers.is_empty() && secret.is_none() {
        return Err(
            "cluster requires cluster.allowed_peers / SAP_CLUSTER_ALLOWED_PEERS or cluster.secret / SAP_CLUSTER_SECRET so unknown peers are rejected"
                .into(),
        );
    }
    for peer in &allowed_peers {
        let node = sap_cluster::NodeId::new(peer.trim())
            .map_err(|error| format!("invalid cluster.allowed_peers entry '{peer}': {error}"))?;
        node.to_endpoint_id()
            .map_err(|error| format!("invalid cluster.allowed_peers entry '{peer}': {error}"))?;
    }
    for seed in &seeds {
        sap_cluster::PeerSeed::parse_static(seed)
            .map_err(|error| format!("invalid cluster seed: {error}"))?;
    }
    if discovery_dns.iter().any(|name| name.trim().is_empty()) {
        return Err("cluster.discovery_dns entries must not be empty".into());
    }
    let key = std::env::var("SAP_CLUSTER_KEY")
        .ok()
        .or(file.key)
        .filter(|value| !value.is_empty());
    if let Some(key) = &key {
        sap_cluster::node_identity(Some(key))
            .map_err(|error| format!("invalid cluster key: {error}"))?;
    }
    let relay = std::env::var("SAP_CLUSTER_RELAY")
        .ok()
        .or(file.relay)
        .unwrap_or_else(|| "default".into());
    let relay_disabled = match relay.trim().to_ascii_lowercase().as_str() {
        "default" => false,
        "disabled" | "off" => true,
        other => {
            return Err(format!(
                "cluster.relay/SAP_CLUSTER_RELAY must be 'default' or 'disabled', got '{other}'"
            ));
        }
    };
    let bind_value = std::env::var("SAP_CLUSTER_BIND").ok().or(file.bind);
    let bind = bind_value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::parse::<SocketAddr>)
        .transpose()
        .map_err(|error| format!("invalid cluster.bind/SAP_CLUSTER_BIND: {error}"))?;
    let heartbeat_ms = env_parse("SAP_CLUSTER_HEARTBEAT_MS")?
        .or(file.heartbeat_ms)
        .unwrap_or(2_000);
    let discovery_interval_ms = env_parse("SAP_CLUSTER_DISCOVERY_INTERVAL_MS")?
        .or(file.discovery_interval_ms)
        .unwrap_or(30_000);
    let peer_timeout_ms = env_parse("SAP_CLUSTER_PEER_TIMEOUT_MS")?
        .or(file.peer_timeout_ms)
        .unwrap_or(10_000);
    if heartbeat_ms == 0 || discovery_interval_ms == 0 || peer_timeout_ms == 0 {
        return Err(
            "cluster heartbeat, discovery interval, and peer timeout must be positive".into(),
        );
    }
    if peer_timeout_ms < heartbeat_ms {
        return Err("cluster.peer_timeout_ms must be at least cluster.heartbeat_ms".into());
    }
    let zone = std::env::var("SAP_CLUSTER_ZONE")
        .ok()
        .or(file.zone)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let mut model_copies = BTreeMap::new();
    for (name, copies) in file.model_copies {
        let name = name.trim().to_owned();
        if name.is_empty() {
            return Err("cluster.model_copies keys must not be empty".into());
        }
        let min = copies.min.unwrap_or(1);
        if min == 0 {
            return Err(format!(
                "cluster.model_copies.{name}.min must be at least 1"
            ));
        }
        let max = match copies.max {
            Some(ReplicaCount::Fixed(0)) => None,
            Some(max) => Some(max),
            None => Some(ReplicaCount::Fixed(min)),
        }
        .ok_or_else(|| format!("cluster.model_copies.{name}.max must be at least 1"))?;
        if let ReplicaCount::Fixed(max) = max
            && max < min
        {
            return Err(format!(
                "cluster.model_copies.{name}.max must be at least min ({min})"
            ));
        }
        model_copies.insert(name, ModelPolicy::new(min, max));
    }
    Ok(Some(ClusterConfig {
        topic,
        seeds,
        discovery_dns,
        allowed_peers,
        secret,
        key,
        relay_disabled,
        bind,
        heartbeat_ms,
        discovery_interval_ms,
        peer_timeout_ms,
        zone,
        model_copies,
    }))
}

fn split_queue_list(value: &str) -> Vec<String> {
    value.split(',').map(str::trim).map(str::to_owned).collect()
}

fn resolve_recordings_queues(
    explicit: Option<Vec<String>>,
    legacy: Option<Vec<String>>,
) -> Vec<String> {
    if let Some(queues) = explicit {
        return queues;
    }
    let Some(mut queues) = legacy else {
        return vec![
            sap_domain::QUEUE_RECORDINGS.to_owned(),
            sap_domain::QUEUE_LIVE_FINAL.to_owned(),
            "default".to_owned(),
        ];
    };
    for standard in [sap_domain::QUEUE_RECORDINGS, sap_domain::QUEUE_LIVE_FINAL] {
        if !queues.iter().any(|queue| queue == standard) {
            queues.push(standard.to_owned());
        }
    }
    queues
}

fn validate_queues(queues: &[String]) -> Result<(), String> {
    if queues.is_empty() {
        return Err("recordings queues must not be empty".into());
    }
    for queue in queues {
        if queue.is_empty()
            || queue.len() > 64
            || !queue
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        {
            return Err(format!(
                "invalid queue name {queue:?}: must be 1-64 characters from letters, digits, '.', '_', or '-'"
            ));
        }
    }
    Ok(())
}

fn split_csv(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

fn normalize_fast_languages(
    entries: impl IntoIterator<Item = (String, String)>,
) -> HashMap<String, String> {
    let mut normalized = HashMap::new();
    for (language, url) in entries {
        let language = sap_processing::streaming::normalize_language_code(&language);
        if !language.is_empty() && !url.trim().is_empty() {
            normalized.insert(language, url.trim().to_owned());
        }
    }
    normalized
}

fn parse_live_fast_languages(value: &str) -> Result<HashMap<String, String>, String> {
    let mut parsed = HashMap::new();
    for entry in value
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
    {
        let Some((language, url)) = entry.split_once('=') else {
            return Err(format!(
                "invalid SAP_LIVE_FAST_LANGUAGES entry {entry:?}; expected language=url"
            ));
        };
        let language = sap_processing::streaming::normalize_language_code(language);
        let url = url.trim();
        if language.is_empty() || url.is_empty() {
            return Err(format!(
                "invalid SAP_LIVE_FAST_LANGUAGES entry {entry:?}; expected language=url"
            ));
        }
        parsed.insert(language, url.to_owned());
    }
    Ok(parsed)
}

fn build_compliance(config: ComplianceConfig) -> Result<DeploymentCompliance, String> {
    let loosest_raw = std::env::var("SAP_COMPLIANCE_LOOSEST_LEVEL")
        .ok()
        .or(config.loosest_level);
    let loosest_level = match loosest_raw {
        Some(value) => ComplianceLevel::parse(&value).map_err(|error| error.to_string())?,
        None => ComplianceLevel::Open,
    };
    let default_raw = std::env::var("SAP_COMPLIANCE_DEFAULT_LEVEL")
        .ok()
        .or(config.default_level);
    let default_level = match default_raw {
        Some(value) => ComplianceLevel::parse(&value).map_err(|error| error.to_string())?,
        None => loosest_level,
    };
    if default_level > loosest_level {
        return Err(format!(
            "compliance default level '{default_level}' is looser than the loosest allowed level '{loosest_level}'"
        ));
    }
    let require_override_reason = match parse_env_bool("SAP_COMPLIANCE_REQUIRE_OVERRIDE_REASON")? {
        Some(value) => value,
        None => config.require_override_reason.unwrap_or(false),
    };
    Ok(DeploymentCompliance {
        default_level,
        loosest_level,
        require_override_reason,
    })
}

fn env_nonempty(name: &str) -> Option<String> {
    nonempty(std::env::var(name).ok())
}

fn nonempty(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.is_empty())
}

fn build_gpu_worker(config: GpuWorkerFileConfig) -> Result<GpuWorkerConfig, String> {
    let defaults = GpuWorkerConfig::default();
    let backend = env_nonempty("SAP_GPU_BACKEND")
        .or(config.backend)
        .unwrap_or(defaults.backend);
    let backend = backend.trim().to_ascii_lowercase();
    match backend.as_str() {
        "auto" | "cpu" | "cuda" | "vulkan" | "metal" | "rocm" | "cpu_accel" | "cpu-accel" => {}
        other => {
            return Err(format!(
                "unknown SAP_GPU_BACKEND/gpu_worker.backend '{other}'; expected auto, cpu, cuda, vulkan, metal, or rocm"
            ));
        }
    }
    let device = env_nonempty("SAP_GPU_DEVICE").or(config.device);
    let isolation_value = env_nonempty("SAP_GPU_ISOLATION")
        .or(config.isolation)
        .unwrap_or_else(|| "shared".into());
    let isolation = isolation_value
        .parse::<sap_gpu_worker::IsolationMode>()
        .map_err(|error| format!("invalid SAP_GPU_ISOLATION/gpu_worker.isolation: {error}"))?;
    let load_timeout_seconds = env_parse("SAP_GPU_LOAD_TIMEOUT_SECONDS")?
        .or(config.load_timeout_seconds)
        .unwrap_or(defaults.load_timeout_seconds);
    if load_timeout_seconds == 0 {
        return Err("gpu_worker.load_timeout_seconds must be at least 1".into());
    }
    let transcribe_timeout_seconds = env_parse("SAP_GPU_TRANSCRIBE_TIMEOUT_SECONDS")?
        .or(config.transcribe_timeout_seconds)
        .unwrap_or(defaults.transcribe_timeout_seconds);
    if transcribe_timeout_seconds == 0 {
        return Err("gpu_worker.transcribe_timeout_seconds must be at least 1".into());
    }
    let max_consecutive_crashes = env_parse("SAP_GPU_MAX_CONSECUTIVE_CRASHES")?
        .or(config.max_consecutive_crashes)
        .unwrap_or(defaults.max_consecutive_crashes);
    if max_consecutive_crashes == 0 {
        return Err("gpu_worker.max_consecutive_crashes must be at least 1".into());
    }
    let max_clip_crashes = env_parse("SAP_GPU_MAX_CLIP_CRASHES")?
        .or(config.max_clip_crashes)
        .unwrap_or(defaults.max_clip_crashes);
    if max_clip_crashes < 2 {
        return Err("gpu_worker.max_clip_crashes must be at least 2".into());
    }
    let restart_backoff_ms = env_parse("SAP_GPU_RESTART_BACKOFF_MS")?
        .or(config.restart_backoff_ms)
        .unwrap_or(defaults.restart_backoff_ms);
    let gpu_memory_mb = env_parse("SAP_GPU_MEMORY_MB")?.or(config.gpu_memory_mb);
    if gpu_memory_mb == Some(0) {
        return Err("gpu_worker.gpu_memory_mb must be greater than zero".into());
    }
    Ok(GpuWorkerConfig {
        backend,
        device,
        isolation,
        load_timeout_seconds,
        transcribe_timeout_seconds,
        max_consecutive_crashes,
        max_clip_crashes,
        restart_backoff_ms,
        gpu_memory_mb,
    })
}

fn build_asr_batch(config: &WorkerConfig) -> Result<sap_processing::BatchConfig, String> {
    let defaults = sap_processing::BatchConfig::default();
    let batch_size = env_parse("SAP_ASR_BATCH_SIZE")?
        .or(config.asr_batch_size)
        .unwrap_or(defaults.batch_size);
    if !(1..=64).contains(&batch_size) {
        return Err("worker.asr_batch_size/SAP_ASR_BATCH_SIZE must be between 1 and 64".into());
    }
    let batch_wait_ms = env_parse("SAP_ASR_BATCH_WAIT_MS")?
        .or(config.asr_batch_wait_ms)
        .unwrap_or(defaults.batch_wait_ms);
    if batch_wait_ms > 10_000 {
        return Err("worker.asr_batch_wait_ms/SAP_ASR_BATCH_WAIT_MS must be at most 10000".into());
    }
    let max_parallel_segments = env_parse("SAP_ASR_MAX_PARALLEL_SEGMENTS")?
        .or(config.asr_max_parallel_segments)
        .unwrap_or(defaults.max_parallel_segments);
    if !(1..=256).contains(&max_parallel_segments) {
        return Err(
            "worker.asr_max_parallel_segments/SAP_ASR_MAX_PARALLEL_SEGMENTS must be between 1 and 256"
                .into(),
        );
    }
    Ok(sap_processing::BatchConfig {
        batch_size,
        batch_wait_ms,
        max_parallel_segments,
        ..defaults
    })
}

fn build_model_pipeline(
    models: ModelsConfig,
    pipeline: Option<PipelineSpec>,
    config_dir: Option<&Path>,
    window_ms: u64,
    confidence: ConfidenceConfig,
    speech_second_check: LoudnessConfig,
    asr_batch: sap_processing::BatchConfig,
) -> Result<Option<ModelPipelineConfig>, String> {
    let Some(spec) = pipeline else {
        if models.manifest_dir.is_some() || models.manifests.is_some() {
            return Err(
                "model manifests are configured but [pipeline] is missing; add a pipeline section or remove [models]"
                    .into(),
            );
        }
        return Ok(None);
    };
    let mut paths = Vec::new();
    if let Some(manifests) = models.manifests {
        for manifest in manifests {
            paths.push(resolve_config_path(config_dir, manifest));
        }
    }
    if let Some(directory) = models.manifest_dir {
        let directory = resolve_config_path(config_dir, directory);
        let entries = std::fs::read_dir(&directory).map_err(|error| {
            format!(
                "read model manifest directory {}: {error}",
                directory.display()
            )
        })?;
        for entry in entries {
            let entry = entry.map_err(|error| {
                format!(
                    "read model manifest directory {}: {error}",
                    directory.display()
                )
            })?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "toml") {
                paths.push(path);
            }
        }
        paths.sort();
    }
    if paths.is_empty() {
        return Err(
            "model pipeline is configured but no model manifests were provided; set models.manifests or models.manifest_dir"
                .into(),
        );
    }
    let compliance = CompliancePolicy {
        commercial_use: match parse_env_bool("SAP_COMMERCIAL_USE")? {
            Some(value) => value,
            None => models.commercial_use.unwrap_or(true),
        },
    };
    let s3 = models
        .s3
        .ok_or("models.s3 is required to fetch model weights when [pipeline] is configured")?;
    let registry =
        ModelRegistry::load_paths(&paths, compliance).map_err(|error| error.to_string())?;
    let backends = crate::backends::registry();
    let pipeline = ValidatedPipeline::from_spec(&spec, &registry, &backends)
        .map_err(|error| error.to_string())?;
    let cache_dir = match std::env::var_os("SAP_WEIGHT_CACHE_DIR") {
        Some(value) => PathBuf::from(value),
        None => models
            .cache_dir
            .map(|directory| resolve_config_path(config_dir, directory))
            .unwrap_or_else(|| std::env::temp_dir().join("sap-models")),
    };
    Ok(Some(ModelPipelineConfig {
        manifests: paths,
        cache_dir,
        compliance,
        spec,
        pipeline,
        s3,
        window_ms,
        confidence,
        speech_second_check,
        filter_invented_text: true,
        asr_batch,
        gpu_worker: GpuWorkerConfig::default(),
        worker_role: false,
    }))
}

fn resolve_config_path(config_dir: Option<&Path>, path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else if let Some(directory) = config_dir {
        directory.join(path)
    } else {
        path
    }
}

fn parse_env_bool(name: &str) -> Result<Option<bool>, String> {
    let Ok(value) = std::env::var(name) else {
        return Ok(None);
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" => Ok(Some(true)),
        "0" | "false" | "no" => Ok(Some(false)),
        _ => Err(format!("invalid {name} value: {value}")),
    }
}

fn env_parse<T: std::str::FromStr>(name: &str) -> Result<Option<T>, String> {
    std::env::var(name)
        .ok()
        .map(|value| {
            value
                .parse()
                .map_err(|_| format!("invalid {name} value: {value}"))
        })
        .transpose()
}

fn load_file() -> Result<(FileConfig, Option<PathBuf>), String> {
    let path = std::env::var("SAP_CONFIG")
        .ok()
        .map(PathBuf::from)
        .filter(|path| path.exists());
    let Some(path) = path else {
        return Ok((FileConfig::default(), None));
    };
    load_config_file(&path)
}

fn load_config_file(path: &Path) -> Result<(FileConfig, Option<PathBuf>), String> {
    let directory = path
        .parent()
        .filter(|directory| !directory.as_os_str().is_empty())
        .map(Path::to_path_buf);
    load_toml(path).map(|config| (config, directory))
}

fn load_toml(path: &Path) -> Result<FileConfig, String> {
    let contents =
        std::fs::read_to_string(path).map_err(|error| format!("read config: {error}"))?;
    toml::from_str(&contents).map_err(|error| format!("parse config: {error}"))
}

fn build_network_config(config: NetworkFileConfig) -> Result<NetworkClassifier, String> {
    let region = std::env::var("SAP_NETWORK_REGION")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or(config.region);
    let mut same_region_hosts = config.same_region_hosts;
    if let Ok(value) = std::env::var("SAP_NETWORK_SAME_REGION_HOSTS")
        && !value.trim().is_empty()
    {
        same_region_hosts.extend(
            value
                .split(',')
                .map(str::trim)
                .filter(|host| !host.is_empty())
                .map(str::to_owned),
        );
    }
    let mut classifier = NetworkClassifier::new(region, same_region_hosts);
    if let Some(class) = config.client_class {
        classifier.set_client_class_from_str(&class)?;
    }
    if let Ok(class) = std::env::var("SAP_CLIENT_NETWORK_CLASS")
        && !class.trim().is_empty()
    {
        classifier.set_client_class_from_str(&class)?;
    }
    Ok(classifier)
}

fn build_stores(
    audio: AudioConfig,
    classifier: &NetworkClassifier,
) -> Result<AudioStoreRegistry, String> {
    let mut stores: HashMap<String, Arc<dyn AudioStore>> = HashMap::new();
    let mut metadata: HashMap<String, AudioDestinationInfo> = HashMap::new();
    let mut destinations = audio.destinations;
    if destinations.is_empty() {
        let root = std::env::var("SAP_AUDIO_DIR")
            .unwrap_or_else(|_| "./data/audio".into())
            .into();
        destinations.insert(
            "local".into(),
            DestinationConfig::Local {
                root,
                lifecycle_days: None,
            },
        );
    }
    for (name, destination) in destinations {
        let (store, info): (Arc<dyn AudioStore>, AudioDestinationInfo) = match destination {
            DestinationConfig::Local {
                root,
                lifecycle_days,
            } => (
                Arc::new(LocalAudioStore::new(root)),
                AudioDestinationInfo {
                    remote: false,
                    network_class: NetworkClass::SameRegion,
                    lifecycle_seconds: lifecycle_days.map(|days| days.saturating_mul(86_400)),
                },
            ),
            DestinationConfig::S3 {
                endpoint,
                bucket,
                region,
                access_key_id,
                secret_access_key,
                session_token,
                lifecycle_days,
            } => {
                let credentials = match (access_key_id, secret_access_key) {
                    (Some(access_key_id), Some(secret_access_key)) => {
                        let mut credentials =
                            sap_audio_store::S3Credentials::new(access_key_id, secret_access_key);
                        if let Some(token) = session_token {
                            credentials = credentials.with_session_token(token);
                        }
                        Some(credentials)
                    }
                    (None, None) => {
                        if session_token.is_some() {
                            return Err(format!(
                                "destination '{name}': session_token requires access_key_id and secret_access_key"
                            ));
                        }
                        None
                    }
                    _ => {
                        return Err(format!(
                            "destination '{name}': access_key_id and secret_access_key must be provided together"
                        ));
                    }
                };
                let network_class = classifier.classify_url(&endpoint);
                (
                    Arc::new(
                        sap_audio_store::S3AudioStore::new_with_optional_credentials(
                            endpoint,
                            bucket,
                            region,
                            credentials,
                        )
                        .map_err(|error| format!("destination '{name}': {error}"))?,
                    ),
                    AudioDestinationInfo {
                        remote: true,
                        network_class,
                        lifecycle_seconds: lifecycle_days.map(|days| days.saturating_mul(86_400)),
                    },
                )
            }
        };
        stores.insert(name.clone(), store);
        metadata.insert(name, info);
    }
    let default = std::env::var("SAP_DEFAULT_DESTINATION")
        .ok()
        .or(audio.default_destination)
        .unwrap_or_else(|| {
            if stores.contains_key("local") {
                "local".into()
            } else {
                stores.keys().next().cloned().unwrap_or_default()
            }
        });
    Ok(AudioStoreRegistry::new(default, stores)
        .map_err(|error| error.to_string())?
        .with_metadata(metadata, classifier.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_diarization_backend_and_embedding_model() {
        let config: FileConfig = toml::from_str(
            r#"
            [diarization]
            backend = "speakrs"
            model_dir = "/models/speakrs"
            execution_mode = "cuda"
            max_chunk_seconds = 1200
            overlap_seconds = 5
            ahc_threshold = 0.55
            cross_chunk_threshold = 0.65

            [embedding]
            model = "speakrs-test-model"
            "#,
        )
        .unwrap();
        assert_eq!(config.diarization.backend.as_deref(), Some("speakrs"));
        assert_eq!(
            config.diarization.model_dir.as_deref(),
            Some(std::path::Path::new("/models/speakrs"))
        );
        assert_eq!(config.diarization.execution_mode.as_deref(), Some("cuda"));
        assert_eq!(config.diarization.max_chunk_seconds, Some(1200));
        assert_eq!(config.diarization.overlap_seconds, Some(5));
        assert_eq!(
            config.embedding.model.as_deref(),
            Some("speakrs-test-model")
        );
    }

    #[test]
    fn cluster_is_disabled_without_configuration() {
        assert!(
            build_cluster_config(ClusterFileConfig::default())
                .unwrap()
                .is_none()
        );
        let explicitly_disabled = ClusterFileConfig {
            enabled: Some(false),
            secret: Some("unused".into()),
            ..ClusterFileConfig::default()
        };
        assert!(build_cluster_config(explicitly_disabled).unwrap().is_none());
    }

    #[test]
    fn parses_and_validates_cluster_configuration() {
        let cluster = build_cluster_config(ClusterFileConfig {
            enabled: Some(true),
            topic: Some("speech".into()),
            seeds: Some(vec![]),
            discovery_dns: Some(vec!["_sap._tcp.example.test".into()]),
            allowed_peers: Some(vec![]),
            secret: Some("cluster-secret".into()),
            relay: Some("disabled".into()),
            heartbeat_ms: Some(500),
            peer_timeout_ms: Some(2_000),
            ..ClusterFileConfig::default()
        })
        .unwrap()
        .unwrap();
        assert_eq!(cluster.topic, "speech");
        assert!(cluster.relay_disabled);
        assert_eq!(cluster.heartbeat_ms, 500);
        assert_eq!(cluster.discovery_dns, vec!["_sap._tcp.example.test"]);

        let missing_admission = build_cluster_config(ClusterFileConfig {
            enabled: Some(true),
            ..ClusterFileConfig::default()
        })
        .unwrap_err();
        assert!(missing_admission.contains("unknown peers are rejected"));

        let bad_seed = build_cluster_config(ClusterFileConfig {
            enabled: Some(true),
            secret: Some("secret".into()),
            seeds: Some(vec!["not a peer".into()]),
            ..ClusterFileConfig::default()
        })
        .unwrap_err();
        assert!(bad_seed.contains("invalid cluster seed"));

        let bad_timeout = build_cluster_config(ClusterFileConfig {
            enabled: Some(true),
            secret: Some("secret".into()),
            heartbeat_ms: Some(2_000),
            peer_timeout_ms: Some(1_000),
            ..ClusterFileConfig::default()
        })
        .unwrap_err();
        assert!(bad_timeout.contains("peer_timeout_ms"));

        let bad_allowlist = build_cluster_config(ClusterFileConfig {
            allowed_peers: Some(vec!["not-a-real-key".into()]),
            ..ClusterFileConfig::default()
        })
        .unwrap_err();
        assert!(bad_allowlist.contains("allowed_peers"), "{bad_allowlist}");

        let relay_only = build_cluster_config(ClusterFileConfig {
            relay: Some("disabled".into()),
            ..ClusterFileConfig::default()
        });
        // Relay-only still enables clustering and then fails admission validation.
        assert!(
            relay_only
                .unwrap_err()
                .contains("unknown peers are rejected")
        );
        let timing_only = build_cluster_config(ClusterFileConfig {
            heartbeat_ms: Some(500),
            secret: Some("secret".into()),
            ..ClusterFileConfig::default()
        })
        .unwrap()
        .unwrap();
        assert_eq!(timing_only.heartbeat_ms, 500);
    }

    #[test]
    fn parses_cluster_zone_and_model_copy_policies() {
        let file = toml::from_str::<ClusterFileConfig>(
            r#"
            enabled = true
            secret = "cluster-secret"
            zone = " zone-a "
            [model_copies."asr@1"]
            min = 2
            max = 2
            [model_copies.live]
            max = "every_capable_node"
            "#,
        )
        .unwrap();
        let cluster = build_cluster_config(file).unwrap().unwrap();
        assert_eq!(cluster.zone.as_deref(), Some("zone-a"));
        assert_eq!(
            cluster.model_copies.get("asr@1"),
            Some(&ModelPolicy::fixed(2))
        );
        assert_eq!(
            cluster.model_copies.get("live"),
            Some(&ModelPolicy::all_capable())
        );

        let bad_min = build_cluster_config(ClusterFileConfig {
            enabled: Some(true),
            secret: Some("secret".into()),
            model_copies: BTreeMap::from([(
                "asr".into(),
                ModelCopiesFileConfig {
                    min: Some(0),
                    max: None,
                },
            )]),
            ..ClusterFileConfig::default()
        })
        .unwrap_err();
        assert!(bad_min.contains("min"));

        let bad_max = build_cluster_config(ClusterFileConfig {
            enabled: Some(true),
            secret: Some("secret".into()),
            model_copies: BTreeMap::from([(
                "asr".into(),
                ModelCopiesFileConfig {
                    min: Some(2),
                    max: Some(ReplicaCount::Fixed(1)),
                },
            )]),
            ..ClusterFileConfig::default()
        })
        .unwrap_err();
        assert!(bad_max.contains("max"));

        let bad_name = build_cluster_config(ClusterFileConfig {
            enabled: Some(true),
            secret: Some("secret".into()),
            model_copies: BTreeMap::from([(
                "asr".into(),
                ModelCopiesFileConfig {
                    min: None,
                    max: Some(ReplicaCount::Fixed(0)),
                },
            )]),
            ..ClusterFileConfig::default()
        })
        .unwrap_err();
        assert!(bad_name.contains("max"));
    }

    #[test]
    fn parses_separate_admin_bind_and_rejects_same_address() {
        let bind: SocketAddr = "127.0.0.1:8080".parse().unwrap();
        assert_eq!(
            build_admin_bind(Some("127.0.0.1:8081".into()), None, bind).unwrap(),
            Some("127.0.0.1:8081".parse().unwrap())
        );
        assert_eq!(
            build_admin_bind(None, Some("127.0.0.1:8082".into()), bind).unwrap(),
            Some("127.0.0.1:8082".parse().unwrap())
        );
        assert_eq!(
            build_admin_bind(None, Some(" ".into()), bind).unwrap(),
            None
        );
        assert!(build_admin_bind(Some("127.0.0.1:8080".into()), None, bind).is_err());
        assert!(build_admin_bind(Some("not-an-address".into()), None, bind).is_err());
    }

    #[test]
    fn parses_tenant_default_limits_and_requires_explicit_unlimited() {
        let config: FileConfig = toml::from_str(
            r#"
            [tenants.default_limits]
            concurrent_jobs = 8
            requests_per_minute = -1
            "#,
        )
        .unwrap();
        let limits = build_tenant_default_limits(config.tenants.default_limits).unwrap();
        assert_eq!(limits.get("concurrent_jobs"), Some(&8));
        assert_eq!(limits.get("requests_per_minute"), Some(&-1));

        let unknown: FileConfig = toml::from_str(
            r#"
            [tenants.default_limits]
            unknown_dimension = 1
            "#,
        )
        .unwrap();
        let error = build_tenant_default_limits(unknown.tenants.default_limits).unwrap_err();
        assert!(error.contains("unknown tenant default limit dimension"));

        let negative: FileConfig = toml::from_str(
            r#"
            [tenants.default_limits]
            concurrent_jobs = -2
            "#,
        )
        .unwrap();
        assert!(build_tenant_default_limits(negative.tenants.default_limits).is_err());
    }

    #[test]
    fn parses_locked_runtime_settings_from_file() {
        let config: FileConfig = toml::from_str(
            r#"
            [settings]
            locked = ["worker.qa_flag_threshold", " compliance ", "worker.qa_flag_threshold"]
            "#,
        )
        .unwrap();
        let locked = build_settings_locked(config.settings.locked);
        assert_eq!(locked, vec!["worker.qa_flag_threshold", "compliance"]);
        assert!(crate::settings::valid_lock_prefix(&locked[0]));
        assert!(crate::settings::valid_lock_prefix(&locked[1]));
        assert!(!crate::settings::valid_lock_prefix("database.url"));
    }

    #[test]
    fn parses_live_models_separately_from_worker_asr() {
        let config: FileConfig = toml::from_str(
            r#"
            [worker]
            asr_url = "http://whisper"
            asr_primary_url = "http://qwen"

            [live]
            fallback_url = "ws://live-fallback/stream"
            [live.fast_languages]
            EN = "ws://live-en/stream"
            "pt-BR" = "ws://live-ptbr/stream"
            "#,
        )
        .unwrap();
        assert_eq!(
            config.live.fallback_url.as_deref(),
            Some("ws://live-fallback/stream")
        );
        let fast = normalize_fast_languages(config.live.fast_languages);
        assert_eq!(
            fast.get("en").map(String::as_str),
            Some("ws://live-en/stream")
        );
        assert_eq!(
            fast.get("pt-br").map(String::as_str),
            Some("ws://live-ptbr/stream")
        );
        assert_eq!(config.worker.asr_url.as_deref(), Some("http://whisper"));
    }

    #[test]
    fn parses_live_fast_language_env_map() {
        let parsed = parse_live_fast_languages("en=ws://en/stream, fr=ws://fr/stream").unwrap();
        assert_eq!(parsed.get("en").map(String::as_str), Some("ws://en/stream"));
        assert_eq!(parsed.get("fr").map(String::as_str), Some("ws://fr/stream"));
        assert!(parse_live_fast_languages("broken").is_err());
    }

    #[test]
    fn empty_model_urls_are_treated_as_unset() {
        assert_eq!(nonempty(Some(String::new())), None);
        assert_eq!(nonempty(None), None);
        assert_eq!(
            nonempty(Some("http://model:8080".into())).as_deref(),
            Some("http://model:8080")
        );
    }

    #[test]
    fn parses_named_destinations_and_default() {
        let config: FileConfig = toml::from_str(
            r#"
            [audio]
            default_destination = "archive"
            [audio.destinations.local]
            type = "local"
            root = "/tmp/audio"
            [audio.destinations.archive]
            type = "s3"
            endpoint = "https://s3.example.com"
            bucket = "speech"
            region = "us-east-1"
            access_key_id = "id"
            secret_access_key = "secret"
            "#,
        )
        .unwrap();
        let registry = build_stores(config.audio, &NetworkClassifier::default()).unwrap();
        assert_eq!(registry.default_name(), "archive");
        assert!(registry.contains("local"));
        assert!(registry.contains("archive"));
    }
    fn model_manifest(license: &str, commercial_use: &str) -> String {
        format!(
            r#"
schema = 1
id = "asr"
version = "1.0.0"
backend = "sidecar"
protocol = "onnx_asr"

[capabilities]
stages = ["asr"]

[license]
spdx = "{license}"
commercial_use = "{commercial_use}"

[weights]
uri = "s3://sap-models/asr/model.bin"
sha256 = "{}"
"#,
            "a".repeat(64)
        )
    }

    fn model_config(directory: &Path, commercial_use: Option<bool>, with_s3: bool) -> ModelsConfig {
        ModelsConfig {
            manifest_dir: Some(directory.to_path_buf()),
            manifests: None,
            cache_dir: Some(directory.join("cache")),
            commercial_use,
            s3: with_s3.then(|| S3WeightConfig {
                endpoint: "http://localhost:9000".into(),
                bucket: "sap-models".into(),
                region: "us-east-1".into(),
                access_key_id: "key".into(),
                secret_access_key: "secret".into(),
                session_token: None,
            }),
        }
    }

    #[test]
    fn parses_named_speaker_sources() {
        let config: FileConfig = toml::from_str(
            r#"
            [speaker_sources]
            default_cache_ttl_seconds = 3600

            [speaker_sources.sources.directory]
            type = "api"
            base_url = "https://snippets.example.com"
            allowed_hosts = ["snippets.example.com"]
            token = "api-secret"

            [speaker_sources.sources.hr]
            type = "postgres"
            url = "postgres://readonly:secret@db.example.com/hr"
            table_name = "speaker_snippets"
            user_id_column = "user_id"
            audio_snippet_column = "audio"
            "#,
        )
        .unwrap();
        let registry = crate::speaker_sources::build_registry(config.speaker_sources).unwrap();
        assert!(registry.contains("directory"));
        assert!(registry.contains("hr"));

        let invalid: FileConfig = toml::from_str(
            r#"
            [speaker_sources.sources.bad]
            type = "postgres"
            url = "postgres://db/hr"
            table_name = "bad;drop"
            user_id_column = "user_id"
            audio_snippet_column = "audio"
            "#,
        )
        .unwrap();
        let error = crate::speaker_sources::build_registry(invalid.speaker_sources)
            .err()
            .unwrap();
        assert!(error.contains("table_name"), "{error}");
        assert!(!error.contains("postgres://db/hr"), "{error}");
    }

    #[test]
    fn parses_compliance_defaults_ceiling_and_reason_policy() {
        let config: FileConfig = toml::from_str(
            r#"
            [compliance]
            default_level = "private"
            loosest_level = "baa"
            require_override_reason = true
            "#,
        )
        .unwrap();
        let compliance = build_compliance(config.compliance).unwrap();
        assert_eq!(compliance.default_level, ComplianceLevel::Private);
        assert_eq!(compliance.loosest_level, ComplianceLevel::Baa);
        assert!(compliance.require_override_reason);

        let error = build_compliance(ComplianceConfig {
            default_level: Some("open".into()),
            loosest_level: Some("private".into()),
            require_override_reason: None,
        })
        .unwrap_err();
        assert!(error.contains("looser than the loosest"), "{error}");

        let defaulted = build_compliance(ComplianceConfig {
            default_level: None,
            loosest_level: Some("baa".into()),
            require_override_reason: None,
        })
        .unwrap();
        assert_eq!(defaulted.default_level, ComplianceLevel::Baa);
    }

    #[test]
    fn validates_model_pipeline_when_configuration_loads() {
        let directory =
            std::env::temp_dir().join(format!("sap-config-pipeline-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("asr.toml"),
            model_manifest("Apache-2.0", "allowed"),
        )
        .unwrap();
        let pipeline: PipelineSpec =
            toml::from_str("asr = [{ model = \"asr\", url = \"http://sidecar:9000\" }]").unwrap();
        let config = build_model_pipeline(
            model_config(&directory, None, true),
            Some(pipeline.clone()),
            None,
            30_000,
            ConfidenceConfig::default(),
            LoudnessConfig::default(),
            sap_processing::BatchConfig::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(config.pipeline.asr.len(), 1);
        assert_eq!(config.pipeline.asr[0].model.id, "asr");
        assert_eq!(config.window_ms, 30_000);

        let unknown: PipelineSpec =
            toml::from_str("asr = [{ model = \"missing\", url = \"http://sidecar:9000\" }]")
                .unwrap();
        let error = build_model_pipeline(
            model_config(&directory, None, true),
            Some(unknown),
            None,
            30_000,
            ConfidenceConfig::default(),
            LoudnessConfig::default(),
            sap_processing::BatchConfig::default(),
        )
        .err()
        .unwrap();
        assert!(error.contains("unknown model 'missing'"), "{error}");

        let without_s3 = build_model_pipeline(
            model_config(&directory, None, false),
            Some(pipeline),
            None,
            30_000,
            ConfidenceConfig::default(),
            LoudnessConfig::default(),
            sap_processing::BatchConfig::default(),
        )
        .err()
        .unwrap();
        assert!(without_s3.contains("models.s3 is required"), "{without_s3}");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn parses_costs_machines_storage_categories_and_aws_settings() {
        let config: FileConfig = toml::from_str(
            r#"
            [costs.aws]
            region = "us-east-1"
            purchase_type = "spot"
            discount_percent = 15.5

            [[costs.machines]]
            match = "home-4090"
            usd_per_vcpu_hour = 0.0
            usd_per_gb_hour = 0.0
            usd_per_gpu_hour = 0.35

            [costs.storage.local]
            usd_per_gb_month = 0.02
            usd_per_request_write = 0.000005

            [costs.requests]
            usd_per_read = 0.0000004

            [costs.network]
            usd_per_gb_internet_out = 0.09

            [costs.email]
            usd_per_message = 0.0001

            [costs.external_services.llm]
            usd_per_token = 0.000002

            [costs.operations.transcribe]
            audio_seconds = 0.0001
            "#,
        )
        .unwrap();
        let costs = build_costs_config(config.costs, None).unwrap();
        assert_eq!(costs.machines.len(), 1);
        assert_eq!(costs.machines[0].match_pattern, "home-4090");
        assert_eq!(
            costs.machines[0].usd_per_gpu_hour,
            Some(sap_domain::cost::parse_decimal("0.35").unwrap())
        );
        assert_eq!(
            costs.storage["local"].usd_per_gb_month,
            Some(sap_domain::cost::parse_decimal("0.02").unwrap())
        );
        assert_eq!(
            costs.network.usd_per_gb_internet_out,
            Some(sap_domain::cost::parse_decimal("0.09").unwrap())
        );
        assert_eq!(
            costs.email.usd_per_message,
            Some(sap_domain::cost::parse_decimal("0.0001").unwrap())
        );
        assert_eq!(
            costs.external_services["llm"].usd_per_token,
            Some(sap_domain::cost::parse_decimal("0.000002").unwrap())
        );
        assert_eq!(
            costs.aws.purchase_type,
            sap_domain::cost::PurchaseType::Spot
        );
        assert_eq!(
            costs.aws.discount_percent,
            sap_domain::cost::parse_decimal("15.5").unwrap()
        );
    }

    #[test]
    fn rejects_invalid_cost_prices_and_discounts() {
        let negative: FileConfig = toml::from_str(
            r#"
            [[costs.machines]]
            match = "home"
            usd_per_gpu_hour = -0.1
            "#,
        )
        .unwrap();
        assert!(build_costs_config(negative.costs, None).is_err());

        let discount: FileConfig = toml::from_str(
            r#"
            [costs.aws]
            discount_percent = 150
            "#,
        )
        .unwrap();
        assert!(build_costs_config(discount.costs, None).is_err());

        let unknown_dimension: FileConfig = toml::from_str(
            r#"
            [costs.operations.transcribe]
            nonsense = 1.0
            "#,
        )
        .unwrap();
        assert!(build_costs_config(unknown_dimension.costs, None).is_err());
    }

    #[test]
    fn usage_detail_and_rollup_retention_parse_separately() {
        let config: FileConfig = toml::from_str(
            r#"
            [usage]
            detail_retention_seconds = 2592000
            rollup_retention_seconds = 31536000
            "#,
        )
        .unwrap();
        let usage = build_usage_config(config.usage).unwrap();
        assert_eq!(usage.detail_retention_seconds, 2_592_000);
        assert_eq!(usage.rollup_retention_seconds, 31_536_000);
        assert_eq!(
            build_usage_config(UsageFileConfig::default()).unwrap(),
            UsageConfig::default()
        );
    }

    #[test]
    fn reporting_dollars_enabled_defaults_on_and_parses_off() {
        let defaulted: FileConfig = toml::from_str("").unwrap();
        assert!(
            build_reporting_config(defaulted.reporting)
                .unwrap()
                .dollars_enabled
        );
        let disabled: FileConfig = toml::from_str(
            r#"
            [reporting]
            dollars_enabled = false
            "#,
        )
        .unwrap();
        assert!(
            !build_reporting_config(disabled.reporting)
                .unwrap()
                .dollars_enabled
        );
    }

    #[test]
    fn audit_retention_defaults_to_six_years_and_parses_sinks() {
        let defaulted = build_audit(AuditFileConfig::default()).unwrap();
        assert_eq!(defaulted.retention_seconds, DEFAULT_AUDIT_RETENTION_SECONDS);
        assert_eq!(DEFAULT_AUDIT_RETENTION_SECONDS, 6 * 365 * 24 * 60 * 60);
        assert!(defaulted.sinks.is_empty());

        let config: FileConfig = toml::from_str(
            r#"
            [audit]
            retention_seconds = 3600

            [[audit.sinks]]
            type = "cloudtrail_lake"
            name = "cloudtrail"
            endpoint = "https://cloudtrail-data.us-east-1.amazonaws.com"
            region = "us-east-1"
            channel_arn = "arn:aws:cloudtrail:us-east-1:123456789012:channel/abc"
            external_id = "external"

            [[audit.sinks]]
            type = "webhook"
            name = "archive"
            url = "https://audit.example.test/events"
            "#,
        )
        .unwrap();
        let audit = build_audit(config.audit).unwrap();
        assert_eq!(audit.retention_seconds, 3600);
        assert_eq!(audit.sink_names(), vec!["cloudtrail", "archive"]);

        let error = build_audit(AuditFileConfig {
            retention_seconds: None,
            sinks: vec![AuditSinkConfig::Webhook {
                name: "local".into(),
                url: "http://localhost:9000/audit".into(),
                bearer_token: None,
            }],
        })
        .unwrap_err();
        assert!(error.contains("https://"), "{error}");
    }

    #[test]
    fn cloudtrail_lake_sink_requires_valid_endpoint_channel_and_external_id() {
        let sink = |endpoint: &str, channel_arn: &str, external_id: &str| {
            AuditSinkConfig::CloudtrailLake {
                name: "cloudtrail".into(),
                endpoint: endpoint.into(),
                region: "us-east-1".into(),
                channel_arn: channel_arn.into(),
                external_id: external_id.into(),
                access_key_id: None,
                secret_access_key: None,
                session_token: None,
            }
        };
        let valid = "arn:aws:cloudtrail:us-east-1:123456789012:channel/abc";
        for (endpoint, channel, external_id, needle) in [
            ("http://example.test", valid, "external", "https://"),
            (
                "https://example.test",
                "not-an-arn",
                "external",
                "channel_arn",
            ),
            (
                "https://cloudtrail-data.us-east-1.amazonaws.com",
                valid,
                " ",
                "external_id",
            ),
        ] {
            let error = build_audit(AuditFileConfig {
                retention_seconds: None,
                sinks: vec![sink(endpoint, channel, external_id)],
            })
            .unwrap_err();
            assert!(error.contains(needle), "{error}");
        }
        let ok = build_audit(AuditFileConfig {
            retention_seconds: None,
            sinks: vec![sink("https://example.test", valid, "external")],
        })
        .unwrap();
        assert_eq!(ok.sink_names(), vec!["cloudtrail"]);
    }

    #[test]
    fn accepts_native_whisper_pipeline_without_sidecar_url() {
        let directory =
            std::env::temp_dir().join(format!("sap-config-native-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&directory).unwrap();
        let manifest = model_manifest("Apache-2.0", "allowed").replace(
            "backend = \"sidecar\"",
            "backend = \"native\"\narchitecture = \"whisper\"",
        );
        assert!(manifest.contains("backend = \"native\""));
        std::fs::write(directory.join("asr.toml"), manifest).unwrap();
        let pipeline: PipelineSpec = toml::from_str("asr = [{ model = \"asr\" }]").unwrap();
        let config = build_model_pipeline(
            model_config(&directory, None, true),
            Some(pipeline),
            None,
            30_000,
            ConfidenceConfig::default(),
            LoudnessConfig::default(),
            sap_processing::BatchConfig::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            config.pipeline.asr[0].model.backend,
            sap_processing::BackendKind::Native
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn accepts_native_tinyasr_pipeline_without_sidecar_url() {
        let directory =
            std::env::temp_dir().join(format!("sap-config-tinyasr-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&directory).unwrap();
        let manifest = model_manifest("Apache-2.0", "allowed").replace(
            "backend = \"sidecar\"",
            "backend = \"native\"\narchitecture = \"tinyasr\"",
        );
        std::fs::write(directory.join("asr.toml"), manifest).unwrap();
        let pipeline: PipelineSpec = toml::from_str("asr = [{ model = \"asr\" }]").unwrap();
        let config = build_model_pipeline(
            model_config(&directory, None, true),
            Some(pipeline),
            None,
            30_000,
            ConfidenceConfig::default(),
            LoudnessConfig::default(),
            sap_processing::BatchConfig::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            config.pipeline.asr[0].model.backend,
            sap_processing::BackendKind::Native
        );
        assert_eq!(
            config.pipeline.asr[0].model.architecture.as_deref(),
            Some("tinyasr")
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn enforces_commercial_use_when_loading_model_configuration() {
        let directory =
            std::env::temp_dir().join(format!("sap-config-licence-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("asr.toml"),
            model_manifest("CC-BY-NC-4.0", "not_allowed"),
        )
        .unwrap();
        let pipeline: PipelineSpec =
            toml::from_str("asr = [{ model = \"asr\", url = \"http://sidecar:9000\" }]").unwrap();
        let error = build_model_pipeline(
            model_config(&directory, None, true),
            Some(pipeline.clone()),
            None,
            30_000,
            ConfidenceConfig::default(),
            LoudnessConfig::default(),
            sap_processing::BatchConfig::default(),
        )
        .err()
        .unwrap();
        assert!(error.contains("does not allow commercial use"), "{error}");
        let allowed = build_model_pipeline(
            model_config(&directory, Some(false), true),
            Some(pipeline),
            None,
            30_000,
            ConfidenceConfig::default(),
            LoudnessConfig::default(),
            sap_processing::BatchConfig::default(),
        )
        .unwrap();
        assert!(allowed.is_some());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn parses_worker_qa_flag_threshold() {
        let config: FileConfig = toml::from_str(
            r#"
            [worker]
            qa_flag_threshold = 0.55
            "#,
        )
        .unwrap();
        assert_eq!(config.worker.qa_flag_threshold, Some(0.55));
    }

    #[test]
    fn parses_worker_echo_thresholds() {
        let config: FileConfig = toml::from_str(
            r#"
            [worker]
            echo_max_delay_ms = 300
            echo_max_level_db = -12.0
            echo_max_residual_ratio = 0.2
            echo_min_envelope_correlation = 0.75
            echo_min_text_similarity = 0.85
            echo_text_window_ms = 800
            "#,
        )
        .unwrap();
        assert_eq!(config.worker.echo_max_delay_ms, Some(300));
        assert_eq!(config.worker.echo_max_level_db, Some(-12.0));
        assert_eq!(config.worker.echo_max_residual_ratio, Some(0.2));
        assert_eq!(config.worker.echo_min_envelope_correlation, Some(0.75));
        assert_eq!(config.worker.echo_min_text_similarity, Some(0.85));
        assert_eq!(config.worker.echo_text_window_ms, Some(800));
    }

    #[test]
    fn parses_per_model_confidence_calibration_and_rejects_invalid_ranges() {
        let config: FileConfig = toml::from_str(
            r#"
            [worker]
            qa_flag_threshold = 0.65

            [worker.confidence.models."qwen3-asr"]
            threshold = 0.6
            low_word_confidence = 0.5
            max_repetition_ratio = 0.25

            [worker.confidence.models."whisper-large-v3"]
            word_confidence_available = false
            "#,
        )
        .unwrap();
        let confidence = build_confidence(config.worker.confidence, 0.65).unwrap();
        let qwen = confidence.calibration_for("qwen3-asr");
        assert!((qwen.threshold - 0.6).abs() < 1e-9);
        assert!((qwen.low_word_confidence - 0.5).abs() < 1e-9);
        assert!((qwen.max_repetition_ratio - 0.25).abs() < 1e-9);
        assert!(
            !confidence
                .calibration_for("whisper-large-v3")
                .word_confidence_available
        );
        assert!((confidence.calibration_for("other").threshold - 0.65).abs() < 1e-9);

        let invalid: FileConfig = toml::from_str(
            r#"
            [worker.confidence.models."qwen3-asr"]
            threshold = 1.5
            "#,
        )
        .unwrap();
        assert!(build_confidence(invalid.worker.confidence, 0.7).is_err());
    }

    #[test]
    fn filter_invented_text_defaults_on_and_can_be_disabled_in_config() {
        let default: FileConfig = toml::from_str("").unwrap();
        assert!(build_filter_invented_text(default.worker.filter_invented_text).unwrap());
        let disabled: FileConfig = toml::from_str(
            r#"
            [worker]
            filter_invented_text = false
            "#,
        )
        .unwrap();
        assert!(!build_filter_invented_text(disabled.worker.filter_invented_text).unwrap());
    }

    #[test]
    fn parses_second_check_thresholds_and_rejects_invalid_ranges() {
        let config: FileConfig = toml::from_str(
            r#"
            [worker.second_check]
            raised_floor_db = -50.0
            margin_db = 5.5
            min_run_ms = 400
            loud_frame_share = 0.8
            "#,
        )
        .unwrap();
        let second_check = build_second_check(config.worker.second_check).unwrap();
        assert_eq!(second_check.raised_floor_db, -50.0);
        assert_eq!(second_check.margin_db, 5.5);
        assert_eq!(second_check.min_run_ms, 400);
        assert_eq!(second_check.loud_frame_share, 0.8);

        let invalid: FileConfig = toml::from_str(
            r#"
            [worker.second_check]
            margin_db = -1.0
            "#,
        )
        .unwrap();
        assert!(build_second_check(invalid.worker.second_check).is_err());
    }

    #[test]
    fn s3_static_keys_are_optional() {
        let config: FileConfig = toml::from_str(
            r#"
            [audio.destinations.archive]
            type = "s3"
            endpoint = "https://s3.us-east-1.amazonaws.com"
            bucket = "speech"
            region = "us-east-1"
            "#,
        )
        .unwrap();
        let registry = build_stores(config.audio, &NetworkClassifier::default()).unwrap();
        assert!(registry.contains("archive"));
    }

    #[test]
    fn s3_rejects_incomplete_static_credentials() {
        for (fields, expected) in [
            (
                "access_key_id = \"id\"",
                "access_key_id and secret_access_key must be provided together",
            ),
            (
                "secret_access_key = \"secret\"",
                "access_key_id and secret_access_key must be provided together",
            ),
            (
                "session_token = \"token\"",
                "session_token requires access_key_id and secret_access_key",
            ),
        ] {
            let config: FileConfig = toml::from_str(&format!(
                r#"
                [audio.destinations.archive]
                type = "s3"
                endpoint = "https://s3.us-east-1.amazonaws.com"
                bucket = "speech"
                region = "us-east-1"
                {fields}
                "#
            ))
            .unwrap();
            let error = match build_stores(config.audio, &NetworkClassifier::default()) {
                Ok(_) => panic!("expected configuration error for {fields}"),
                Err(error) => error,
            };
            assert!(error.contains(expected), "unexpected error: {error}");
        }
    }

    #[test]
    fn resolves_relative_model_paths_against_the_config_directory() {
        let directory =
            std::env::temp_dir().join(format!("sap-config-relative-{}", uuid::Uuid::now_v7()));
        let models = directory.join("models");
        std::fs::create_dir_all(&models).unwrap();
        std::fs::write(
            models.join("asr.toml"),
            model_manifest("Apache-2.0", "allowed"),
        )
        .unwrap();
        let config_path = directory.join("config.toml");
        std::fs::write(
            &config_path,
            r#"
[models]
manifest_dir = "models"
cache_dir = "weights"

[models.s3]
endpoint = "http://localhost:9000"
bucket = "sap-models"
region = "us-east-1"
access_key_id = "key"
secret_access_key = "secret"

[pipeline]
asr = [{ model = "asr", url = "http://sidecar:9000" }]
"#,
        )
        .unwrap();
        let (file, config_dir) = load_config_file(&config_path).unwrap();
        assert_eq!(config_dir.as_deref(), Some(directory.as_path()));
        let pipeline = build_model_pipeline(
            file.models,
            file.pipeline,
            config_dir.as_deref(),
            30_000,
            ConfidenceConfig::default(),
            LoudnessConfig::default(),
            sap_processing::BatchConfig::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(pipeline.manifests, vec![models.join("asr.toml")]);
        if std::env::var_os("SAP_WEIGHT_CACHE_DIR").is_none() {
            assert_eq!(pipeline.cache_dir, directory.join("weights"));
        }
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn email_config_is_off_by_default_requires_explicit_backend_and_parses_backends() {
        let off: FileConfig = toml::from_str("").unwrap();
        assert!(build_email_config(off.email).unwrap().is_none());

        let missing_backend: FileConfig = toml::from_str(
            r#"
            [email]
            from_address = "sap@example.com"
            [email.ses]
            region = "us-east-1"
            "#,
        )
        .unwrap();
        assert!(build_email_config(missing_backend.email).is_err());

        let missing_backend_with_settings: FileConfig = toml::from_str(
            r#"
            [email]
            from_address = "sap@example.com"
            "#,
        )
        .unwrap();
        assert!(
            build_email_config(missing_backend_with_settings.email)
                .unwrap_err()
                .contains("explicitly set")
        );

        let ses: FileConfig = toml::from_str(
            r#"
            [email]
            backend = "ses"
            from_address = "SAP@Example.COM"
            reply_to_address = "support@example.com"
            rate_limit_per_second = 5
            retention_days = 7
            [email.ses]
            region = "us-west-2"
            configuration_set = "sap"
            notification_topic_arn = "arn:aws:sns:us-west-2:123456789012:sap"
            "#,
        )
        .unwrap();
        let ses = build_email_config(ses.email).unwrap().unwrap();
        assert_eq!(ses.backend_name(), "ses");
        assert_eq!(ses.from_address, "sap@example.com");
        assert_eq!(ses.reply_to_address.as_deref(), Some("support@example.com"));
        assert_eq!(ses.rate_limit_per_second, 5);
        assert_eq!(ses.retention_seconds, 7 * 86_400);
        match ses.backend {
            EmailBackendConfig::Ses(config) => {
                assert_eq!(config.region, "us-west-2");
                assert_eq!(config.configuration_set.as_deref(), Some("sap"));
                assert_eq!(
                    config.notification_topic_arn.as_deref(),
                    Some("arn:aws:sns:us-west-2:123456789012:sap")
                );
            }
            EmailBackendConfig::Smtp(_) => panic!("expected SES"),
        }

        let smtp: FileConfig = toml::from_str(
            r#"
            [email]
            backend = "smtp"
            from_address = "sap@example.com"
            [email.smtp]
            host = "smtp.example.com"
            tls = "implicit"
            username = "sap"
            password_file = "/run/secrets/smtp-password"
            "#,
        )
        .unwrap();
        let smtp = build_email_config(smtp.email).unwrap().unwrap();
        match smtp.backend {
            EmailBackendConfig::Smtp(config) => {
                assert_eq!(config.host, "smtp.example.com");
                assert_eq!(config.port, 465);
                assert_eq!(config.tls, SmtpTlsMode::Implicit);
                assert!(matches!(config.password, SecretSource::File(_)));
            }
            EmailBackendConfig::Ses(_) => panic!("expected SMTP"),
        }

        let plaintext: FileConfig = toml::from_str(
            r#"
            [email]
            backend = "smtp"
            from_address = "sap@example.com"
            [email.smtp]
            host = "smtp.example.com"
            tls = "none"
            "#,
        )
        .unwrap();
        assert!(build_email_config(plaintext.email).is_err());

        assert!(
            toml::from_str::<FileConfig>(
                r#"
                [email]
                backend = "smtp"
                from_address = "sap@example.com"
                [email.smtp]
                host = "smtp.example.com"
                password = "literal-secret"
                "#,
            )
            .is_err()
        );
    }

    #[test]
    fn email_message_branding_links_and_limits_parse_and_validate() {
        let parsed: FileConfig = toml::from_str(
            r##"
            [email]
            backend = "smtp"
            from_address = "sap@example.com"
            brand_name = "Example Deployment"
            brand_logo_url = "https://static.example.test/logo.svg"
            brand_primary_color = "#112233"
            brand_background_color = "#f0f1f2"
            brand_text_color = "#202020"
            panel_url = "https://panel.example.test/"
            admin_url = "https://admin.example.test"
            support_url = "https://support.example.test"
            verification_ttl_seconds = 3600
            verification_resend_seconds = 60
            verification_resend_limit = 2
            address_hourly_limit = 4
            tenant_hourly_limit = 40
            admin_addresses = ["ops@example.test"]
            locale = "en"
            [email.smtp]
            host = "smtp.example.com"
            "##,
        )
        .unwrap();
        let config = build_email_config(parsed.email).unwrap().unwrap();
        assert_eq!(config.messages.branding.name, "Example Deployment");
        assert_eq!(
            config.messages.panel_url.as_deref(),
            Some("https://panel.example.test")
        );
        assert_eq!(config.messages.verification_ttl_seconds, 3600);
        assert_eq!(config.messages.verification_resend_limit, 2);
        assert_eq!(config.messages.address_hourly_limit, 4);
        assert_eq!(config.messages.tenant_hourly_limit, 40);
        assert_eq!(config.messages.admin_addresses, ["ops@example.test"]);

        for invalid in [
            r##"brand_primary_color = "red""##,
            r#"panel_url = "http://user:secret@panel.example.test""#,
            r#"verification_resend_limit = 0"#,
            r#"locale = "fr""#,
        ] {
            let raw = format!(
                "[email]\nbackend = \"smtp\"\nfrom_address = \"sap@example.com\"\n{invalid}\n[email.smtp]\nhost = \"smtp.example.com\"\n"
            );
            let parsed: FileConfig = toml::from_str(&raw).unwrap();
            assert!(build_email_config(parsed.email).is_err(), "{invalid}");
        }
    }
    #[test]
    fn signup_config_defaults_and_validates_modes_bounds_and_urls() {
        let defaults = build_signup_config(SignupFileConfig::default()).unwrap();
        assert_eq!(defaults.mode, SignupMode::Invite);
        assert_eq!(defaults.open_cap, 100);
        assert!(defaults.open_limits.get("concurrent_jobs") == Some(&2));
        assert!(defaults.open_spend_limit().is_none());

        let parsed: FileConfig = toml::from_str(
            r#"
            [signup]
            mode = "open"
            open_cap = 7
            open_spend_limit_usd = "3.50"
            rate_limit_per_hour = 4
            address_rate_limit_per_hour = 2
            deployment_rate_limit_per_hour = 9
            invite_ttl_seconds = 3600
            admin_webhook_url = "https://hooks.example.test/signup"
            [signup.open_limits]
            concurrent_jobs = 1
            "#,
        )
        .unwrap();
        let config = build_signup_config(parsed.signup).unwrap();
        assert_eq!(config.mode, SignupMode::Open);
        assert_eq!(config.open_cap, 7);
        assert_eq!(
            config.open_spend_limit(),
            Some(rust_decimal::Decimal::new(350, 2))
        );
        assert_eq!(config.open_limits.get("concurrent_jobs"), Some(&1));
        assert!(config.open_limits.contains_key("stored_bytes"));
        assert_eq!(config.invite_ttl_seconds, 3600);
        assert_eq!(
            config.admin_webhook_url.as_deref(),
            Some("https://hooks.example.test/signup")
        );

        for invalid in [
            SignupFileConfig {
                mode: Some("bogus".into()),
                ..Default::default()
            },
            SignupFileConfig {
                open_cap: Some(-1),
                ..Default::default()
            },
            SignupFileConfig {
                invite_ttl_seconds: Some(1),
                ..Default::default()
            },
            SignupFileConfig {
                rate_limit_per_hour: Some(0),
                ..Default::default()
            },
            SignupFileConfig {
                open_limits: BTreeMap::from([("bogus".into(), 1)]),
                ..Default::default()
            },
            SignupFileConfig {
                open_spend_limit_usd: Some("-1".into()),
                ..Default::default()
            },
            SignupFileConfig {
                admin_webhook_url: Some("http://user:secret@hooks.example.test".into()),
                ..Default::default()
            },
        ] {
            assert!(build_signup_config(invalid).is_err());
        }
    }

    #[test]
    fn parses_asr_batch_configuration_and_rejects_bad_values() {
        let config: FileConfig = toml::from_str(
            r#"
            [worker]
            asr_batch_size = 8
            asr_batch_wait_ms = 35
            asr_max_parallel_segments = 12
            "#,
        )
        .unwrap();
        let parsed = build_asr_batch(&config.worker).unwrap();
        assert_eq!(parsed.batch_size, 8);
        assert_eq!(parsed.batch_wait_ms, 35);
        assert_eq!(parsed.max_parallel_segments, 12);
        assert_eq!(
            parsed.max_queued_bytes,
            sap_processing::DEFAULT_MAX_QUEUED_BYTES
        );

        let defaults = build_asr_batch(&WorkerConfig::default()).unwrap();
        assert_eq!(defaults, sap_processing::BatchConfig::default());
        let max_ok = build_asr_batch(&WorkerConfig {
            asr_batch_size: Some(64),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(max_ok.batch_size, 64);

        for (bad, needle) in [
            (
                WorkerConfig {
                    asr_batch_size: Some(0),
                    ..Default::default()
                },
                "asr_batch_size",
            ),
            (
                WorkerConfig {
                    asr_batch_size: Some(65),
                    ..Default::default()
                },
                "asr_batch_size",
            ),
            (
                WorkerConfig {
                    asr_batch_wait_ms: Some(10_001),
                    ..Default::default()
                },
                "asr_batch_wait_ms",
            ),
            (
                WorkerConfig {
                    asr_max_parallel_segments: Some(0),
                    ..Default::default()
                },
                "asr_max_parallel_segments",
            ),
        ] {
            let error = build_asr_batch(&bad).unwrap_err();
            assert!(error.contains(needle), "{error}");
        }
    }

    #[test]
    fn legacy_worker_queues_expand_to_include_recordings_and_live_final() {
        let explicit =
            resolve_recordings_queues(Some(vec!["premium".into()]), Some(vec!["old".into()]));
        assert_eq!(explicit, vec!["premium"]);
        let expanded =
            resolve_recordings_queues(None, Some(vec!["default".into(), "premium".into()]));
        assert_eq!(
            expanded,
            vec!["default", "premium", "recordings", "live-final"]
        );
        let defaults = resolve_recordings_queues(None, None);
        assert_eq!(defaults, vec!["recordings", "live-final", "default"]);
        validate_queues(&expanded).unwrap();
        assert!(validate_queues(&["bad queue".into()]).is_err());
        assert!(validate_queues(&["bad\"quote".into()]).is_err());
    }

    #[test]
    fn parses_gpu_worker_configuration_and_rejects_bad_values() {
        let config: FileConfig = toml::from_str(
            r#"
            [gpu_worker]
            backend = "cuda"
            device = "cuda:0"
            isolation = "per_model"
            load_timeout_seconds = 400
            transcribe_timeout_seconds = 90
            max_consecutive_crashes = 5
            max_clip_crashes = 2
            restart_backoff_ms = 250
            gpu_memory_mb = 24576
            "#,
        )
        .unwrap();
        let parsed = build_gpu_worker(config.gpu_worker).unwrap();
        assert_eq!(parsed.backend, "cuda");
        assert_eq!(parsed.device.as_deref(), Some("cuda:0"));
        assert_eq!(parsed.isolation, sap_gpu_worker::IsolationMode::PerModel);
        assert_eq!(parsed.load_timeout_seconds, 400);
        assert_eq!(parsed.transcribe_timeout_seconds, 90);
        assert_eq!(parsed.max_consecutive_crashes, 5);
        assert_eq!(parsed.restart_backoff_ms, 250);
        assert_eq!(parsed.gpu_memory_mb, Some(24_576));

        let defaults = build_gpu_worker(GpuWorkerFileConfig::default()).unwrap();
        assert_eq!(defaults, GpuWorkerConfig::default());
        for (bad, needle) in [
            (
                GpuWorkerFileConfig {
                    backend: Some("tpu".into()),
                    ..Default::default()
                },
                "unknown SAP_GPU_BACKEND",
            ),
            (
                GpuWorkerFileConfig {
                    isolation: Some("nonsense".into()),
                    ..Default::default()
                },
                "isolation",
            ),
            (
                GpuWorkerFileConfig {
                    max_clip_crashes: Some(1),
                    ..Default::default()
                },
                "max_clip_crashes",
            ),
        ] {
            let error = build_gpu_worker(bad).unwrap_err();
            assert!(error.contains(needle), "{error}");
        }
    }
}
