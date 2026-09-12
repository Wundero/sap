//! Voice Agent Gateway configuration.
//!
//! Loaded from [`SapConfig`] (for `redis_url`), `VOICE_AGENT__`-prefixed
//! environment variables (for the tunable defaults), and the plain `PORT`,
//! `LIVE_GATEWAY_URL`, `TTS_GATEWAY_URL`, and `PUBLIC_BASE_URL` variables.

use figment::Figment;
use figment::providers::Env;
use sap_core::config::SapConfig;
use serde::Deserialize;

/// Default HTTP port the voice-agent gateway binds on.
const DEFAULT_PORT: u16 = 8091;
/// Default base URL of the live gateway this service wraps.
const DEFAULT_LIVE_GATEWAY_URL: &str = "http://localhost:8090";
/// Default base URL of the TTS gateway used for agent-audio cancellation.
const DEFAULT_TTS_GATEWAY_URL: &str = "http://localhost:3120";
/// Default public WebSocket base URL advertised to clients/admin.
const DEFAULT_PUBLIC_BASE_URL: &str = "ws://localhost:8091";

fn default_wake_phrase_tolerance() -> f64 {
    0.3
}

fn default_end_of_thought_silence_seconds() -> f64 {
    8.0
}

fn default_barge_in_auto_cancel() -> bool {
    true
}

/// `VOICE_AGENT__`-prefixed tunable defaults.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
struct VoiceAgentEnv {
    /// Default wake-phrase fuzzy-match tolerance (fraction of phrase length).
    #[serde(default = "default_wake_phrase_tolerance")]
    default_wake_phrase_tolerance: f64,
    /// Default end-of-thought silence threshold, in seconds.
    #[serde(default = "default_end_of_thought_silence_seconds")]
    default_end_of_thought_silence_seconds: f64,
    /// Default for proactive TTS cancellation on barge-in.
    #[serde(default = "default_barge_in_auto_cancel")]
    barge_in_auto_cancel_default: bool,
}

impl Default for VoiceAgentEnv {
    fn default() -> Self {
        Self {
            default_wake_phrase_tolerance: default_wake_phrase_tolerance(),
            default_end_of_thought_silence_seconds: default_end_of_thought_silence_seconds(),
            barge_in_auto_cancel_default: default_barge_in_auto_cancel(),
        }
    }
}

/// Voice Agent Gateway service configuration.
#[derive(Debug, Clone)]
pub struct VoiceAgentConfig {
    /// Port to bind the HTTP server on.
    pub port: u16,
    /// Redis connection URL.
    pub redis_url: String,
    /// HTTP base URL of the live gateway (e.g. `http://live-gateway:8090`).
    pub live_gateway_url: String,
    /// HTTP base URL of the TTS gateway (e.g. `http://tts-gateway:3120`).
    pub tts_gateway_url: String,
    /// Public WebSocket base URL (e.g. `wss://api.example.com`).
    pub public_base_url: String,
    /// Default wake-phrase fuzzy-match tolerance (fraction of phrase length).
    pub default_wake_phrase_tolerance: f64,
    /// Default end-of-thought silence threshold, in seconds.
    pub default_end_of_thought_silence_seconds: f64,
    /// Default for proactive TTS cancellation on barge-in.
    pub barge_in_auto_cancel_default: bool,
}

impl VoiceAgentConfig {
    /// Load configuration from [`SapConfig`], `VOICE_AGENT__`-prefixed env
    /// vars, and the plain `PORT`/`LIVE_GATEWAY_URL`/`TTS_GATEWAY_URL`/
    /// `PUBLIC_BASE_URL` variables.
    ///
    /// The Redis URL falls back to `redis://127.0.0.1:6379/` when [`SapConfig`]
    /// cannot be loaded (matching local test ergonomics).
    ///
    /// # Errors
    ///
    /// Returns an error when a numeric environment variable fails to parse or
    /// the `VOICE_AGENT__`-prefixed section is malformed.
    pub fn load() -> anyhow::Result<Self> {
        let redis_url = SapConfig::load()
            .map(|sap| sap.redis_url)
            .unwrap_or_else(|_| "redis://127.0.0.1:6379/".to_string());
        let port = std::env::var("PORT")
            .map(|v| {
                v.parse::<u16>()
                    .map_err(|e| anyhow::anyhow!("invalid PORT: {e}"))
            })
            .unwrap_or(Ok(DEFAULT_PORT))?;
        let env = Figment::new()
            .merge(Env::prefixed("VOICE_AGENT__").split("__"))
            .extract::<VoiceAgentEnv>()
            .map_err(|e| anyhow::anyhow!("invalid VOICE_AGENT_ config: {e}"))?;
        Ok(Self {
            port,
            redis_url,
            live_gateway_url: env_or("LIVE_GATEWAY_URL", DEFAULT_LIVE_GATEWAY_URL),
            tts_gateway_url: env_or("TTS_GATEWAY_URL", DEFAULT_TTS_GATEWAY_URL),
            public_base_url: env_or("PUBLIC_BASE_URL", DEFAULT_PUBLIC_BASE_URL),
            default_wake_phrase_tolerance: env.default_wake_phrase_tolerance,
            default_end_of_thought_silence_seconds: env.default_end_of_thought_silence_seconds,
            barge_in_auto_cancel_default: env.barge_in_auto_cancel_default,
        })
    }
}

impl Default for VoiceAgentConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            redis_url: "redis://127.0.0.1:6379/".to_string(),
            live_gateway_url: DEFAULT_LIVE_GATEWAY_URL.to_string(),
            tts_gateway_url: DEFAULT_TTS_GATEWAY_URL.to_string(),
            public_base_url: DEFAULT_PUBLIC_BASE_URL.to_string(),
            default_wake_phrase_tolerance: default_wake_phrase_tolerance(),
            default_end_of_thought_silence_seconds: default_end_of_thought_silence_seconds(),
            barge_in_auto_cancel_default: default_barge_in_auto_cancel(),
        }
    }
}

/// Read an environment variable, falling back to `default` when unset.
fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_documented_conservative_values() {
        let config = VoiceAgentConfig::default();
        assert_eq!(config.port, 8091);
        assert_eq!(config.redis_url, "redis://127.0.0.1:6379/");
        assert_eq!(config.live_gateway_url, "http://localhost:8090");
        assert_eq!(config.tts_gateway_url, "http://localhost:3120");
        assert_eq!(config.public_base_url, "ws://localhost:8091");
        assert!((config.default_wake_phrase_tolerance - 0.3).abs() < f64::EPSILON);
        assert!((config.default_end_of_thought_silence_seconds - 8.0).abs() < f64::EPSILON);
        assert!(config.barge_in_auto_cancel_default);
    }

    #[test]
    fn env_defaults_match_config_defaults() {
        let env = VoiceAgentEnv::default();
        assert!((env.default_wake_phrase_tolerance - 0.3).abs() < f64::EPSILON);
        assert!((env.default_end_of_thought_silence_seconds - 8.0).abs() < f64::EPSILON);
        assert!(env.barge_in_auto_cancel_default);
    }
}
