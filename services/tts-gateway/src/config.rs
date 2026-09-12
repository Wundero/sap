//! TTS gateway configuration.

use sap_core::config::SapConfig;

/// Default port the TTS gateway binds on.
const DEFAULT_PORT: &str = "3120";

/// Default base URL of the primary TTS model service.
const DEFAULT_TTS_PRIMARY_URL: &str = "http://127.0.0.1:8010";

/// Default base URL of the fallback TTS model service.
const DEFAULT_TTS_FALLBACK_URL: &str = "http://127.0.0.1:8011";

/// Default path to the voice catalog TOML file.
const DEFAULT_VOICES_PATH: &str = "voices.toml";

/// Default upstream synthesis timeout, in seconds.
const DEFAULT_UPSTREAM_TIMEOUT_SECONDS: &str = "120";

/// TTS gateway configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct TtsGatewayConfig {
    /// Port to bind the HTTP server on.
    pub port: u16,
    /// Redis connection URL.
    pub redis_url: String,
    /// Shared volume path for audio file storage.
    pub shared_volume_path: String,
    /// Base URL of the primary TTS model service (Qwen3-TTS).
    pub tts_primary_url: String,
    /// Base URL of the fallback TTS model service (Chatterbox).
    pub tts_fallback_url: String,
    /// Path to the voice catalog TOML file.
    pub voices_path: String,
    /// Seconds to wait for upstream synthesis before timing out.
    pub upstream_timeout_seconds: u64,
}

impl TtsGatewayConfig {
    /// Load configuration from [`SapConfig`] and the `TTS_*`/`PORT` environment
    /// variables.
    ///
    /// # Errors
    ///
    /// Returns an error if the underlying [`SapConfig`] cannot be loaded or a
    /// numeric environment variable fails to parse.
    pub fn load() -> anyhow::Result<Self> {
        let sap =
            SapConfig::load().map_err(|e| anyhow::anyhow!("failed to load SapConfig: {e}"))?;
        let port = env_or("PORT", DEFAULT_PORT)
            .parse::<u16>()
            .map_err(|e| anyhow::anyhow!("invalid PORT: {e}"))?;
        let upstream_timeout_seconds = env_or(
            "TTS_UPSTREAM_TIMEOUT_SECONDS",
            DEFAULT_UPSTREAM_TIMEOUT_SECONDS,
        )
        .parse::<u64>()
        .map_err(|e| anyhow::anyhow!("invalid TTS_UPSTREAM_TIMEOUT_SECONDS: {e}"))?;
        Ok(Self {
            port,
            redis_url: sap.redis_url,
            shared_volume_path: sap.shared_volume_path,
            tts_primary_url: env_or("TTS_PRIMARY_URL", DEFAULT_TTS_PRIMARY_URL),
            tts_fallback_url: env_or("TTS_FALLBACK_URL", DEFAULT_TTS_FALLBACK_URL),
            voices_path: env_or("TTS_VOICES_PATH", DEFAULT_VOICES_PATH),
            upstream_timeout_seconds,
        })
    }
}

/// Read an environment variable, falling back to `default` when unset.
fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}
