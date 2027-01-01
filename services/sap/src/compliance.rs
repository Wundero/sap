//! Server-side resolution and enforcement of compliance policies.

use sap_processing::{
    ComplianceData, ComplianceError, ComplianceInput, ComplianceLevel, ComplianceRequirements,
    DeploymentCompliance, ModelCompliance,
};
use serde_json::{Value, json};

use crate::api::{ApiError, AppState};
use crate::auth::{Action, Caller};

/// Deployment compliance settings and profiles for non-pipeline model endpoints.
#[derive(Debug, Clone, Default)]
pub struct RuntimeCompliance {
    /// Global default level, hard ceiling and reason policy.
    pub settings: DeploymentCompliance,
    /// Optional live runtime settings overlay.
    pub runtime: Option<crate::settings::SettingsRuntime>,
    /// Profile for legacy `[worker]` HTTP transcription endpoints.
    pub legacy_asr: Option<ModelCompliance>,
    /// Profile for the configured speaker embedding service.
    pub embedder: Option<ModelCompliance>,
    /// Profile for a configured rescoring backend.
    pub rescorer: Option<ModelCompliance>,
    /// Profiles for configured shadow evaluation models.
    pub shadow_models: Vec<ModelCompliance>,
}

impl RuntimeCompliance {
    /// Returns the effective deployment compliance settings after live overrides.
    pub async fn effective_settings(&self) -> DeploymentCompliance {
        match &self.runtime {
            Some(runtime) => runtime.compliance(self.settings).await,
            None => self.settings,
        }
    }

    /// Returns the effective requirements carried by a stored policy.
    pub async fn requirements_for_policy(&self, policy: &Value) -> ComplianceRequirements {
        let settings = self.effective_settings().await;
        policy_requirements(policy, settings.default_requirements())
    }

    /// Checks one backend profile for a data category under `requirements`.
    ///
    /// This is the shared entry point for audio, hints, transcripts, embeddings,
    /// rescorers and shadow models added by later stages.
    pub fn check_backend(
        &self,
        requirements: &ComplianceRequirements,
        profile: &ModelCompliance,
        data: ComplianceData,
    ) -> Result<(), ComplianceError> {
        profile.check(requirements, data).map_err(ComplianceError)
    }

    /// Checks configured non-pipeline backend profiles against `requirements`.
    pub(crate) fn check_profiles(
        &self,
        requirements: &ComplianceRequirements,
    ) -> Result<(), ComplianceError> {
        if let Some(profile) = &self.legacy_asr {
            for data in [
                ComplianceData::Audio,
                ComplianceData::Hints,
                ComplianceData::Transcripts,
            ] {
                profile
                    .check(requirements, data)
                    .map_err(|reason| ComplianceError(format!("transcription: {reason}")))?;
            }
        }
        if let Some(profile) = &self.embedder {
            for data in [ComplianceData::Audio, ComplianceData::Embeddings] {
                profile
                    .check(requirements, data)
                    .map_err(|reason| ComplianceError(format!("embeddings: {reason}")))?;
            }
        }
        if let Some(profile) = &self.rescorer {
            for data in [ComplianceData::Transcripts, ComplianceData::Rescorers] {
                profile
                    .check(requirements, data)
                    .map_err(|reason| ComplianceError(format!("rescorer: {reason}")))?;
            }
        }
        for profile in &self.shadow_models {
            profile
                .check(requirements, ComplianceData::ShadowModels)
                .map_err(|reason| ComplianceError(format!("shadow model: {reason}")))?;
        }
        Ok(())
    }
}

/// Resolves `policy.compliance` against the deployment settings and caller permissions,
/// then writes the effective policy back into `policy` for durable storage.
pub(crate) async fn resolve_policy(
    state: &AppState,
    caller: &Caller,
    policy: &mut Value,
) -> Result<ComplianceRequirements, ApiError> {
    let mut deployment = state.compliance.effective_settings().await;
    if let Some(tenant_id) = caller.tenant_id
        && let Some(override_record) = state.store.get_tenant_setting_override(tenant_id).await?
        && let Some(level) = override_record.compliance_level.as_deref()
    {
        let and = ComplianceLevel::parse(level)
            .map_err(|error| ApiError::BadRequest(error.to_string()))?;
        if and > deployment.loosest_level {
            return Err(ApiError::BadRequest(format!(
                "tenant compliance override '{and}' is looser than the deployment ceiling '{}'",
                deployment.loosest_level
            )));
        }
        deployment.default_level = and;
    }
    let input = match policy.get("compliance") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            serde_json::from_value::<ComplianceInput>(value.clone())
                .map_err(|error| {
                    ApiError::BadRequest(format!("invalid compliance policy: {error}"))
                })?
                .into_request(),
        ),
    };
    let resolution = deployment
        .resolve(input.as_ref())
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    if resolution.loosened && !caller.allows(Action::ComplianceOverride) {
        return Err(ApiError::Forbidden);
    }
    if !policy.is_object() {
        if policy.is_null() {
            *policy = json!({});
        } else {
            return Err(ApiError::BadRequest("policy must be a JSON object".into()));
        }
    }
    let mut normalized = json!({
        "level": resolution.requirements.level,
        "zero_retention": resolution.requirements.zero_retention,
        "allow_foreign_residency": resolution.requirements.allow_foreign_residency,
        "overridden": resolution.loosened,
    });
    if let Some(reason) = &resolution.reason {
        normalized["reason"] = json!(reason);
    }
    policy["compliance"] = normalized;
    policy["settings_version"] = json!(state.settings.applied_version().await);
    Ok(resolution.requirements)
}

/// Fails session start when any configured stage has no permitted backend.
pub(crate) async fn validate_backends(
    state: &AppState,
    tenant_id: Option<sap_domain::TenantId>,
    requirements: &ComplianceRequirements,
) -> Result<(), ApiError> {
    state
        .compliance
        .check_profiles(requirements)
        .map_err(|error| ApiError::Unavailable(error.to_string()))?;
    let allowed_models = match tenant_id {
        Some(tenant_id) => state
            .store
            .get_tenant_setting_override(tenant_id)
            .await?
            .map_or_else(Vec::new, |record| record.allowed_models),
        None => Vec::new(),
    };
    if let Some(runtime) = &state.pipeline {
        runtime
            .pipeline_for_tenant(requirements, &allowed_models)
            .await
            .map_err(|error| ApiError::Unavailable(error.to_string()))?;
    } else if !allowed_models.is_empty() {
        return Err(ApiError::Unavailable(
            "tenant allowed_models requires a configured model pipeline".into(),
        ));
    }
    Ok(())
}

/// Reads effective requirements from a stored policy, falling back when absent.
#[must_use]
pub fn policy_requirements(
    policy: &Value,
    fallback: ComplianceRequirements,
) -> ComplianceRequirements {
    let Some(value) = policy.get("compliance").filter(|value| !value.is_null()) else {
        return fallback;
    };
    if let Ok(requirements) = serde_json::from_value::<ComplianceRequirements>(value.clone()) {
        return requirements;
    }
    if let Ok(input) = serde_json::from_value::<ComplianceInput>(value.clone()) {
        let request = input.into_request();
        let base = ComplianceRequirements::for_level(request.level.unwrap_or(fallback.level));
        return ComplianceRequirements {
            level: request.level.unwrap_or(fallback.level),
            zero_retention: request.zero_retention.unwrap_or(base.zero_retention),
            allow_foreign_residency: request
                .allow_foreign_residency
                .unwrap_or(base.allow_foreign_residency),
        };
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_processing::{ComplianceLevel, ComplianceRequest};

    #[test]
    fn stored_policy_preserves_effective_requirements() {
        let policy = json!({
            "compliance": {
                "level": "private",
                "zero_retention": true,
                "allow_foreign_residency": false,
                "overridden": false
            }
        });
        let fallback = ComplianceRequirements::for_level(ComplianceLevel::Open);
        assert_eq!(
            policy_requirements(&policy, fallback),
            ComplianceRequirements::for_level(ComplianceLevel::Private)
        );
    }

    #[test]
    fn missing_policy_uses_fallback() {
        let fallback = ComplianceRequirements::for_level(ComplianceLevel::Baa);
        assert_eq!(policy_requirements(&json!({}), fallback), fallback);
    }

    #[test]
    fn profiles_cover_audio_hints_transcripts_embeddings_rescorers_and_shadow_models() {
        let runtime = RuntimeCompliance {
            embedder: Some(ModelCompliance::unknown_remote()),
            rescorer: Some(ModelCompliance::unknown_remote()),
            shadow_models: vec![ModelCompliance::unknown_remote()],
            ..RuntimeCompliance::default()
        };
        let private = ComplianceRequirements::for_level(ComplianceLevel::Private);
        for data in [
            ComplianceData::Audio,
            ComplianceData::Hints,
            ComplianceData::Transcripts,
            ComplianceData::Embeddings,
            ComplianceData::Rescorers,
            ComplianceData::ShadowModels,
        ] {
            assert!(
                runtime
                    .check_backend(&private, &ModelCompliance::unknown_remote(), data)
                    .is_err(),
                "{data:?} must reject an open backend in a private session"
            );
        }
        assert!(
            runtime
                .check_backend(
                    &private,
                    &ModelCompliance {
                        level: ComplianceLevel::Private,
                        zero_retention: true,
                        foreign_residency: false,
                    },
                    ComplianceData::ShadowModels,
                )
                .is_ok()
        );
    }

    #[test]
    fn resolution_requires_override_for_loosening() {
        let deployment = DeploymentCompliance {
            default_level: ComplianceLevel::Private,
            loosest_level: ComplianceLevel::Open,
            require_override_reason: true,
        };
        let request = ComplianceRequest {
            level: Some(ComplianceLevel::Open),
            reason: Some("support case".into()),
            ..ComplianceRequest::default()
        };
        let outcome = deployment.resolve(Some(&request)).unwrap();
        assert!(outcome.loosened);
    }
}
