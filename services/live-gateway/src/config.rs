//! Live Gateway configuration loaded from `SapConfig` and env vars.

use sap_core::config::SapConfig;

/// Live Gateway service configuration.
#[derive(Debug, Clone)]
pub struct LiveGatewayConfig {
    /// Port to bind the HTTP server on.
    pub port: u16,
    /// Redis connection URL.
    pub redis_url: String,
    /// Root directory for shared-volume audio recordings.
    pub shared_volume_root: String,
}

impl LiveGatewayConfig {
    /// Load configuration from `sap.toml`, `SAP_`-prefixed env vars, and `PORT`.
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
        Ok(Self {
            port,
            redis_url: sap.redis_url,
            shared_volume_root: sap.shared_volume_path,
        })
    }
}
