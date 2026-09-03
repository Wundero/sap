//! Gateway configuration loaded from `SapConfig` and env vars.

use sap_core::config::SapConfig;

/// HTTP gateway configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct GatewayConfig {
    /// Port to bind the HTTP server on.
    pub port: u16,
    /// Redis connection URL.
    pub redis_url: String,
    /// Shared volume path for audio file storage.
    pub shared_volume_path: String,
    /// Maximum seconds to hold an HTTP connection waiting for transcription completion.
    /// 0 means return 202 immediately without waiting.
    pub max_http_wait_seconds: u64,
    /// Allow webhook URLs targeting private/loopback addresses (dev/test only).
    /// Defaults to `false` in production.
    pub allow_private_webhook_urls: bool,
}

impl GatewayConfig {
    /// Load configuration from `sap.toml`, `SAP_`-prefixed env vars, and `PORT` env var.
    ///
    /// # Errors
    ///
    /// Returns an error if required configuration values cannot be loaded.
    pub fn load() -> anyhow::Result<Self> {
        let sap =
            SapConfig::load().map_err(|e| anyhow::anyhow!("failed to load SapConfig: {e}"))?;
        let port = std::env::var("PORT")
            .unwrap_or_else(|_| "3000".to_string())
            .parse::<u16>()
            .map_err(|e| anyhow::anyhow!("invalid PORT: {e}"))?;
        let allow_private_webhook_urls = std::env::var("SAP_ALLOW_PRIVATE_WEBHOOK_URLS")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        Ok(Self {
            port,
            redis_url: sap.redis_url,
            shared_volume_path: sap.shared_volume_path,
            max_http_wait_seconds: sap.max_http_wait_seconds,
            allow_private_webhook_urls,
        })
    }
}
