//! Live Gateway configuration loaded from `SapConfig`, `LIVE_`-prefixed env
//! vars, and `PORT`.

use figment::Figment;
use figment::providers::Env;
use sap_core::config::SapConfig;
use serde::Deserialize;

use crate::language_id::LidConfig;
use crate::model_router::ModelRouterConfig;
use crate::turn_detector::TurnDetectorConfig;

/// Live ASR subsystem configuration (turn detection, LID, model routing).
///
/// All fields default when `LIVE_*` env vars are absent, so the gateway starts
/// with graceful degradation (no LID → all turns route to the fallback model).
#[derive(Debug, Clone, Deserialize, Default)]
pub struct LiveConfig {
    /// Turn detection settings.
    #[serde(default)]
    pub turn_detector: TurnDetectorConfig,
    /// Language identification settings.
    #[serde(default)]
    pub lid: LidConfig,
    /// Model routing settings.
    #[serde(default)]
    pub model_router: ModelRouterConfig,
}

/// Live Gateway service configuration.
#[derive(Debug, Clone)]
pub struct LiveGatewayConfig {
    /// Port to bind the HTTP server on.
    pub port: u16,
    /// Redis connection URL.
    pub redis_url: String,
    /// Root directory for shared-volume audio recordings.
    pub shared_volume_root: String,
    /// Live ASR subsystem configuration.
    pub live: LiveConfig,
}

impl LiveGatewayConfig {
    /// Load configuration from `sap.toml`, `SAP_`/`LIVE_`-prefixed env vars, and `PORT`.
    ///
    /// # Errors
    ///
    /// Returns an error if required configuration values cannot be loaded.
    pub fn load() -> anyhow::Result<Self> {
        let sap =
            SapConfig::load().map_err(|e| anyhow::anyhow!("failed to load SapConfig: {e}"))?;
        let port = std::env::var("PORT")
            .unwrap_or_else(|_| "3100".to_string())
            .parse::<u16>()
            .map_err(|e| anyhow::anyhow!("invalid PORT: {e}"))?;
        let live = Figment::new()
            .merge(Env::prefixed("LIVE__").split("__"))
            .extract::<LiveConfig>()
            .map_err(|e| anyhow::anyhow!("invalid LIVE_ config: {e}"))?;
        Ok(Self {
            port,
            redis_url: sap.redis_url,
            shared_volume_root: sap.shared_volume_path,
            live,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extract_live() -> LiveConfig {
        Figment::new()
            .merge(Env::prefixed("LIVE__").split("__"))
            .extract::<LiveConfig>()
            .unwrap()
    }

    #[test]
    fn live_env_nesting_maps_double_underscores_to_fields() {
        use std::sync::Once;
        static SET: Once = Once::new();
        SET.call_once(|| {
            #[allow(unsafe_code)]
            unsafe {
                std::env::set_var("LIVE__TURN_DETECTOR__SILENCE_THRESHOLD_MS", "400");
                std::env::set_var("LIVE__LID__MIN_CONFIDENCE", "0.7");
                std::env::set_var("LIVE__MODEL_ROUTER__FALLBACK_URL", "ws://fb/stream");
                std::env::set_var("LIVE__MODEL_ROUTER__FAST_LANGUAGES__EN", "ws://en/stream");
            }
        });

        let live = extract_live();
        assert_eq!(live.turn_detector.silence_threshold_ms, 400);
        assert!((live.lid.min_confidence - 0.7).abs() < f32::EPSILON);
        assert_eq!(live.model_router.fallback_url, "ws://fb/stream");
        assert_eq!(
            live.model_router
                .fast_languages
                .get("en")
                .map(String::as_str),
            Some("ws://en/stream")
        );
    }

    #[test]
    fn live_config_defaults_when_env_absent() {
        let live = LiveConfig::default();
        assert_eq!(live.turn_detector.silence_threshold_ms, 800);
        assert_eq!(live.lid.min_confidence, 0.5);
        assert!(live.model_router.fast_languages.is_empty());
    }
}
