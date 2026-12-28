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
    pub live_models: sap_processing::StreamingModelConfig,
    pub asr_primary_weight: f32,
    pub asr_secondary_weight: f32,
    pub asr_tertiary_weight: f32,
    pub asr_window_ms: u64,
    pub diarization_url: Option<String>,
    pub embedding_url: Option<String>,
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
    pub rolling_correction_concurrency: usize,
    pub worker_queues: Vec<String>,
    pub log_filter: Option<String>,
    pub log_format: String,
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
struct LiveConfigFile {
    fallback_url: Option<String>,
    #[serde(default)]
    fast_languages: HashMap<String, String>,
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
    rolling_correction_concurrency: Option<usize>,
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
            .or(file.embedding.url);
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
        let rolling_correction_concurrency = env_parse("SAP_ROLLING_CORRECTION_CONCURRENCY")?
            .or(env_parse("SAP_ROLLING_CORRECTION_MAX_CONCURRENCY")?)
            .or(file.worker.rolling_correction_concurrency)
            .unwrap_or(1);
        if rolling_correction_concurrency == 0 {
            return Err("rolling correction concurrency must be at least 1".into());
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
        let diarization_url = std::env::var("SAP_DIARIZATION_URL")
            .ok()
            .or(file.worker.diarization_url);
        if worker && asr_url.is_none() && asr_primary_url.is_none() && asr_tertiary_url.is_none() {
            return Err(
                "worker role requires at least one of SAP_ASR_URL, SAP_ASR_PRIMARY_URL, or SAP_ASR_TERTIARY_URL"
                    .into(),
            );
        }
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
            auth_mode,
            oidc,
            audio_stores: build_stores(file.audio)?,
            api,
            worker,
            asr_url,
            asr_primary_url,
            asr_tertiary_url,
            live_models,
            asr_primary_weight,
            asr_secondary_weight,
            asr_tertiary_weight,
            asr_window_ms,
            diarization_url,
            embedding_url,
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
            rolling_correction_concurrency,
            worker_queues,
            log_filter,
            log_format,
        })
    }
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
