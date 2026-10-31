use figment::{
    Figment,
    providers::{Env, Format, Toml},
};
use serde::Deserialize;

/// Central configuration for the SAP audio pipeline.
///
/// Loaded from `sap.toml` and overridden by `SAP_`-prefixed environment variables.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct SapConfig {
    /// Redis connection URL. Required — no default.
    pub redis_url: String,
    /// PostgreSQL connection URL.
    #[serde(default = "default_postgres_url")]
    pub postgres_url: String,
    /// Path to the shared volume for audio files.
    #[serde(default = "default_shared_volume_path")]
    pub shared_volume_path: String,
    /// Max seconds to wait for an HTTP response.
    #[serde(default = "default_max_http_wait")]
    pub max_http_wait_seconds: u64,
    /// Agreement-score threshold below which a segment is escalated.
    #[serde(default = "default_escalation_threshold")]
    pub escalation_threshold: f64,
    /// Agreement-score threshold below which a segment is flagged for QA review.
    #[serde(default = "default_qa_flag_threshold")]
    pub qa_flag_threshold: f64,
    /// TTL in seconds for RAG cache entries.
    #[serde(default = "default_rag_cache_ttl")]
    pub rag_cache_ttl_seconds: u64,
    /// Base URL of the primary ASR model service.
    #[serde(default = "default_asr_primary_url")]
    pub asr_primary_url: String,
    /// Base URL of the secondary ASR model service used for escalation.
    #[serde(default = "default_asr_secondary_url")]
    pub asr_secondary_url: String,
    /// Base URL of the tertiary ASR model service (sherpa-onnx Parakeet-TDT)
    /// used for width=2 ROVER reconciliation.
    #[serde(default = "default_asr_tertiary_url")]
    pub asr_tertiary_url: String,
    /// Base URL of the diarization model service.
    #[serde(default = "default_diarization_url")]
    pub diarization_url: String,
    /// Usage-metrics limits bounding caller-supplied metadata + external ids.
    #[serde(default)]
    pub usage: UsageLimits,
}

/// Usage-metrics limits: bounds on caller-supplied usage metadata and
/// external identifiers that control flattening, sanitization, and storage.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct UsageLimits {
    /// Limits applied to the caller-supplied metadata JSON.
    #[serde(default)]
    pub metadata: MetadataLimits,
    /// Limits applied to the caller-supplied external identifier.
    #[serde(default)]
    pub external_id: ExternalIdLimits,
}

/// Limits applied to caller-supplied metadata JSON.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct MetadataLimits {
    /// Maximum nesting depth before remaining values are pruned/encoded.
    #[serde(default = "default_metadata_max_depth")]
    pub max_depth: usize,
    /// Maximum number of flattened attribute keys.
    #[serde(default = "default_metadata_max_keys")]
    pub max_keys: usize,
    /// Maximum character length of a flattened attribute value.
    #[serde(default = "default_metadata_max_value_length")]
    pub max_value_length: usize,
}

impl Default for MetadataLimits {
    fn default() -> Self {
        Self {
            max_depth: default_metadata_max_depth(),
            max_keys: default_metadata_max_keys(),
            max_value_length: default_metadata_max_value_length(),
        }
    }
}

/// Limits applied to the caller-supplied external identifier.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ExternalIdLimits {
    /// Maximum character length of the external identifier.
    #[serde(default = "default_external_id_max_length")]
    pub max_length: usize,
}

impl Default for ExternalIdLimits {
    fn default() -> Self {
        Self {
            max_length: default_external_id_max_length(),
        }
    }
}

fn default_metadata_max_depth() -> usize {
    8
}

fn default_metadata_max_keys() -> usize {
    64
}

fn default_metadata_max_value_length() -> usize {
    1024
}

fn default_external_id_max_length() -> usize {
    256
}

fn default_postgres_url() -> String {
    "postgres://sap:sap_dev@localhost:5432/sap".into()
}

fn default_shared_volume_path() -> String {
    "/tmp/sap-audio".into()
}

fn default_max_http_wait() -> u64 {
    120
}

fn default_escalation_threshold() -> f64 {
    0.05
}

fn default_qa_flag_threshold() -> f64 {
    0.70
}

fn default_rag_cache_ttl() -> u64 {
    3600
}

fn default_asr_primary_url() -> String {
    "http://127.0.0.1:8000".into()
}

fn default_asr_secondary_url() -> String {
    "http://127.0.0.1:8001".into()
}

fn default_asr_tertiary_url() -> String {
    "http://127.0.0.1:8002".into()
}

fn default_diarization_url() -> String {
    "http://127.0.0.1:8003".into()
}

impl SapConfig {
    /// Load configuration from `sap.toml` and `SAP_`-prefixed environment variables.
    ///
    /// # Errors
    ///
    /// Returns a `figment::Error` if the required values cannot be extracted.
    #[tracing::instrument]
    pub fn load() -> Result<Self, Box<figment::Error>> {
        Figment::new()
            .merge(Toml::file("sap.toml"))
            .merge(Env::prefixed("SAP_").split("__"))
            .extract()
            .map_err(Box::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults() {
        let cfg = SapConfig {
            redis_url: "redis://localhost:6379".into(),
            postgres_url: default_postgres_url(),
            shared_volume_path: default_shared_volume_path(),
            max_http_wait_seconds: default_max_http_wait(),
            escalation_threshold: default_escalation_threshold(),
            qa_flag_threshold: default_qa_flag_threshold(),
            rag_cache_ttl_seconds: default_rag_cache_ttl(),
            asr_primary_url: default_asr_primary_url(),
            asr_secondary_url: default_asr_secondary_url(),
            asr_tertiary_url: default_asr_tertiary_url(),
            diarization_url: default_diarization_url(),
            usage: UsageLimits::default(),
        };
        assert_eq!(cfg.redis_url, "redis://localhost:6379");
        assert_eq!(
            cfg.postgres_url,
            "postgres://sap:sap_dev@localhost:5432/sap"
        );
        assert_eq!(cfg.shared_volume_path, "/tmp/sap-audio");
        assert_eq!(cfg.max_http_wait_seconds, 120);
        assert!((cfg.escalation_threshold - 0.05).abs() < f64::EPSILON);
        assert!((cfg.qa_flag_threshold - 0.70).abs() < f64::EPSILON);
        assert_eq!(cfg.rag_cache_ttl_seconds, 3600);
        assert_eq!(cfg.asr_primary_url, "http://127.0.0.1:8000");
        assert_eq!(cfg.asr_secondary_url, "http://127.0.0.1:8001");
        assert_eq!(cfg.asr_tertiary_url, "http://127.0.0.1:8002");
        assert_eq!(cfg.diarization_url, "http://127.0.0.1:8003");
        assert_eq!(cfg.usage.metadata.max_depth, 8);
        assert_eq!(cfg.usage.metadata.max_keys, 64);
        assert_eq!(cfg.usage.metadata.max_value_length, 1024);
        assert_eq!(cfg.usage.external_id.max_length, 256);
    }

    #[test]
    fn config_full_override() {
        let cfg = SapConfig {
            redis_url: "redis://custom:6380".into(),
            postgres_url: "postgres://admin:secret@pg.example.com/sap_prod".into(),
            shared_volume_path: "/mnt/sap-audio".into(),
            max_http_wait_seconds: 300,
            escalation_threshold: 0.10,
            qa_flag_threshold: 0.50,
            rag_cache_ttl_seconds: 7200,
            asr_primary_url: "http://10.0.0.5:9000".into(),
            asr_secondary_url: "http://10.0.0.6:9001".into(),
            asr_tertiary_url: "http://10.0.0.7:9002".into(),
            diarization_url: "http://10.0.0.8:9003".into(),
            usage: UsageLimits::default(),
        };
        assert_eq!(cfg.redis_url, "redis://custom:6380");
        assert_eq!(
            cfg.postgres_url,
            "postgres://admin:secret@pg.example.com/sap_prod"
        );
        assert_eq!(cfg.shared_volume_path, "/mnt/sap-audio");
        assert_eq!(cfg.max_http_wait_seconds, 300);
        assert!((cfg.escalation_threshold - 0.10).abs() < f64::EPSILON);
        assert!((cfg.qa_flag_threshold - 0.50).abs() < f64::EPSILON);
        assert_eq!(cfg.rag_cache_ttl_seconds, 7200);
        assert_eq!(cfg.asr_primary_url, "http://10.0.0.5:9000");
        assert_eq!(cfg.asr_secondary_url, "http://10.0.0.6:9001");
        assert_eq!(cfg.asr_tertiary_url, "http://10.0.0.7:9002");
        assert_eq!(cfg.diarization_url, "http://10.0.0.8:9003");
    }
}
