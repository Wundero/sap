use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sap_audio_store::{AudioStore, AudioStoreRegistry, LocalAudioStore};
use serde::Deserialize;

pub struct Config {
    pub database_url: String,
    pub bind: SocketAddr,
    pub auth_mode: crate::auth::AuthMode,
    pub oidc: Option<crate::auth::OidcConfig>,
    pub audio_stores: AudioStoreRegistry,
    pub api: bool,
    pub worker: bool,
    pub asr_url: Option<String>,
    pub asr_primary_url: Option<String>,
    pub asr_tertiary_url: Option<String>,
    pub asr_primary_weight: f32,
    pub asr_secondary_weight: f32,
    pub asr_tertiary_weight: f32,
    pub asr_window_ms: u64,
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
    pub shutdown_timeout: std::time::Duration,
    pub worker_id: String,
    pub worker_concurrency: usize,
    pub worker_queues: Vec<String>,
    pub log_filter: Option<String>,
    pub log_format: String,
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
    worker: WorkerConfig,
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
}

#[derive(Default, Deserialize)]
struct ServerConfig {
    bind: Option<String>,
    roles: Option<Vec<String>>,
    shutdown_timeout_seconds: Option<u64>,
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
    },
    S3 {
        endpoint: String,
        bucket: String,
        region: String,
        access_key_id: Option<String>,
        secret_access_key: Option<String>,
        session_token: Option<String>,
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
}

#[derive(Default, Deserialize)]
struct LoggingConfig {
    filter: Option<String>,
    format: Option<String>,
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
    diarization_url: Option<String>,
    id: Option<String>,
    concurrency: Option<usize>,
    queues: Option<Vec<String>>,
}

impl Config {
    pub fn load() -> Result<Self, String> {
        let file = load_file()?;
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
        let auth_mode = match std::env::var("SAP_AUTH_MODE").ok().as_deref() {
            None | Some("api_key") | Some("oidc") => crate::auth::AuthMode::Required,
            Some("disabled") => {
                let explicitly_allowed = std::env::var("SAP_ALLOW_INSECURE_LOCAL")
                    .is_ok_and(|value| value == "1" || value.eq_ignore_ascii_case("true"));
                if !explicitly_allowed || !bind.ip().is_loopback() {
                    return Err(
                        "SAP_AUTH_MODE=disabled requires SAP_ALLOW_INSECURE_LOCAL=1 and a loopback bind"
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
        let roles = std::env::var("SAP_ROLES")
            .ok()
            .map(|roles| roles.split(',').map(str::trim).map(str::to_owned).collect())
            .or(file.server.roles)
            .unwrap_or_else(|| vec!["api".into(), "worker".into()]);
        let api = roles.iter().any(|role| role == "api");
        let worker = roles.iter().any(|role| role == "worker");
        if !api && !worker {
            return Err("roles must include api and/or worker".into());
        }
        let embedding_url = std::env::var("SAP_EMBEDDING_URL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or(file.embedding.url);
        let embedding_model = std::env::var("SAP_EMBEDDING_MODEL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or(file.embedding.model);
        let tts_primary_url = std::env::var("SAP_TTS_PRIMARY_URL")
            .ok()
            .or(file.tts.primary_url);
        let tts_fallback_url = std::env::var("SAP_TTS_FALLBACK_URL")
            .ok()
            .or(file.tts.fallback_url);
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
        let worker_queues = std::env::var("SAP_WORKER_QUEUES")
            .ok()
            .map(|value| value.split(',').map(str::trim).map(str::to_owned).collect())
            .or(file.worker.queues)
            .unwrap_or_else(|| vec!["default".into()]);
        let retention_seconds = env_parse("SAP_RETENTION_SECONDS")?
            .or(file.retention.seconds)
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
        if worker_concurrency == 0 {
            return Err("worker concurrency must be at least 1".into());
        }
        let asr_url = std::env::var("SAP_ASR_URL").ok().or(file.worker.asr_url);
        let asr_primary_url = std::env::var("SAP_ASR_PRIMARY_URL")
            .ok()
            .or(file.worker.asr_primary_url);
        let asr_tertiary_url = std::env::var("SAP_ASR_TERTIARY_URL")
            .ok()
            .or(file.worker.asr_tertiary_url);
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
        let diarization_backend = std::env::var("SAP_DIARIZATION_BACKEND")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or(file.diarization.backend)
            .unwrap_or_else(|| "http".into());
        let diarization = match diarization_backend.trim().to_ascii_lowercase().as_str() {
            "http" | "onnx" | "sherpa" => std::env::var("SAP_DIARIZATION_URL")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .or(file.diarization.url)
                .or(file.worker.diarization_url)
                .map(|url| DiarizationBackendConfig::Http { url }),
            "speakrs" => {
                let model_dir = std::env::var("SAP_SPEAKRS_MODEL_DIR")
                    .ok()
                    .filter(|value| !value.trim().is_empty())
                    .map(PathBuf::from)
                    .or(file.diarization.model_dir)
                    .ok_or(
                        "SAP_SPEAKRS_MODEL_DIR or diarization.model_dir is required when diarization.backend = 'speakrs'",
                    )?;
                let execution_mode = std::env::var("SAP_SPEAKRS_MODE")
                    .ok()
                    .filter(|value| !value.trim().is_empty())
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
        if worker && asr_url.is_none() && asr_primary_url.is_none() && asr_tertiary_url.is_none() {
            return Err(
                "worker role requires at least one of SAP_ASR_URL, SAP_ASR_PRIMARY_URL, or SAP_ASR_TERTIARY_URL"
                    .into(),
            );
        }
        Ok(Self {
            database_url,
            bind,
            auth_mode,
            oidc,
            audio_stores: build_stores(file.audio)?,
            api,
            worker,
            asr_url,
            asr_primary_url,
            asr_tertiary_url,
            asr_primary_weight,
            asr_secondary_weight,
            asr_tertiary_weight,
            asr_window_ms,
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
            shutdown_timeout: std::time::Duration::from_secs(shutdown_timeout_seconds),
            worker_id: std::env::var("SAP_WORKER_ID")
                .ok()
                .or(file.worker.id)
                .unwrap_or_else(|| format!("worker-{}", std::process::id())),
            worker_concurrency,
            worker_queues,
            log_filter,
            log_format,
        })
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

fn load_file() -> Result<FileConfig, String> {
    let path = std::env::var("SAP_CONFIG")
        .ok()
        .map(PathBuf::from)
        .filter(|path| path.exists());
    let Some(path) = path else {
        return Ok(FileConfig::default());
    };
    load_toml(&path)
}

fn load_toml(path: &Path) -> Result<FileConfig, String> {
    let contents =
        std::fs::read_to_string(path).map_err(|error| format!("read config: {error}"))?;
    toml::from_str(&contents).map_err(|error| format!("parse config: {error}"))
}

fn build_stores(audio: AudioConfig) -> Result<AudioStoreRegistry, String> {
    let mut stores: HashMap<String, Arc<dyn AudioStore>> = HashMap::new();
    let mut destinations = audio.destinations;
    if destinations.is_empty() {
        let root = std::env::var("SAP_AUDIO_DIR")
            .unwrap_or_else(|_| "./data/audio".into())
            .into();
        destinations.insert("local".into(), DestinationConfig::Local { root });
    }
    for (name, destination) in destinations {
        let store: Arc<dyn AudioStore> = match destination {
            DestinationConfig::Local { root } => Arc::new(LocalAudioStore::new(root)),
            DestinationConfig::S3 {
                endpoint,
                bucket,
                region,
                access_key_id,
                secret_access_key,
                session_token,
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
                Arc::new(
                    sap_audio_store::S3AudioStore::new_with_optional_credentials(
                        endpoint,
                        bucket,
                        region,
                        credentials,
                    )
                    .map_err(|error| format!("destination '{name}': {error}"))?,
                )
            }
        };
        stores.insert(name, store);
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
    AudioStoreRegistry::new(default, stores).map_err(|error| error.to_string())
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
        let registry = build_stores(config.audio).unwrap();
        assert_eq!(registry.default_name(), "archive");
        assert!(registry.contains("local"));
        assert!(registry.contains("archive"));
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
        let registry = build_stores(config.audio).unwrap();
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
            let error = match build_stores(config.audio) {
                Ok(_) => panic!("expected configuration error for {fields}"),
                Err(error) => error,
            };
            assert!(error.contains(expected), "unexpected error: {error}");
        }
    }
}
