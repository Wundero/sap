//! Versioned runtime settings validation, propagation, and TOML export.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use sap_processing::{
    ComplianceLevel, ConfidenceConfig, DeploymentCompliance, EchoConfig, LoudnessConfig,
    PipelineSpec, ValidatedPipeline,
};
use sap_store::{SettingsAlertRecord, SettingsNodeRecord, Store, StoreError};
use serde_json::{Map, Value, json};
use tokio::sync::RwLock;

use crate::api::AppState;
use crate::config::Config;
use crate::model_pipeline::ModelPipelineRuntime;

/// Maximum delay between database changes and a node applying them.
pub const PROPAGATION_BOUND_SECONDS: u64 = 10;
/// Settings watcher poll interval.
pub const PROPAGATION_POLL_SECONDS: u64 = 5;

/// Registry entry for one runtime-adjustable setting.
#[derive(Debug, Clone, Copy)]
pub struct SettingKey {
    /// Dotted setting path.
    pub path: &'static str,
    /// Human-readable description.
    pub description: &'static str,
}

/// Clean registry of runtime-adjustable setting paths.
///
/// Later email, spending, and pricing slices add keys here when their runtime
/// behavior lands. File/environment-only settings are intentionally absent.
pub const REGISTRY: &[SettingKey] = &[
    SettingKey {
        path: "pipeline.asr",
        description: "Ordered ASR model slots with ROVER weights and sidecar URLs",
    },
    SettingKey {
        path: "pipeline.diarization",
        description: "Diarization model or sub-stage model configuration",
    },
    SettingKey {
        path: "pipeline.shadow",
        description: "Shadow evaluation ASR slots",
    },
    SettingKey {
        path: "pipeline.alignment",
        description: "Optional forced word alignment stages",
    },
    SettingKey {
        path: "worker.qa_flag_threshold",
        description: "Default review threshold in [0, 1]",
    },
    SettingKey {
        path: "worker.asr_window_ms",
        description: "Maximum transcription segment window in milliseconds",
    },
    SettingKey {
        path: "worker.confidence",
        description: "Per-model confidence calibration and review thresholds",
    },
    SettingKey {
        path: "worker.second_check",
        description: "Loudness second-check thresholds",
    },
    SettingKey {
        path: "worker.echo",
        description: "Two-track echo detection thresholds",
    },
    SettingKey {
        path: "worker.filter_invented_text",
        description: "Toggle invented model text filters",
    },
    SettingKey {
        path: "worker.concurrency",
        description: "Number of worker slots per process (1..=64)",
    },
    SettingKey {
        path: "worker.rolling_correction_concurrency",
        description: "Number of rolling-correction slots per process (1..=64)",
    },
    SettingKey {
        path: "retention.seconds",
        description: "Recording, transcript, and finished job retention in seconds (0 disables pruning)",
    },
    SettingKey {
        path: "retention.conversations_seconds",
        description: "Stopped conversation retention in seconds (0 disables pruning)",
    },
    SettingKey {
        path: "retention.speech_requests_seconds",
        description: "Speech request retention in seconds (0 disables pruning)",
    },
    SettingKey {
        path: "retention.speaker_samples_seconds",
        description: "Speaker sample retention in seconds (0 disables pruning)",
    },
    SettingKey {
        path: "retention.usage_detail_seconds",
        description: "Usage detail retention in seconds (0 keeps detail)",
    },
    SettingKey {
        path: "retention.usage_rollup_seconds",
        description: "Usage rollup retention in seconds (0 keeps rollups)",
    },
    SettingKey {
        path: "audit.retention_seconds",
        description: "Model and admin audit retention in seconds (0 disables pruning)",
    },
    SettingKey {
        path: "compliance.default_level",
        description: "Deployment default compliance level",
    },
    SettingKey {
        path: "compliance.loosest_level",
        description: "Hard ceiling for session compliance",
    },
    SettingKey {
        path: "compliance.require_override_reason",
        description: "Require a reason when loosening session compliance",
    },
    SettingKey {
        path: "tenants.default_limits",
        description: "Deployment-wide quota defaults for new tenants",
    },
    SettingKey {
        path: "reporting.dollars_enabled",
        description: "Whether tenant reporting endpoints may return dollar amounts",
    },
    SettingKey {
        path: "signup.mode",
        description: "Tenant sign-up mode: invite, approval, open, or closed",
    },
    SettingKey {
        path: "signup.open_limits",
        description: "Low quota limits applied to open-mode sign-ups",
    },
    SettingKey {
        path: "signup.open_spend_limit_usd",
        description: "Optional admin spend limit applied to open-mode sign-ups",
    },
    SettingKey {
        path: "signup.open_cap",
        description: "Maximum number of open-mode tenants that may be created",
    },
    SettingKey {
        path: "signup.rate_limit_per_hour",
        description: "Sign-up requests allowed per source address per hour",
    },
    SettingKey {
        path: "signup.address_rate_limit_per_hour",
        description: "Sign-up requests allowed per email address per hour",
    },
    SettingKey {
        path: "signup.deployment_rate_limit_per_hour",
        description: "Sign-up requests allowed deployment-wide per hour",
    },
    SettingKey {
        path: "signup.invite_ttl_seconds",
        description: "Default admin invite lifetime in seconds",
    },
    SettingKey {
        path: "signup.admin_webhook_url",
        description: "Optional webhook URL notified of new sign-ups",
    },
];

const SECRET_SETTING_MARKERS: &[&str] = &[
    "database",
    "database_url",
    "bind",
    "listen",
    "auth",
    "oidc",
    "encryption",
    "secret",
    "password",
    "api_key",
    "access_key",
    "session_token",
    "token",
    "credential",
    "smtp",
    "cluster.secret",
    "cluster.key",
    "models.s3",
    "speaker_sources",
    "destinations",
];

/// One previewed setting change.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct SettingChange {
    /// Dotted setting path.
    pub key: String,
    /// Value before the change.
    pub before: Value,
    /// Value after the change.
    pub after: Value,
    /// Whether the deployment file locks this setting.
    pub locked: bool,
}

/// Dangerous-change flags requiring stronger permission.
#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct DangerousChange {
    /// The change loosens compliance defaults, ceiling, or reason policy.
    pub loosens_compliance: bool,
    /// The change shortens the audit retention period.
    pub shortens_audit_retention: bool,
}

impl DangerousChange {
    /// Returns whether either dangerous flag is set.
    #[must_use]
    pub const fn any(self) -> bool {
        self.loosens_compliance || self.shortens_audit_retention
    }
}

/// Result of validating a candidate settings document.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct ValidationOutcome {
    /// Whether the candidate is valid.
    pub valid: bool,
    /// Validation errors.
    pub errors: Vec<String>,
    /// Non-fatal warnings.
    pub warnings: Vec<String>,
    /// Effective changes from the previous document.
    pub changes: Vec<SettingChange>,
    /// Dangerous changes requiring full admin access and a reason.
    pub dangerous: DangerousChange,
}

/// Process-local applied settings and node reporting state.
struct Inner {
    base: RwLock<Option<Value>>,
    locked: RwLock<Vec<String>>,
    current: RwLock<Option<AppliedSettings>>,
    node_id: RwLock<String>,
    role: RwLock<String>,
    pipeline: RwLock<Option<Arc<ModelPipelineRuntime>>>,
    last_failed_version: RwLock<Option<i64>>,
    last_error: RwLock<Option<String>>,
}

#[derive(Clone)]
struct AppliedSettings {
    version: i64,
    document: Value,
}

/// Handle shared by API state, workers, and the settings watcher.
#[derive(Clone, Default)]
pub struct SettingsRuntime {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for SettingsRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SettingsRuntime")
    }
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            base: RwLock::new(None),
            locked: RwLock::new(Vec::new()),
            current: RwLock::new(None),
            node_id: RwLock::new(String::new()),
            role: RwLock::new("api+worker".into()),
            pipeline: RwLock::new(None),
            last_failed_version: RwLock::new(None),
            last_error: RwLock::new(None),
        }
    }
}

impl SettingsRuntime {
    /// Creates a runtime initialized from deployment TOML configuration.
    #[must_use]
    pub fn from_config(config: &Config, pipeline: Option<Arc<ModelPipelineRuntime>>) -> Self {
        let base = base_document_from_config(config);
        let node_id = std::env::var("SAP_NODE_ID")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| {
                if config.api && !config.worker {
                    format!("api-{}", std::process::id())
                } else {
                    config.worker_id.clone()
                }
            });
        let role = match (config.api, config.worker) {
            (true, true) => "api+worker",
            (true, false) => "api",
            (false, true) => "worker",
            (false, false) => "api",
        };
        let runtime = Self {
            inner: Arc::new(Inner::default()),
        };
        if let Ok(mut base_lock) = runtime.inner.base.try_write() {
            *base_lock = Some(base);
        }
        if let Ok(mut locked) = runtime.inner.locked.try_write() {
            *locked = config.settings_locked.clone();
        }
        if let Ok(mut node_id_lock) = runtime.inner.node_id.try_write() {
            *node_id_lock = node_id;
        }
        if let Ok(mut role_lock) = runtime.inner.role.try_write() {
            *role_lock = role.into();
        }
        if let Ok(mut pipeline_lock) = runtime.inner.pipeline.try_write() {
            *pipeline_lock = pipeline;
        }
        runtime
    }

    /// Creates a runtime with explicit base settings and locks for tests or external nodes.
    #[must_use]
    pub fn new(
        node_id: &str,
        role: &str,
        base: Value,
        locked: Vec<String>,
        pipeline: Option<Arc<ModelPipelineRuntime>>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                base: RwLock::new(Some(base)),
                locked: RwLock::new(locked),
                current: RwLock::new(None),
                node_id: RwLock::new(node_id.to_owned()),
                role: RwLock::new(role.to_owned()),
                pipeline: RwLock::new(pipeline),
                last_failed_version: RwLock::new(None),
                last_error: RwLock::new(None),
            }),
        }
    }

    /// Initializes base settings lazily for test states that did not build from `Config`.
    pub async fn ensure_initialized(&self, state: &AppState) {
        if self.inner.base.read().await.is_some() {
            return;
        }
        let base = base_document_from_state(state).await;
        *self.inner.base.write().await = Some(base);
        if self.inner.node_id.read().await.is_empty() {
            *self.inner.node_id.write().await = format!("api-{}", std::process::id());
        }
        if self.inner.pipeline.read().await.is_none() {
            *self.inner.pipeline.write().await = state.pipeline.clone();
        }
    }

    /// Returns the base TOML-derived document, if initialized.
    pub async fn base(&self) -> Option<Value> {
        self.inner.base.read().await.clone()
    }

    /// Returns the locked setting prefixes.
    pub async fn locked(&self) -> Vec<String> {
        self.inner.locked.read().await.clone()
    }

    /// Returns the currently applied version, where 0 denotes TOML configuration.
    pub async fn applied_version(&self) -> i64 {
        self.inner
            .current
            .read()
            .await
            .as_ref()
            .map_or(0, |applied| applied.version)
    }

    /// Returns the current effective settings document.
    pub async fn effective_document(&self) -> Value {
        if let Some(current) = self.inner.current.read().await.as_ref() {
            return current.document.clone();
        }
        self.inner.base.read().await.clone().unwrap_or_default()
    }

    /// Returns the effective document or initializes from state values.
    pub async fn effective_document_for(&self, state: &AppState) -> Value {
        self.ensure_initialized(state).await;
        self.effective_document().await
    }

    /// Returns the node identity and role.
    pub async fn node_identity(&self) -> (String, String) {
        let node_id = self.inner.node_id.read().await.clone();
        let role = self.inner.role.read().await.clone();
        (
            if node_id.is_empty() {
                format!("node-{}", std::process::id())
            } else {
                node_id
            },
            if role.is_empty() {
                "api+worker".into()
            } else {
                role
            },
        )
    }

    fn locked_by(locked: &[String], key: &str) -> bool {
        locked
            .iter()
            .any(|entry| key == entry || key.starts_with(&format!("{entry}.")))
    }

    /// Returns whether a deployment file locks `key`.
    pub async fn is_locked(&self, key: &str) -> bool {
        let locked = self.inner.locked.read().await;
        Self::locked_by(&locked, key)
    }

    fn effective_compliance(&self, document: &Value) -> Option<DeploymentCompliance> {
        let default_level = document
            .get("compliance.default_level")
            .and_then(Value::as_str)
            .and_then(|value| ComplianceLevel::parse(value).ok())?;
        let loosest_level = document
            .get("compliance.loosest_level")
            .and_then(Value::as_str)
            .and_then(|value| ComplianceLevel::parse(value).ok())?;
        let require_override_reason = document
            .get("compliance.require_override_reason")
            .and_then(Value::as_bool)?;
        Some(DeploymentCompliance {
            default_level,
            loosest_level,
            require_override_reason,
        })
    }

    /// Returns effective deployment compliance, falling back when uninitialized.
    pub async fn compliance(&self, fallback: DeploymentCompliance) -> DeploymentCompliance {
        let document = if let Some(current) = self.inner.current.read().await.as_ref() {
            current.document.clone()
        } else if let Some(base) = self.inner.base.read().await.as_ref() {
            base.clone()
        } else {
            return fallback;
        };
        self.effective_compliance(&document).unwrap_or(fallback)
    }

    /// Returns effective default compliance requirements, falling back when uninitialized.
    pub async fn default_requirements(
        &self,
        fallback: sap_processing::ComplianceRequirements,
    ) -> sap_processing::ComplianceRequirements {
        let Some(document) = self.current_or_base().await else {
            return fallback;
        };
        self.effective_compliance(&document)
            .map_or(fallback, |compliance| compliance.default_requirements())
    }

    /// Returns the effective invented-text filter flag.
    pub async fn filter_invented_text(&self, fallback: bool) -> bool {
        let document = self.current_or_base().await;
        document
            .as_ref()
            .and_then(|doc| doc.get("worker.filter_invented_text"))
            .and_then(Value::as_bool)
            .unwrap_or(fallback)
    }

    /// Returns effective loudness second-check thresholds.
    pub async fn second_check(&self, fallback: LoudnessConfig) -> LoudnessConfig {
        let document = self.current_or_base().await;
        document
            .as_ref()
            .and_then(|doc| doc.get("worker.second_check"))
            .and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or(fallback)
    }

    /// Returns the effective QA review threshold.
    pub async fn qa_flag_threshold(&self, fallback: f64) -> f64 {
        let document = self.current_or_base().await;
        document
            .as_ref()
            .and_then(|doc| doc.get("worker.qa_flag_threshold"))
            .and_then(Value::as_f64)
            .unwrap_or(fallback)
    }

    /// Returns effective echo thresholds.
    pub async fn echo_config(&self, fallback: EchoConfig) -> EchoConfig {
        let document = self.current_or_base().await;
        document
            .as_ref()
            .and_then(|doc| doc.get("worker.echo"))
            .and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or(fallback)
    }

    /// Returns effective content retention seconds.
    pub async fn retention_seconds(&self, fallback: u64) -> u64 {
        self.retention_key_seconds("retention.seconds", fallback)
            .await
    }

    /// Returns an effective retention setting in seconds for a dotted key.
    pub async fn retention_key_seconds(&self, key: &str, fallback: u64) -> u64 {
        let document = self.current_or_base().await;
        document
            .as_ref()
            .and_then(|doc| doc.get(key))
            .and_then(Value::as_u64)
            .unwrap_or(fallback)
    }

    /// Returns effective model audit retention seconds.
    pub async fn audit_retention_seconds(&self, fallback: u64) -> u64 {
        let document = self.current_or_base().await;
        document
            .as_ref()
            .and_then(|doc| doc.get("audit.retention_seconds"))
            .and_then(Value::as_u64)
            .unwrap_or(fallback)
    }

    /// Returns whether tenant reporting may return dollar amounts.
    pub async fn dollars_enabled(&self, fallback: bool) -> bool {
        let document = self.current_or_base().await;
        document
            .as_ref()
            .and_then(|doc| doc.get("reporting.dollars_enabled"))
            .and_then(Value::as_bool)
            .unwrap_or(fallback)
    }

    /// Returns the effective deployment sign-up configuration.
    pub async fn signup_config(&self) -> crate::config::SignupConfig {
        let document = self.current_or_base().await.unwrap_or(Value::Null);
        crate::config::SignupConfig::from_document(&document)
    }

    /// Returns effective worker concurrency.
    pub async fn worker_concurrency(&self, fallback: usize) -> usize {
        let document = self.current_or_base().await;
        document
            .as_ref()
            .and_then(|doc| doc.get("worker.concurrency"))
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .filter(|value| *value > 0)
            .unwrap_or(fallback)
    }

    /// Returns effective rolling-correction concurrency.
    pub async fn rolling_correction_concurrency(&self, fallback: usize) -> usize {
        let document = self.current_or_base().await;
        document
            .as_ref()
            .and_then(|doc| doc.get("worker.rolling_correction_concurrency"))
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .filter(|value| *value > 0)
            .unwrap_or(fallback)
    }

    async fn current_or_base(&self) -> Option<Value> {
        if let Some(current) = self.inner.current.read().await.as_ref() {
            return Some(current.document.clone());
        }
        self.inner.base.read().await.clone()
    }

    fn parse_pipeline_spec(document: &Value) -> Result<PipelineSpec, String> {
        let value = json!({
            "asr": document.get("pipeline.asr").cloned().unwrap_or_else(|| json!([])),
            "diarization": document.get("pipeline.diarization").cloned().unwrap_or(Value::Null),
            "shadow": document.get("pipeline.shadow").cloned().unwrap_or_else(|| json!([])),
            "alignment": document.get("pipeline.alignment").cloned().unwrap_or_else(|| json!([])),
        });
        serde_json::from_value(value).map_err(|error| format!("invalid pipeline settings: {error}"))
    }

    fn parse_echo(document: &Value) -> Result<EchoConfig, String> {
        serde_json::from_value(
            document
                .get("worker.echo")
                .cloned()
                .ok_or_else(|| "worker.echo is missing".to_owned())?,
        )
        .map_err(|error| format!("invalid worker.echo: {error}"))
    }

    fn parse_confidence(document: &Value) -> Result<ConfidenceConfig, String> {
        let mut confidence: ConfidenceConfig = serde_json::from_value(
            document
                .get("worker.confidence")
                .cloned()
                .ok_or_else(|| "worker.confidence is missing".to_owned())?,
        )
        .map_err(|error| format!("invalid worker.confidence: {error}"))?;
        if let Some(threshold) = document
            .get("worker.qa_flag_threshold")
            .and_then(Value::as_f64)
        {
            confidence.default.threshold = threshold;
        }
        Ok(confidence)
    }

    fn parse_second_check(document: &Value) -> Result<LoudnessConfig, String> {
        serde_json::from_value(
            document
                .get("worker.second_check")
                .cloned()
                .ok_or_else(|| "worker.second_check is missing".to_owned())?,
        )
        .map_err(|error| format!("invalid worker.second_check: {error}"))
    }

    /// Merges a partial update over `current`, enforcing locks and rejecting secrets.
    pub async fn merge_patch(&self, current: &Value, patch: &Value) -> Result<Value, Vec<String>> {
        let base = self.inner.base.read().await.clone().unwrap_or_default();
        let locked = self.inner.locked.read().await.clone();
        let Some(patch_object) = patch.as_object() else {
            return Err(vec!["settings must be a JSON object".into()]);
        };
        let mut candidate = current.as_object().cloned().unwrap_or_default();
        let mut errors = Vec::new();
        for (key, value) in patch_object {
            if is_secret_key(key) {
                errors.push(format!(
                    "setting '{key}' is a secret or file-only setting and cannot be stored at runtime"
                ));
                continue;
            }
            if !is_registered_key(key) {
                errors.push(format!("unknown setting '{key}'"));
                continue;
            }
            if Self::locked_by(&locked, key) {
                let base_value = base.get(key).cloned().unwrap_or(Value::Null);
                if *value != base_value {
                    errors.push(format!(
                        "setting '{key}' is locked by the deployment configuration file"
                    ));
                    continue;
                }
            }
            candidate.insert(key.clone(), value.clone());
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        for key in registry_paths() {
            if !candidate.contains_key(&key)
                && let Some(value) = base.get(&key)
            {
                candidate.insert(key, value.clone());
            }
        }
        for key in registry_paths() {
            if Self::locked_by(&locked, &key)
                && let Some(base_value) = base.get(&key)
            {
                candidate.insert(key, base_value.clone());
            }
        }
        Ok(Value::Object(candidate))
    }

    /// Validates a complete candidate document without saving it.
    pub async fn validate_document(
        &self,
        store: &Store,
        candidate: &Value,
        previous: &Value,
        effective_base: &Value,
    ) -> ValidationOutcome {
        let mut errors = Vec::new();
        let mut warnings = Vec::new();
        let locked = self.inner.locked.read().await.clone();
        let Some(object) = candidate.as_object() else {
            return ValidationOutcome {
                valid: false,
                errors: vec!["settings must be a JSON object".into()],
                warnings,
                changes: Vec::new(),
                dangerous: DangerousChange::default(),
            };
        };
        let mut candidate_owned = candidate.clone();
        for key in object.keys() {
            if is_secret_key(key) {
                errors.push(format!(
                    "setting '{key}' is a secret or file-only setting and cannot be stored at runtime"
                ));
            } else if !is_registered_key(key) {
                errors.push(format!("unknown setting '{key}'"));
            } else if Self::locked_by(&locked, key) {
                let base_value = effective_base.get(key).cloned().unwrap_or(Value::Null);
                if object.get(key) != Some(&base_value) {
                    errors.push(format!(
                        "setting '{key}' is locked by the deployment configuration file"
                    ));
                }
            }
        }
        for key in registry_paths() {
            if !object.contains_key(&key) {
                errors.push(format!(
                    "missing setting '{key}' in complete settings document"
                ));
            }
        }
        if let Some(map) = candidate_owned.as_object_mut() {
            for key in registry_paths() {
                if Self::locked_by(&locked, &key)
                    && let Some(base_value) = effective_base.get(&key)
                {
                    map.insert(key, base_value.clone());
                }
            }
        }

        // Scalar and structured validations.
        if let Some(value) = candidate_owned.get("worker.qa_flag_threshold") {
            match value.as_f64() {
                Some(threshold) if threshold.is_finite() && (0.0..=1.0).contains(&threshold) => {}
                _ => {
                    errors.push("worker.qa_flag_threshold must be a number between 0 and 1".into())
                }
            }
        }
        if let Some(value) = candidate_owned.get("worker.asr_window_ms") {
            match value.as_u64() {
                Some(window) if (100..=86_400_000).contains(&window) => {}
                _ => errors.push(
                    "worker.asr_window_ms must be an integer between 100 and 86400000".into(),
                ),
            }
        }
        for key in [
            "worker.concurrency",
            "worker.rolling_correction_concurrency",
        ] {
            if let Some(value) = candidate_owned.get(key) {
                match value.as_u64() {
                    Some(concurrency) if (1..=64).contains(&concurrency) => {}
                    _ => errors.push(format!("{key} must be an integer between 1 and 64")),
                }
            }
        }
        if let Some(value) = candidate_owned.get("worker.filter_invented_text")
            && !value.is_boolean()
        {
            errors.push("worker.filter_invented_text must be a boolean".into());
        }
        if let Ok(confidence) = Self::parse_confidence(&candidate_owned) {
            if let Err(error) = confidence.validate() {
                errors.push(format!("invalid worker.confidence: {error}"));
            }
        } else if candidate_owned.get("worker.confidence").is_some() {
            errors.push("invalid worker.confidence".into());
        }
        if let Ok(second_check) = Self::parse_second_check(&candidate_owned) {
            if let Err(error) = second_check.validate() {
                errors.push(format!("invalid worker.second_check: {error}"));
            }
        } else if candidate_owned.get("worker.second_check").is_some() {
            errors.push("invalid worker.second_check".into());
        }
        if let Ok(echo) = Self::parse_echo(&candidate_owned) {
            if let Err(error) = echo.validate() {
                errors.push(format!("invalid worker.echo: {error}"));
            }
        } else if candidate_owned.get("worker.echo").is_some() {
            errors.push("invalid worker.echo".into());
        }
        if let Some(value) = candidate_owned.get("reporting.dollars_enabled")
            && !value.is_boolean()
        {
            errors.push("reporting.dollars_enabled must be a boolean".into());
        }
        for key in [
            "retention.seconds",
            "retention.conversations_seconds",
            "retention.speech_requests_seconds",
            "retention.speaker_samples_seconds",
            "retention.usage_detail_seconds",
            "retention.usage_rollup_seconds",
            "audit.retention_seconds",
        ] {
            if let Some(value) = candidate_owned.get(key)
                && value.as_u64().is_none()
            {
                errors.push(format!("{key} must be a non-negative integer"));
            }
        }
        let mut compliance = None;
        let default_level = candidate_owned
            .get("compliance.default_level")
            .and_then(Value::as_str)
            .and_then(|value| ComplianceLevel::parse(value).ok());
        let loosest_level = candidate_owned
            .get("compliance.loosest_level")
            .and_then(Value::as_str)
            .and_then(|value| ComplianceLevel::parse(value).ok());
        if default_level.is_none() {
            errors.push("compliance.default_level must be local, private, baa, or open".into());
        }
        if loosest_level.is_none() {
            errors.push("compliance.loosest_level must be local, private, baa, or open".into());
        }
        if let (Some(default_level), Some(loosest_level)) = (default_level, loosest_level) {
            if default_level > loosest_level {
                errors.push(format!(
                    "compliance default level '{default_level}' is looser than the loosest allowed level '{loosest_level}'"
                ));
            }
            let require_override_reason = candidate_owned
                .get("compliance.require_override_reason")
                .and_then(Value::as_bool);
            if require_override_reason.is_none() {
                errors.push("compliance.require_override_reason must be a boolean".into());
            }
            compliance = Some(DeploymentCompliance {
                default_level,
                loosest_level,
                require_override_reason: require_override_reason.unwrap_or(false),
            });
        }
        if let Some(value) = candidate_owned.get("signup.mode") {
            match value.as_str().and_then(crate::config::SignupMode::parse) {
                Some(_) => {}
                None => errors.push("signup.mode must be invite, approval, open, or closed".into()),
            }
        }
        if let Some(Value::Object(limits)) = candidate_owned.get("signup.open_limits") {
            for (dimension, limit) in limits {
                if !crate::quotas::valid_dimension(dimension) {
                    errors.push(format!("unknown signup open limit dimension '{dimension}'"));
                }
                match limit.as_i64() {
                    Some(value) if value >= -1 => {}
                    _ => errors.push(format!(
                        "signup open limit for '{dimension}' must be -1 or greater"
                    )),
                }
            }
        } else if candidate_owned.get("signup.open_limits").is_some() {
            errors.push("signup.open_limits must be an object of dimension to limit".into());
        }
        if let Some(value) = candidate_owned.get("signup.open_spend_limit_usd") {
            let valid = value.is_null()
                || value
                    .as_str()
                    .and_then(|text| sap_domain::cost::parse_decimal(text.trim()).ok())
                    .is_some_and(|amount| amount >= rust_decimal::Decimal::ZERO);
            if !valid {
                errors.push(
                    "signup.open_spend_limit_usd must be null or a non-negative decimal string"
                        .into(),
                );
            }
        }
        if let Some(value) = candidate_owned.get("signup.open_cap")
            && value.as_i64().is_none_or(|cap| cap < 0)
        {
            errors.push("signup.open_cap must be a non-negative integer".into());
        }
        for key in [
            "signup.rate_limit_per_hour",
            "signup.address_rate_limit_per_hour",
            "signup.deployment_rate_limit_per_hour",
        ] {
            if let Some(value) = candidate_owned.get(key)
                && value.as_i64().is_none_or(|limit| limit < 1)
            {
                errors.push(format!("{key} must be an integer of at least 1"));
            }
        }
        if let Some(value) = candidate_owned.get("signup.invite_ttl_seconds")
            && value.as_u64().is_none_or(|ttl| {
                !(crate::config::MIN_INVITE_TTL_SECONDS..=crate::config::MAX_INVITE_TTL_SECONDS)
                    .contains(&ttl)
            })
        {
            errors.push(format!(
                "signup.invite_ttl_seconds must be between {} and {}",
                crate::config::MIN_INVITE_TTL_SECONDS,
                crate::config::MAX_INVITE_TTL_SECONDS
            ));
        }
        if let Some(value) = candidate_owned.get("signup.admin_webhook_url") {
            let valid = value.is_null()
                || value
                    .as_str()
                    .is_some_and(|url| crate::email::catalog::normalize_base_url(url).is_ok());
            if !valid {
                errors.push(
                    "signup.admin_webhook_url must be null or an absolute http(s) URL without credentials, query, or fragment"
                        .into(),
                );
            }
        }
        if let Some(Value::Object(limits)) = candidate_owned.get("tenants.default_limits") {
            for (dimension, limit) in limits {
                if !crate::quotas::valid_dimension(dimension) {
                    errors.push(format!(
                        "unknown tenant default limit dimension '{dimension}'"
                    ));
                }
                match limit.as_i64() {
                    Some(value) if value >= -1 => {}
                    _ => errors.push(format!(
                        "tenant default limit for '{dimension}' must be -1 or greater"
                    )),
                }
            }
        } else if candidate_owned.get("tenants.default_limits").is_some() {
            errors.push("tenants.default_limits must be an object of dimension to limit".into());
        }

        // Pipeline validation, licences, compliance feasibility and gate evidence.
        let pipeline_runtime = self.inner.pipeline.read().await.clone();
        match Self::parse_pipeline_spec(&candidate_owned) {
            Ok(spec) => {
                if let Some(runtime) = &pipeline_runtime {
                    match runtime.validate_runtime_pipeline(&spec).await {
                        Ok(validated) => {
                            if let Some(compliance) = compliance {
                                let requirements = compliance.default_requirements();
                                if let Err(error) = validated.permit(&requirements) {
                                    errors.push(format!(
                                        "pipeline is not permitted by default compliance: {error}"
                                    ));
                                }
                            }
                            let base_spec = Self::parse_pipeline_spec(effective_base);
                            let base_bindings: BTreeSet<(String, String, String)> = match base_spec
                            {
                                Ok(base_spec) => runtime
                                    .validate_runtime_pipeline(&base_spec)
                                    .await
                                    .map(|pipeline| binding_set(&pipeline))
                                    .unwrap_or_default(),
                                Err(_) => BTreeSet::new(),
                            };
                            for binding in validated.model_bindings() {
                                let key = (
                                    binding.id.clone(),
                                    binding.version.clone(),
                                    binding.checksum.to_ascii_lowercase(),
                                );
                                if base_bindings.contains(&key) {
                                    continue;
                                }
                                match store
                                    .model_evaluation_gate_passed(
                                        &binding.id,
                                        &binding.version,
                                        &binding.checksum,
                                    )
                                    .await
                                {
                                    Ok(true) => {}
                                    Ok(false) => errors.push(format!(
                                        "model '{}' version '{}' has no passing evaluation gate; promote it through the evaluation gate first",
                                        binding.id, binding.version
                                    )),
                                    Err(error) => errors.push(format!(
                                        "could not verify evaluation gate for '{}': {error}",
                                        binding.id
                                    )),
                                }
                            }
                        }
                        Err(error) => errors.push(error.to_string()),
                    }
                } else {
                    let base_spec = Self::parse_pipeline_spec(effective_base);
                    match base_spec {
                        Ok(base_spec) if base_spec == spec => {}
                        Ok(base_spec) if base_spec.asr.is_empty()
                            && base_spec.diarization.is_none()
                            && base_spec.shadow.is_empty()
                            && base_spec.alignment.is_empty()
                            && spec.asr.is_empty()
                            && spec.diarization.is_none()
                            && spec.shadow.is_empty()
                            && spec.alignment.is_empty() => {}
                        _ => errors.push(
                            "model pipeline settings cannot change because this node has no model pipeline configured"
                                .into(),
                        ),
                    }
                }
            }
            Err(error) => errors.push(error),
        }

        let changes = diff_settings(previous, &candidate_owned, &locked);
        let dangerous = dangerous_changes(previous, &candidate_owned);
        if dangerous.any() {
            warnings
                .push("this change requires full admin permission and a non-empty reason".into());
        }
        ValidationOutcome {
            valid: errors.is_empty(),
            errors,
            warnings,
            changes,
            dangerous,
        }
    }

    /// Applies a stored version, keeping the previous snapshot on any error.
    pub async fn apply_version(
        &self,
        store: &Store,
        version: i64,
        document: Value,
    ) -> Result<(), String> {
        let previous = self.effective_document().await;
        let base = self.inner.base.read().await.clone().unwrap_or_default();
        let locked = self.inner.locked.read().await.clone();
        let mut effective = document;
        if let Some(map) = effective.as_object_mut() {
            for key in registry_paths() {
                if Self::locked_by(&locked, &key)
                    && let Some(base_value) = base.get(&key)
                {
                    map.insert(key, base_value.clone());
                }
            }
        }
        let validation = self
            .validate_document(store, &effective, &previous, &base)
            .await;
        if !validation.valid {
            return Err(validation.errors.join("; "));
        }
        let topology_changed = pipeline_topology_changed(&previous, &effective);
        let processing_changed = pipeline_keys_changed(&previous, &effective);
        if let Some(runtime) = self.inner.pipeline.read().await.clone() {
            if processing_changed {
                let spec = Self::parse_pipeline_spec(&effective)?;
                let window_ms = effective
                    .get("worker.asr_window_ms")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| "worker.asr_window_ms is missing".to_owned())?;
                let confidence = Self::parse_confidence(&effective)?;
                let second_check = Self::parse_second_check(&effective)?;
                let filter_invented_text = effective
                    .get("worker.filter_invented_text")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| "worker.filter_invented_text is missing".to_owned())?;
                runtime
                    .apply_runtime_settings(
                        spec,
                        window_ms,
                        confidence,
                        second_check,
                        filter_invented_text,
                    )
                    .await
                    .map_err(|error| error.to_string())?;
            }
        } else if topology_changed {
            return Err(
                "model pipeline settings changed but this node has no model pipeline".into(),
            );
        }
        let previous_limits = previous
            .get("tenants.default_limits")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let next_limits = effective
            .get("tenants.default_limits")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if previous_limits != next_limits
            && let Some(limits) = next_limits.as_object()
            && !limits.is_empty()
        {
            let mut defaults = Vec::with_capacity(limits.len());
            for (dimension, value) in limits {
                let limit = value
                    .as_i64()
                    .ok_or_else(|| format!("invalid default limit for '{dimension}'"))?;
                defaults.push((dimension.clone(), limit));
            }
            store
                .configure_tenant_default_limits(&defaults)
                .await
                .map_err(|error| format!("could not apply default tenant limits: {error}"))?;
        }
        *self.inner.current.write().await = Some(AppliedSettings {
            version,
            document: effective,
        });
        *self.inner.last_failed_version.write().await = None;
        *self.inner.last_error.write().await = None;
        let (node_id, role) = self.node_identity().await;
        if let Err(error) = store
            .report_settings_node(&node_id, &role, version, version, None)
            .await
        {
            tracing::warn!(%error, node_id = %node_id, "could not report applied settings version");
        }
        tracing::info!(node_id = %node_id, version, "runtime settings applied");
        Ok(())
    }

    async fn record_apply_failure(&self, store: &Store, attempted_version: i64, error: &str) {
        let last_good = self.applied_version().await;
        *self.inner.last_failed_version.write().await = Some(attempted_version);
        *self.inner.last_error.write().await = Some(error.to_owned());
        let (node_id, role) = self.node_identity().await;
        if let Err(store_error) = store
            .record_settings_alert(&node_id, attempted_version, last_good, error)
            .await
        {
            tracing::error!(%store_error, node_id = %node_id, "could not record settings alert");
        }
        if let Err(store_error) = store
            .report_settings_node(&node_id, &role, last_good, last_good, Some(error))
            .await
        {
            tracing::error!(%store_error, node_id = %node_id, "could not report settings node status");
        }
        tracing::error!(
            node_id = %node_id,
            attempted_version,
            last_good_version = last_good,
            %error,
            "runtime settings apply failed; keeping last good version"
        );
    }
}

fn binding_set(pipeline: &ValidatedPipeline) -> BTreeSet<(String, String, String)> {
    pipeline
        .model_bindings()
        .into_iter()
        .map(|binding| {
            (
                binding.id.clone(),
                binding.version.clone(),
                binding.checksum.to_ascii_lowercase(),
            )
        })
        .collect()
}

/// Returns whether a key or an ancestor path is locked.
pub fn locked_by(locked: &[String], key: &str) -> bool {
    SettingsRuntime::locked_by(locked, key)
}

/// Returns whether a deployment lock entry names a registered setting or prefix.
pub fn valid_lock_prefix(entry: &str) -> bool {
    let entry = entry.trim();
    !entry.is_empty()
        && REGISTRY
            .iter()
            .any(|setting| setting.path == entry || setting.path.starts_with(&format!("{entry}.")))
}

/// Returns every registered setting path.
pub fn registry_paths() -> Vec<String> {
    REGISTRY.iter().map(|entry| entry.path.to_owned()).collect()
}

/// Returns whether a key is in the runtime registry.
pub fn is_registered_key(key: &str) -> bool {
    REGISTRY.iter().any(|entry| entry.path == key)
}

/// Returns whether a key looks like a secret or file/environment-only setting.
pub fn is_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SECRET_SETTING_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

fn diff_settings(previous: &Value, candidate: &Value, locked: &[String]) -> Vec<SettingChange> {
    let mut changes = Vec::new();
    for key in registry_paths() {
        let before = previous.get(&key).cloned().unwrap_or(Value::Null);
        let after = candidate.get(&key).cloned().unwrap_or(Value::Null);
        if before != after {
            changes.push(SettingChange {
                locked: locked_by(locked, &key),
                key,
                before,
                after,
            });
        }
    }
    changes
}

fn dangerous_changes(previous: &Value, candidate: &Value) -> DangerousChange {
    let previous_default = previous
        .get("compliance.default_level")
        .and_then(Value::as_str)
        .and_then(|value| ComplianceLevel::parse(value).ok());
    let candidate_default = candidate
        .get("compliance.default_level")
        .and_then(Value::as_str)
        .and_then(|value| ComplianceLevel::parse(value).ok());
    let previous_loosest = previous
        .get("compliance.loosest_level")
        .and_then(Value::as_str)
        .and_then(|value| ComplianceLevel::parse(value).ok());
    let candidate_loosest = candidate
        .get("compliance.loosest_level")
        .and_then(Value::as_str)
        .and_then(|value| ComplianceLevel::parse(value).ok());
    let previous_reason = previous
        .get("compliance.require_override_reason")
        .and_then(Value::as_bool);
    let candidate_reason = candidate
        .get("compliance.require_override_reason")
        .and_then(Value::as_bool);
    let loosens_compliance = previous_default.is_some_and(|level| {
        candidate_default.is_some_and(|candidate_level| candidate_level > level)
    }) || previous_loosest.is_some_and(|level| {
        candidate_loosest.is_some_and(|candidate_level| candidate_level > level)
    }) || (previous_reason == Some(true)
        && candidate_reason == Some(false));

    let previous_retention = previous
        .get("audit.retention_seconds")
        .and_then(Value::as_u64);
    let candidate_retention = candidate
        .get("audit.retention_seconds")
        .and_then(Value::as_u64);
    let shortens_audit_retention = match (previous_retention, candidate_retention) {
        (Some(0), Some(next)) => next > 0,
        (Some(previous), Some(next)) => next > 0 && next < previous,
        _ => false,
    };
    DangerousChange {
        loosens_compliance,
        shortens_audit_retention,
    }
}

fn pipeline_topology_changed(previous: &Value, candidate: &Value) -> bool {
    [
        "pipeline.asr",
        "pipeline.diarization",
        "pipeline.shadow",
        "pipeline.alignment",
    ]
    .iter()
    .any(|key| previous.get(key) != candidate.get(key))
}

fn pipeline_keys_changed(previous: &Value, candidate: &Value) -> bool {
    pipeline_topology_changed(previous, candidate)
        || [
            "worker.qa_flag_threshold",
            "worker.asr_window_ms",
            "worker.confidence",
            "worker.second_check",
            "worker.filter_invented_text",
        ]
        .iter()
        .any(|key| previous.get(key) != candidate.get(key))
}

/// Builds the canonical base document from deployment TOML configuration.
pub fn base_document_from_config(config: &Config) -> Value {
    let (asr, diarization, shadow, alignment) = match &config.model_pipeline {
        Some(pipeline) => (
            serde_json::to_value(&pipeline.spec.asr).unwrap_or_else(|_| json!([])),
            serde_json::to_value(&pipeline.spec.diarization).unwrap_or(Value::Null),
            serde_json::to_value(&pipeline.spec.shadow).unwrap_or_else(|_| json!([])),
            serde_json::to_value(&pipeline.spec.alignment).unwrap_or_else(|_| json!([])),
        ),
        None => (json!([]), Value::Null, json!([]), json!([])),
    };
    document_from_parts(
        asr,
        diarization,
        shadow,
        alignment,
        config.qa_flag_threshold,
        config.asr_window_ms,
        &config.confidence,
        config.speech_second_check,
        config.echo,
        config.filter_invented_text,
        config.worker_concurrency,
        config.rolling_correction_concurrency,
        config.retention_seconds,
        config.retention_conversations_seconds,
        config.retention_speech_requests_seconds,
        config.retention_speaker_samples_seconds,
        config.usage.detail_retention_seconds,
        config.usage.rollup_retention_seconds,
        config.audit.retention_seconds,
        config.compliance,
        &config.tenant_default_limits,
        config.reporting.dollars_enabled,
        &config.signup,
    )
}

pub async fn base_document_from_state(state: &AppState) -> Value {
    let document = if let Some(pipeline) = &state.pipeline {
        pipeline.runtime_settings()
    } else {
        json!({
            "pipeline": {
                "asr": [],
                "diarization": null,
                "shadow": [],
                "alignment": [],
            },
            "window_ms": 30000,
            "confidence": ConfidenceConfig::default(),
            "second_check": LoudnessConfig::default(),
            "filter_invented_text": state.filter_invented_text,
        })
    };
    let pipeline = document
        .get("pipeline")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let confidence = document
        .get("confidence")
        .cloned()
        .and_then(|value| serde_json::from_value::<ConfidenceConfig>(value).ok())
        .unwrap_or_default();
    let second_check = document
        .get("second_check")
        .cloned()
        .and_then(|value| serde_json::from_value::<LoudnessConfig>(value).ok())
        .unwrap_or_default();
    let window_ms = document
        .get("window_ms")
        .and_then(Value::as_u64)
        .unwrap_or(30_000);
    let tenant_default_limits = state
        .store
        .tenant_default_limits()
        .await
        .unwrap_or_default()
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    let compliance = state.settings.compliance(state.compliance.settings).await;
    let reporting_dollars_enabled = state.settings.dollars_enabled(true).await;
    document_from_parts(
        pipeline.get("asr").cloned().unwrap_or_else(|| json!([])),
        pipeline.get("diarization").cloned().unwrap_or(Value::Null),
        pipeline.get("shadow").cloned().unwrap_or_else(|| json!([])),
        pipeline
            .get("alignment")
            .cloned()
            .unwrap_or_else(|| json!([])),
        confidence.default.threshold,
        window_ms,
        &confidence,
        second_check,
        EchoConfig::default(),
        document
            .get("filter_invented_text")
            .and_then(Value::as_bool)
            .unwrap_or(state.filter_invented_text),
        1,
        1,
        state.settings.retention_seconds(0).await,
        state
            .settings
            .retention_key_seconds("retention.conversations_seconds", 0)
            .await,
        state
            .settings
            .retention_key_seconds("retention.speech_requests_seconds", 0)
            .await,
        state
            .settings
            .retention_key_seconds("retention.speaker_samples_seconds", 0)
            .await,
        state
            .settings
            .retention_key_seconds("retention.usage_detail_seconds", 0)
            .await,
        state
            .settings
            .retention_key_seconds("retention.usage_rollup_seconds", 0)
            .await,
        state.audit.retention_seconds,
        compliance,
        &tenant_default_limits,
        reporting_dollars_enabled,
        &crate::config::SignupConfig::default(),
    )
}

#[allow(clippy::too_many_arguments)]
fn document_from_parts(
    asr: Value,
    diarization: Value,
    shadow: Value,
    alignment: Value,
    qa_flag_threshold: f64,
    asr_window_ms: u64,
    confidence: &ConfidenceConfig,
    second_check: LoudnessConfig,
    echo: EchoConfig,
    filter_invented_text: bool,
    worker_concurrency: usize,
    rolling_correction_concurrency: usize,
    retention_seconds: u64,
    retention_conversations_seconds: u64,
    retention_speech_requests_seconds: u64,
    retention_speaker_samples_seconds: u64,
    retention_usage_detail_seconds: u64,
    retention_usage_rollup_seconds: u64,
    audit_retention_seconds: u64,
    compliance: DeploymentCompliance,
    tenant_default_limits: &BTreeMap<String, i64>,
    reporting_dollars_enabled: bool,
    signup: &crate::config::SignupConfig,
) -> Value {
    let mut map = Map::new();
    map.insert("pipeline.asr".into(), asr);
    map.insert("pipeline.diarization".into(), diarization);
    map.insert("pipeline.shadow".into(), shadow);
    map.insert("pipeline.alignment".into(), alignment);
    map.insert("worker.qa_flag_threshold".into(), json!(qa_flag_threshold));
    map.insert("worker.asr_window_ms".into(), json!(asr_window_ms));
    map.insert("worker.confidence".into(), json!(confidence));
    map.insert("worker.second_check".into(), json!(second_check));
    map.insert("worker.echo".into(), json!(echo));
    map.insert(
        "worker.filter_invented_text".into(),
        json!(filter_invented_text),
    );
    map.insert("worker.concurrency".into(), json!(worker_concurrency));
    map.insert(
        "worker.rolling_correction_concurrency".into(),
        json!(rolling_correction_concurrency),
    );
    map.insert("retention.seconds".into(), json!(retention_seconds));
    map.insert(
        "retention.conversations_seconds".into(),
        json!(retention_conversations_seconds),
    );
    map.insert(
        "retention.speech_requests_seconds".into(),
        json!(retention_speech_requests_seconds),
    );
    map.insert(
        "retention.speaker_samples_seconds".into(),
        json!(retention_speaker_samples_seconds),
    );
    map.insert(
        "retention.usage_detail_seconds".into(),
        json!(retention_usage_detail_seconds),
    );
    map.insert(
        "retention.usage_rollup_seconds".into(),
        json!(retention_usage_rollup_seconds),
    );
    map.insert(
        "audit.retention_seconds".into(),
        json!(audit_retention_seconds),
    );
    map.insert(
        "compliance.default_level".into(),
        json!(compliance.default_level.as_str()),
    );
    map.insert(
        "compliance.loosest_level".into(),
        json!(compliance.loosest_level.as_str()),
    );
    map.insert(
        "compliance.require_override_reason".into(),
        json!(compliance.require_override_reason),
    );
    map.insert(
        "tenants.default_limits".into(),
        serde_json::to_value(tenant_default_limits).unwrap_or_else(|_| json!({})),
    );
    map.insert(
        "reporting.dollars_enabled".into(),
        json!(reporting_dollars_enabled),
    );
    map.insert("signup.mode".into(), json!(signup.mode.as_str()));
    map.insert("signup.open_limits".into(), json!(signup.open_limits));
    map.insert(
        "signup.open_spend_limit_usd".into(),
        signup
            .open_spend_limit_usd
            .as_ref()
            .map_or(Value::Null, |value| json!(value)),
    );
    map.insert("signup.open_cap".into(), json!(signup.open_cap));
    map.insert(
        "signup.rate_limit_per_hour".into(),
        json!(signup.rate_limit_per_hour),
    );
    map.insert(
        "signup.address_rate_limit_per_hour".into(),
        json!(signup.address_rate_limit_per_hour),
    );
    map.insert(
        "signup.deployment_rate_limit_per_hour".into(),
        json!(signup.deployment_rate_limit_per_hour),
    );
    map.insert(
        "signup.invite_ttl_seconds".into(),
        json!(signup.invite_ttl_seconds),
    );
    map.insert(
        "signup.admin_webhook_url".into(),
        signup
            .admin_webhook_url
            .as_ref()
            .map_or(Value::Null, |value| json!(value)),
    );
    Value::Object(map)
}

/// Validates and applies the latest database settings version on one node.
pub async fn refresh_once(store: &Store, runtime: &SettingsRuntime) -> Result<(), String> {
    let latest = store
        .latest_settings_version()
        .await
        .map_err(|error| error.to_string())?;
    let Some(latest) = latest else {
        let current = runtime.applied_version().await;
        let last_error = runtime.inner.last_error.read().await.clone();
        let (node_id, role) = runtime.node_identity().await;
        store
            .report_settings_node(&node_id, &role, current, current, last_error.as_deref())
            .await
            .map_err(|error| error.to_string())?;
        return Ok(());
    };
    let current = runtime.applied_version().await;
    if latest.version <= current {
        let last_error = runtime.inner.last_error.read().await.clone();
        let (node_id, role) = runtime.node_identity().await;
        store
            .report_settings_node(&node_id, &role, current, current, last_error.as_deref())
            .await
            .map_err(|error| error.to_string())?;
        return Ok(());
    }
    if *runtime.inner.last_failed_version.read().await == Some(latest.version) {
        return Ok(());
    }
    match runtime
        .apply_version(store, latest.version, latest.settings.clone())
        .await
    {
        Ok(()) => Ok(()),
        Err(error) => {
            runtime
                .record_apply_failure(store, latest.version, &error)
                .await;
            Err(error)
        }
    }
}

/// Runs the settings watcher for one node process.
pub async fn run_propagation(store: Store, runtime: SettingsRuntime) {
    loop {
        if let Err(error) = refresh_once(&store, &runtime).await {
            tracing::error!(%error, "runtime settings propagation failed; keeping last good version");
        }
        tokio::time::sleep(Duration::from_secs(PROPAGATION_POLL_SECONDS)).await;
    }
}

/// Loads the latest settings before serving requests on a node.
pub async fn load_startup(store: &Store, runtime: &SettingsRuntime) {
    if let Err(error) = refresh_once(store, runtime).await {
        tracing::error!(%error, "startup runtime settings apply failed; keeping TOML settings");
    }
}

/// Returns the node status rows and recent alerts for admin reporting.
pub async fn status(
    store: &Store,
    runtime: &SettingsRuntime,
) -> Result<(Vec<SettingsNodeRecord>, Vec<SettingsAlertRecord>, i64), StoreError> {
    let nodes = store.list_settings_nodes().await?;
    let alerts = store.list_settings_alerts(50).await?;
    Ok((nodes, alerts, runtime.applied_version().await))
}

/// Renders the current effective settings as a TOML document.
pub fn export_toml(document: &Value) -> Result<String, String> {
    let mut root = toml::Table::new();
    for (key, value) in document.as_object().into_iter().flatten() {
        let mut parts = key.split('.');
        let Some(first) = parts.next() else {
            continue;
        };
        let table = root
            .entry(first.to_owned())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        let Some(table) = table.as_table_mut() else {
            continue;
        };
        let mut current = table;
        let parts: Vec<&str> = parts.collect();
        for (index, part) in parts.iter().enumerate() {
            if index + 1 == parts.len() {
                current.insert((*part).to_owned(), json_to_toml(value)?);
            } else {
                let next = current
                    .entry((*part).to_owned())
                    .or_insert_with(|| toml::Value::Table(toml::Table::new()));
                current = next
                    .as_table_mut()
                    .ok_or_else(|| format!("setting '{key}' conflicts with a scalar path"))?;
            }
        }
    }
    toml::to_string_pretty(&root).map_err(|error| error.to_string())
}

fn json_to_toml(value: &Value) -> Result<toml::Value, String> {
    match value {
        Value::Null => Ok(toml::Value::String(String::new())),
        Value::Bool(value) => Ok(toml::Value::Boolean(*value)),
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                Ok(toml::Value::Integer(value))
            } else if let Some(value) = number.as_u64() {
                let value = i64::try_from(value).map_err(|_| "integer out of range".to_owned())?;
                Ok(toml::Value::Integer(value))
            } else if let Some(value) = number.as_f64() {
                Ok(toml::Value::Float(value))
            } else {
                Err("unsupported number".into())
            }
        }
        Value::String(value) => Ok(toml::Value::String(value.clone())),
        Value::Array(items) => Ok(toml::Value::Array(
            items
                .iter()
                .map(json_to_toml)
                .collect::<Result<Vec<_>, _>>()?,
        )),
        Value::Object(map) => {
            let mut table = toml::Table::new();
            for (key, value) in map {
                table.insert(key.clone(), json_to_toml(value)?);
            }
            Ok(toml::Value::Table(table))
        }
    }
}

/// Returns whether an admin change may be applied, including dangerous-change rules.
pub(crate) fn require_dangerous_allowed(
    outcome: &ValidationOutcome,
    reason: &str,
    caller: &crate::auth::Caller,
) -> Result<(), crate::api::ApiError> {
    if reason.trim().is_empty() {
        return Err(crate::api::ApiError::BadRequest(
            "a non-empty reason is required for settings changes".into(),
        ));
    }
    if outcome.dangerous.any() {
        caller
            .require_admin(crate::auth::AdminAccess::SettingsDangerous)
            .map_err(|_| {
                crate::api::ApiError::ForbiddenMessage(
                    "loosening compliance or shortening audit retention requires full admin permission"
                        .into(),
                )
            })?;
    }
    Ok(())
}

impl SettingsRuntime {
    /// Applies a candidate version locally and records an alert on failure.
    pub async fn apply_or_alert(
        &self,
        store: &Store,
        version: i64,
        document: Value,
    ) -> Result<(), String> {
        match self.apply_version(store, version, document).await {
            Ok(()) => Ok(()),
            Err(error) => {
                self.record_apply_failure(store, version, &error).await;
                Err(error)
            }
        }
    }
}
