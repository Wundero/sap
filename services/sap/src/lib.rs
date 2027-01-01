//! Unified speech platform server roles and API.
#![recursion_limit = "256"]

pub mod admin;
pub mod admin_email;
pub mod admin_ops;
pub mod admin_privacy;
pub mod admin_reporting;
pub mod admin_settings;
pub mod agent;
pub mod api;
pub mod audit;
pub mod auth;
pub mod backends;
pub mod budget_alerts;
pub mod cluster;
pub mod compliance;
pub mod config;
pub mod conversations;
pub mod correction;
pub mod costs;
pub mod docs;
pub mod email;
pub mod email_messages;
pub mod forward;
pub mod gpu_bench;
pub mod grants;
pub mod health;
pub mod idempotency;
pub mod lid;
pub mod metering;
pub mod model_lifecycle;
pub mod model_pipeline;
pub mod models;
pub mod oauth;
pub mod oauth_admin;
pub mod oauth_registration;
pub mod openapi;
pub mod privacy;
pub mod quotas;
pub mod recording_credentials;
pub mod recording_stream;
pub mod recordings;
pub mod reembedding;
pub mod reporting;
pub mod retention;
pub mod rolling;
pub mod scheduling;
pub mod session;
pub mod settings;
pub mod shutdown;
pub mod signup;
pub mod snippets;
pub mod speaker_sources;
pub mod spend;
pub mod telemetry;
pub mod tenant_api;
pub mod tts;
pub mod upload;
pub mod usage;
pub mod wake;
pub mod webhooks;
pub mod wire;
pub mod worker;

/// Scopes batched transcription requests to the owning tenant and application.
pub(crate) fn apply_tenant_batch_isolation(
    policy: &mut sap_processing::TranscribePolicy,
    owner: sap_domain::ResourceOwner,
) {
    policy.batch_isolation_key = Some(format!("{}:{}", owner.tenant_id.0, owner.app_id.0));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tenant_batch_isolation_uses_tenant_and_app() {
        let owner = sap_domain::ResourceOwner {
            tenant_id: sap_domain::TenantId::new(),
            app_id: sap_domain::AppId::new(),
        };
        let mut policy = sap_processing::TranscribePolicy::default();
        apply_tenant_batch_isolation(&mut policy, owner);
        assert_eq!(
            policy.batch_isolation_key,
            Some(format!("{}:{}", owner.tenant_id.0, owner.app_id.0))
        );
    }
}
