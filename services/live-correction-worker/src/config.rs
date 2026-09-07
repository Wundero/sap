//! Worker configuration and Redis session-config mirror types.
//!
//! The worker reads the same `SessionConfig` JSON that `live-gateway` persists
//! in the Redis hash `session:{session_id}` (field `config`). These types are
//! deserialize-only mirrors of that wire format.

use serde::Deserialize;

use sap_core::config::SapConfig;

use crate::types::TriggerMode;

/// Worker-level configuration.
#[derive(Debug, Clone)]
pub struct CorrectionWorkerConfig {
    /// Redis connection URL.
    pub redis_url: String,
    /// Default window lifetime in seconds (used when session config is absent).
    pub default_window_lifetime_seconds: f64,
    /// Default turn count (used when session config is absent).
    pub default_turn_count: u32,
    /// Path to the shared audio volume.
    pub audio_volume_path: String,
    /// asr-primary (vLLM) base URL.
    pub asr_primary_url: String,
}

impl CorrectionWorkerConfig {
    /// Load configuration from `SapConfig` and `CORRECTION_`-prefixed env vars.
    ///
    /// # Errors
    ///
    /// Returns an error when `SapConfig` cannot be loaded.
    pub fn load() -> anyhow::Result<Self> {
        let sap =
            SapConfig::load().map_err(|e| anyhow::anyhow!("failed to load SapConfig: {e}"))?;
        let default_window_lifetime_seconds =
            std::env::var("CORRECTION_DEFAULT_WINDOW_LIFETIME_SECONDS")
                .ok()
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(60.0);
        let default_turn_count = std::env::var("CORRECTION_DEFAULT_TURN_COUNT")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(10);
        Ok(Self {
            redis_url: sap.redis_url,
            default_window_lifetime_seconds,
            default_turn_count,
            audio_volume_path: sap.shared_volume_path,
            asr_primary_url: sap.asr_primary_url,
        })
    }
}

/// Full session configuration, mirroring `live-gateway`'s `SessionConfig`.
#[derive(Debug, Clone, Deserialize)]
pub struct SessionConfig {
    /// Rolling correction settings.
    pub rolling_correction: RollingCorrectionConfig,
    /// Progressive offline-quality delivery flag.
    pub progressive_offline_quality: bool,
}

/// Rolling correction settings, mirroring `live-gateway`'s wire format.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct RollingCorrectionConfig {
    /// Whether rolling correction is enabled.
    #[serde(default)]
    pub enabled: bool,
    /// The correction strategy.
    #[serde(default)]
    pub mode: Option<RollingCorrectionMode>,
    /// Sliding window seconds, for `window_lifetime` mode.
    #[serde(default)]
    pub window_lifetime_seconds: Option<u32>,
    /// Fixed turn count, for `turn_count` mode.
    #[serde(default)]
    pub turn_count: Option<u32>,
}

/// The rolling correction strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RollingCorrectionMode {
    /// Correct based on a sliding time window.
    WindowLifetime,
    /// Correct based on a fixed number of turns.
    TurnCount,
}

impl RollingCorrectionConfig {
    /// Resolve this config to a concrete [`TriggerMode`], or `None` when
    /// correction is disabled.
    ///
    /// `defaults` supplies fallback values when the mode parameter is absent.
    #[must_use]
    pub fn trigger_mode(&self, defaults: &CorrectionWorkerConfig) -> Option<TriggerMode> {
        if !self.enabled {
            return None;
        }
        match self.mode? {
            RollingCorrectionMode::WindowLifetime => Some(TriggerMode::WindowLifetime {
                window_lifetime_seconds: self
                    .window_lifetime_seconds
                    .map(f64::from)
                    .unwrap_or(defaults.default_window_lifetime_seconds),
            }),
            RollingCorrectionMode::TurnCount => Some(TriggerMode::TurnCount {
                turn_count: self.turn_count.unwrap_or(defaults.default_turn_count),
            }),
        }
    }
}

/// Load a session's config from the Redis hash `session:{session_id}`.
///
/// Returns `None` when the session hash or its `config` field is absent.
///
/// # Errors
///
/// Returns an error on a Redis failure or a malformed `config` JSON value.
pub async fn load_session_config(
    conn: &mut redis::aio::ConnectionManager,
    session_id: &str,
) -> anyhow::Result<Option<SessionConfig>> {
    let config_json: Option<String> = redis::cmd("HGET")
        .arg(format!("session:{session_id}"))
        .arg("config")
        .query_async(conn)
        .await?;
    config_json
        .map(|json| {
            serde_json::from_str::<SessionConfig>(&json)
                .map_err(|e| anyhow::anyhow!("invalid session config JSON: {e}"))
        })
        .transpose()
}

#[cfg(test)]
#[allow(clippy::wildcard_imports)]
mod tests {
    use super::*;

    fn defaults() -> CorrectionWorkerConfig {
        CorrectionWorkerConfig {
            redis_url: "redis://127.0.0.1:6379/".into(),
            default_window_lifetime_seconds: 60.0,
            default_turn_count: 10,
            audio_volume_path: "/data/audio".into(),
            asr_primary_url: "http://asr-primary:8000".into(),
        }
    }

    #[test]
    fn disabled_config_yields_none() {
        let cfg = RollingCorrectionConfig {
            enabled: false,
            mode: None,
            window_lifetime_seconds: None,
            turn_count: None,
        };
        assert!(cfg.trigger_mode(&defaults()).is_none());
    }

    #[test]
    fn window_lifetime_mode_resolves() {
        let cfg = RollingCorrectionConfig {
            enabled: true,
            mode: Some(RollingCorrectionMode::WindowLifetime),
            window_lifetime_seconds: Some(30),
            turn_count: None,
        };
        assert_eq!(
            cfg.trigger_mode(&defaults()),
            Some(TriggerMode::WindowLifetime {
                window_lifetime_seconds: 30.0
            })
        );
    }

    #[test]
    fn turn_count_mode_resolves() {
        let cfg = RollingCorrectionConfig {
            enabled: true,
            mode: Some(RollingCorrectionMode::TurnCount),
            window_lifetime_seconds: None,
            turn_count: Some(5),
        };
        assert_eq!(
            cfg.trigger_mode(&defaults()),
            Some(TriggerMode::TurnCount { turn_count: 5 })
        );
    }

    #[test]
    fn session_config_deserializes_gateway_json() {
        let json = serde_json::json!({
            "rolling_correction": {
                "enabled": true,
                "mode": "window_lifetime",
                "window_lifetime_seconds": 30
            },
            "progressive_offline_quality": false
        });
        let cfg: SessionConfig = serde_json::from_value(json).unwrap();
        assert!(cfg.rolling_correction.enabled);
        assert_eq!(
            cfg.rolling_correction.mode,
            Some(RollingCorrectionMode::WindowLifetime)
        );
        assert_eq!(cfg.rolling_correction.window_lifetime_seconds, Some(30));
        assert!(!cfg.progressive_offline_quality);
    }
}
