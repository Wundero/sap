//! Session domain types: request DTOs, configuration, and record shapes.
//!
//! Re-exports [`SessionId`] and [`SessionState`] from `sap-live-core` so the
//! rest of the crate uses a single canonical definition.

use serde::{Deserialize, Serialize};

use sap_core::usage::UsageContext;

pub use sap_live_core::types::{SessionId, SessionState};

/// Configuration for rolling correction, validated at session creation.
///
/// Mode parameters are mutually exclusive; see [`RollingCorrectionConfig::validate`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub struct RollingCorrectionConfig {
    /// Whether rolling correction is enabled.
    pub enabled: bool,
    /// The correction strategy, required when `enabled` is `true`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<RollingCorrectionMode>,
    /// Sliding time window in seconds, for `window_lifetime` mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_lifetime_seconds: Option<u32>,
    /// Fixed turn count, for `turn_count` mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_count: Option<u32>,
}

/// The strategy used for rolling correction.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RollingCorrectionMode {
    /// Correct based on a sliding time window.
    WindowLifetime,
    /// Correct based on a fixed number of turns.
    TurnCount,
}

impl RollingCorrectionConfig {
    /// Validate the configuration per PRD §12.1 constraints.
    ///
    /// When disabled, always valid. When enabled, `mode` is required; the
    /// `window_lifetime` mode requires `window_lifetime_seconds` in `[15, 900]`
    /// and forbids `turn_count`; the `turn_count` mode requires `turn_count`
    /// in `[5, 50]` and forbids `window_lifetime_seconds`.
    ///
    /// # Errors
    ///
    /// Returns a descriptive error string when the configuration is invalid.
    pub fn validate(&self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let mode = self
            .mode
            .as_ref()
            .ok_or_else(|| "rolling_correction.mode is required when enabled=true".to_string())?;
        match mode {
            RollingCorrectionMode::WindowLifetime => {
                if self.turn_count.is_some() {
                    return Err(
                        "rolling_correction: window_lifetime and turn_count are mutually exclusive"
                            .to_string(),
                    );
                }
                let window = self.window_lifetime_seconds.ok_or_else(|| {
                    "rolling_correction.window_lifetime_seconds is required for window_lifetime mode"
                        .to_string()
                })?;
                if !(15..=900).contains(&window) {
                    return Err(format!(
                        "rolling_correction.window_lifetime_seconds must be in [15, 900], got {window}"
                    ));
                }
            }
            RollingCorrectionMode::TurnCount => {
                if self.window_lifetime_seconds.is_some() {
                    return Err(
                        "rolling_correction: window_lifetime and turn_count are mutually exclusive"
                            .to_string(),
                    );
                }
                let count = self.turn_count.ok_or_else(|| {
                    "rolling_correction.turn_count is required for turn_count mode".to_string()
                })?;
                if !(5..=50).contains(&count) {
                    return Err(format!(
                        "rolling_correction.turn_count must be in [5, 50], got {count}"
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Full session configuration stored in Redis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionConfig {
    /// Rolling correction settings.
    pub rolling_correction: RollingCorrectionConfig,
    /// Whether progressive offline-quality delivery is enabled.
    pub progressive_offline_quality: bool,
    /// Caller-supplied usage grouping context (external_id + metadata), carried
    /// into the session usage event and the async handoff.
    #[serde(default)]
    pub usage_context: UsageContext,
}

/// Redis hash representation of a live session (key: `session:{session_id}`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    /// Session identifier.
    pub session_id: SessionId,
    /// Current lifecycle state.
    pub state: SessionState,
    /// Creation timestamp (UTC).
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Lowercase hex SHA-256 of the access token.
    pub access_token_hash: String,
    /// Session configuration.
    pub config: SessionConfig,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(seconds: u32) -> RollingCorrectionConfig {
        RollingCorrectionConfig {
            enabled: true,
            mode: Some(RollingCorrectionMode::WindowLifetime),
            window_lifetime_seconds: Some(seconds),
            turn_count: None,
        }
    }

    fn turns(count: u32) -> RollingCorrectionConfig {
        RollingCorrectionConfig {
            enabled: true,
            mode: Some(RollingCorrectionMode::TurnCount),
            window_lifetime_seconds: None,
            turn_count: Some(count),
        }
    }

    #[test]
    fn validate_disabled_default_is_ok() {
        assert!(RollingCorrectionConfig::default().validate().is_ok());
    }

    #[test]
    fn validate_window_lifetime_valid() {
        assert!(window(30).validate().is_ok());
    }

    #[test]
    fn validate_window_lifetime_with_turn_count_is_err() {
        let cfg = RollingCorrectionConfig {
            enabled: true,
            mode: Some(RollingCorrectionMode::WindowLifetime),
            window_lifetime_seconds: Some(30),
            turn_count: Some(10),
        };
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn validate_window_below_15_is_err() {
        assert!(window(14).validate().is_err());
    }

    #[test]
    fn validate_window_above_900_is_err() {
        assert!(window(901).validate().is_err());
    }

    #[test]
    fn validate_turn_below_5_is_err() {
        assert!(turns(4).validate().is_err());
    }

    #[test]
    fn validate_turn_above_50_is_err() {
        assert!(turns(51).validate().is_err());
    }

    #[test]
    fn validate_turn_count_missing_is_err() {
        let cfg = RollingCorrectionConfig {
            enabled: true,
            mode: Some(RollingCorrectionMode::TurnCount),
            window_lifetime_seconds: None,
            turn_count: None,
        };
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn validate_missing_mode_when_enabled_is_err() {
        let cfg = RollingCorrectionConfig {
            enabled: true,
            mode: None,
            window_lifetime_seconds: None,
            turn_count: None,
        };
        assert!(cfg.validate().is_err());
    }
}
