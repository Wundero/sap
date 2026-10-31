//! Live Gateway configuration loaded from `SapConfig`, `LIVE_`-prefixed env
//! vars, and `PORT`.

use figment::Figment;
use figment::providers::{Env, Format, Toml};
use sap_core::config::SapConfig;
use serde::Deserialize;

use crate::language_id::LidConfig;
use crate::model_router::ModelRouterConfig;
use crate::turn_detector::TurnDetectorConfig;

/// Cross-stream time-alignment strategy for multi-stream sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeAlignment {
    /// Anchor each track on its first-chunk server receive instant (default).
    #[default]
    ReceiveTime,
    /// Anchor on a client-supplied timestamp. The current frame format carries
    /// no client timestamp, so this degrades to [`TimeAlignment::ReceiveTime`];
    /// retained as a config seam for a future framing amendment.
    ClientTimestamp,
}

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
    /// Unclaimed-session retention sweep settings.
    #[serde(default)]
    pub reaper: ReaperConfig,
    /// Cross-stream time alignment strategy for multi-stream recordings.
    #[serde(default)]
    pub time_alignment: TimeAlignment,
}

/// Configuration for the unclaimed-session retention sweep.
#[derive(Debug, Clone, Deserialize)]
pub struct ReaperConfig {
    /// How long a closed but unsubmitted session lives before cleanup, in
    /// seconds. Validated to `[3600, 86400]` (1 hour to 24 hours).
    #[serde(default = "default_unclaimed_ttl_seconds")]
    pub unclaimed_session_ttl_seconds: u64,
    /// How often the reaper scans for expired sessions, in seconds.
    #[serde(default = "default_reaper_interval_seconds")]
    pub reaper_interval_seconds: u64,
}

fn default_unclaimed_ttl_seconds() -> u64 {
    3600
}

fn default_reaper_interval_seconds() -> u64 {
    300
}

impl Default for ReaperConfig {
    fn default() -> Self {
        Self {
            unclaimed_session_ttl_seconds: default_unclaimed_ttl_seconds(),
            reaper_interval_seconds: default_reaper_interval_seconds(),
        }
    }
}

impl ReaperConfig {
    /// Validate the retention TTL against the `[3600, 86400]` range.
    ///
    /// # Errors
    ///
    /// Returns a descriptive error when the TTL is out of range.
    pub fn validate(&self) -> Result<(), String> {
        let ttl = self.unclaimed_session_ttl_seconds;
        if !(3600..=86400).contains(&ttl) {
            return Err(format!(
                "reaper.unclaimed_session_ttl_seconds must be in [3600, 86400], got {ttl}"
            ));
        }
        Ok(())
    }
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
    /// Allow webhook URLs resolving to private/loopback addresses (SSRF guard).
    pub allow_private_webhook_urls: bool,
    /// Usage-metrics limits bounding caller-supplied external_id + metadata.
    pub usage_limits: sap_core::usage::UsageLimits,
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
        live.reaper.validate().map_err(anyhow::Error::msg)?;
        let allow_private_webhook_urls = std::env::var("SAP_ALLOW_PRIVATE_WEBHOOK_URLS")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let usage_limits = Figment::new()
            .merge(Toml::file("sap.toml"))
            .merge(Env::prefixed("SAP_").split("__"))
            .extract_inner::<sap_core::usage::UsageLimits>("usage")
            .unwrap_or_default();
        Ok(Self {
            port,
            redis_url: sap.redis_url,
            shared_volume_root: sap.shared_volume_path,
            live,
            allow_private_webhook_urls,
            usage_limits,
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

    #[test]
    fn reaper_config_defaults() {
        let reaper = ReaperConfig::default();
        assert_eq!(reaper.unclaimed_session_ttl_seconds, 3600);
        assert_eq!(reaper.reaper_interval_seconds, 300);
        assert!(reaper.validate().is_ok());
    }

    #[test]
    fn reaper_config_ttl_below_minimum_rejected() {
        let reaper = ReaperConfig {
            unclaimed_session_ttl_seconds: 3599,
            reaper_interval_seconds: 300,
        };
        assert!(reaper.validate().is_err());
    }

    #[test]
    fn reaper_config_ttl_above_maximum_rejected() {
        let reaper = ReaperConfig {
            unclaimed_session_ttl_seconds: 86401,
            reaper_interval_seconds: 300,
        };
        assert!(reaper.validate().is_err());
    }
}
