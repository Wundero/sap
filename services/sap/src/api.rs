use std::io;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use futures_util::TryStreamExt;
use sap_audio_store::AudioStoreRegistry;
use sap_domain::{AudioObject, AudioObjectId, JobId};
use sap_processing::{Embedder, Transcriber};
use sap_store::Store;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::io::StreamReader;
use tower_http::cors::CorsLayer;
use uuid::Uuid;

use crate::auth::{Action, AuthCaller, AuthError, AuthService};

/// Client source key attached by middleware for pending WebSocket handshakes.
#[derive(Clone)]
pub(crate) struct ClientSource(pub String);

#[derive(Clone)]
pub struct AppState {
    pub store: Store,
    pub auth: AuthService,
    pub audio_stores: AudioStoreRegistry,
    pub speaker_sources: crate::speaker_sources::SpeakerSourceRegistry,
    pub embedder: Option<Arc<dyn Embedder>>,
    pub live_transcriber: Option<Arc<dyn Transcriber>>,
    pub pipeline: Option<Arc<crate::model_pipeline::ModelPipelineRuntime>>,
    pub cluster: Option<sap_cluster::ClusterHandle>,
    pub tts: Option<Arc<crate::tts::TtsService>>,
    pub agent: Option<Arc<crate::agent::AgentService>>,
    pub acoustic_wake: Option<Arc<dyn sap_wake::AcousticWakeBackend>>,
    pub models: Option<Arc<crate::models::ModelStore>>,
    pub compliance: crate::compliance::RuntimeCompliance,
    pub speech_second_check: sap_processing::LoudnessConfig,
    pub filter_invented_text: bool,
    pub audit: crate::config::AuditConfig,
    pub settings: crate::settings::SettingsRuntime,
    pub email: Option<Arc<crate::email::EmailRuntime>>,
    pub scheduling: Arc<crate::scheduling::SchedulingState>,
    pub shutdown: crate::shutdown::Shutdown,
}

impl AppState {
    /// Returns the effective invented-text filter flag for new work.
    pub async fn effective_filter_invented_text(&self) -> bool {
        self.settings
            .filter_invented_text(self.filter_invented_text)
            .await
    }

    /// Returns effective loudness second-check thresholds for new work.
    pub async fn effective_speech_second_check(&self) -> sap_processing::LoudnessConfig {
        self.settings.second_check(self.speech_second_check).await
    }

    /// Returns the effective QA review threshold for new work.
    pub async fn effective_qa_flag_threshold(&self) -> f64 {
        self.settings.qa_flag_threshold(0.7).await
    }

    /// Returns effective echo thresholds for new work.
    pub async fn effective_echo_config(&self) -> sap_processing::EchoConfig {
        self.settings
            .echo_config(sap_processing::EchoConfig::default())
            .await
    }
}

macro_rules! register_routes {
    ($router:expr, $inventory:expr, $($path:literal => [$($method:ident: $handler:expr),+ $(,)?]),+ $(,)?) => {{
        let mut router = $router;
        $(
            $(
                $inventory.push(($path, stringify!($method)));
            )+
            router = router.route($path, $($method($handler)).+);
        )+
        router
    }};
}

fn register_public_routes(
    router: Router<AppState>,
    inventory: &mut Vec<(&'static str, &'static str)>,
) -> Router<AppState> {
    let router = register_routes!(
        router,
        inventory,
        "/health" => [get: health],
        "/ready" => [get: ready],
        "/metrics" => [get: metrics],
        "/openapi/public.json" => [get: crate::openapi::public_openapi],
        "/.well-known/oauth-authorization-server" => [
            get: crate::oauth::authorization_server_metadata
        ],
        "/oauth/token" => [post: crate::oauth::token],
        "/oauth/authorize" => [get: crate::oauth::authorize],
        "/oauth/register" => [post: crate::oauth_registration::register_oauth_client],
        "/oauth/register/{client_id}" => [
            get: crate::oauth_registration::get_registered_oauth_client,
            put: crate::oauth_registration::update_registered_oauth_client,
            delete: crate::oauth_registration::delete_registered_oauth_client
        ],
        "/v1/email/verifications/confirm" => [
            post: crate::email_messages::confirm_email_verification
        ],
        "/v1/email/unsubscribe" => [post: crate::email_messages::unsubscribe_email],
        "/v1/privacy/audio/{token}" => [get: crate::privacy::download_audio],
        "/v1/signup" => [
            get: crate::signup::signup_options,
            post: crate::signup::start_signup
        ],
        "/v1/signup/recover" => [post: crate::signup::recover_signup],
    );
    router.route(
        "/v1/email/ses/notifications",
        post(crate::email::ses_notifications),
    )
}

fn register_non_admin_protected_routes(
    router: Router<AppState>,
    inventory: &mut Vec<(&'static str, &'static str)>,
) -> Router<AppState> {
    register_routes!(
        router,
        inventory,
        "/v1/models" => [get: crate::models::manifest],
        "/v1/models/{model_id}/files/{file_name}" => [get: crate::models::serve_file],
        "/v1/audio" => [post: upload_audio],
        "/v1/jobs" => [post: create_job],
        "/v1/jobs/{job_id}" => [get: get_job],
        "/v1/audit-records" => [get: crate::audit::list_audit_records],
        "/v1/sessions" => [post: crate::session::create_session],
        "/v1/sessions/{session_id}" => [get: crate::session::get_session],
        "/v1/sessions/{session_id}/stream" => [get: crate::session::attach_stream],
        "/v1/sessions/{session_id}/transcript" => [get: crate::session::get_transcript],
        "/v1/recordings" => [
            post: crate::recordings::create_recording,
            get: crate::recordings::list_recordings
        ],
        "/v1/recordings/{recording_id}" => [
            get: crate::recordings::get_recording,
            delete: crate::recordings::delete_recording
        ],
        "/v1/recordings/{recording_id}/transcript" => [
            get: crate::recordings::get_transcript
        ],
        "/v1/recordings/{recording_id}/transcript/revisions" => [
            get: crate::recordings::get_revisions
        ],
        "/v1/recordings/{recording_id}/audio" => [get: crate::recordings::get_audio],
        "/v1/recordings/{recording_id}/transcriptions" => [
            post: crate::recordings::transcribe_again
        ],
        "/v1/recordings/{recording_id}/events" => [get: crate::recordings::get_events],
        "/v1/recordings/{recording_id}/events/stream" => [
            get: crate::recording_stream::attach_events_stream
        ],
        "/v1/recordings/{recording_id}/stream" => [
            get: crate::recording_stream::attach_recording_stream
        ],
        "/v1/recordings/{recording_id}/chunks" => [
            post: crate::recordings::upload_http_chunk
        ],
        "/v1/recordings/{recording_id}/finalize" => [
            post: crate::recordings::finalize_http
        ],
        "/v1/speakers" => [post: crate::snippets::create_speaker],
        "/v1/speakers/{speaker_id}" => [
            get: crate::snippets::get_speaker,
            delete: crate::snippets::delete_speaker
        ],
        "/v1/speakers/{speaker_id}/grants" => [
            post: crate::snippets::create_speaker_grant
        ],
        "/v1/speakers/{speaker_id}/samples" => [post: crate::snippets::add_sample],
        "/v1/speakers/{speaker_id}/samples/{sample_id}" => [
            delete: crate::snippets::delete_sample
        ],
        "/v1/tts/stream" => [post: crate::tts::tts_stream],
        "/v1/tts/requests" => [post: crate::tts::create_tts_resource],
        "/v1/tts/requests/{request_id}/grants" => [post: crate::tts::create_tts_grant],
        "/v1/tts/requests/{request_id}/stream" => [post: crate::tts::tts_stream_existing],
        "/v1/tts/stream/{request_id}/cancel" => [post: crate::tts::cancel_tts],
        "/v1/conversations" => [post: crate::conversations::create_conversation],
        "/v1/conversations/{conversation_id}" => [
            get: crate::conversations::get_conversation
        ],
        "/v1/conversations/{conversation_id}/stop" => [
            post: crate::conversations::stop_conversation
        ],
        "/v1/conversations/{conversation_id}/stream" => [
            get: crate::conversations::attach_stream
        ],
        "/v1/conversations/{conversation_id}/turns" => [
            post: crate::conversations::create_turn
        ],
        "/v1/conversations/{conversation_id}/turns/{turn_id}/audio" => [
            post: crate::conversations::turn_audio
        ],
        "/v1/recordings/{recording_id}/grants" => [
            post: crate::recordings::create_grant
        ],
        "/v1/conversations/{conversation_id}/grants" => [
            post: crate::conversations::create_conversation_grant
        ],
        "/v1/grants/{grant_id}" => [delete: crate::grants::revoke_grant],
        "/v1/live-tickets" => [post: crate::grants::create_live_ticket],
        "/v1/webhook-endpoints" => [
            get: crate::webhooks::list_endpoints,
            post: crate::webhooks::create_endpoint
        ],
        "/v1/webhook-endpoints/{endpoint_id}" => [
            delete: crate::webhooks::delete_endpoint
        ],
        "/v1/webhook-endpoints/{endpoint_id}/verify" => [
            post: crate::webhooks::verify_endpoint
        ],
        "/v1/webhook-endpoints/{endpoint_id}/rotate-secret" => [
            post: crate::webhooks::rotate_secret
        ],
        "/v1/webhook-deliveries" => [get: crate::webhooks::list_deliveries],
        "/v1/webhook-deliveries/{delivery_id}/redeliver" => [
            post: crate::webhooks::redeliver
        ],
        "/v1/cluster/metrics" => [get: cluster_metrics],
        "/v1/apps" => [
            get: crate::tenant_api::list_apps,
            post: crate::tenant_api::create_app
        ],
        "/v1/apps/{app_id}" => [
            get: crate::tenant_api::get_app,
            patch: crate::tenant_api::update_app,
            delete: crate::tenant_api::delete_app
        ],
        "/v1/apps/{app_id}/deletion-impact" => [
            get: crate::tenant_api::get_app_deletion_impact
        ],
        "/v1/apps/{app_id}/keys" => [
            get: crate::tenant_api::list_app_keys,
            post: crate::tenant_api::create_app_key
        ],
        "/v1/apps/{app_id}/keys/{key_id}" => [
            get: crate::tenant_api::get_app_key,
            delete: crate::tenant_api::revoke_app_key
        ],
        "/v1/apps/{app_id}/keys/{key_id}/rotate" => [
            post: crate::tenant_api::rotate_app_key
        ],
        "/v1/apps/{app_id}/oauth-clients" => [
            get: crate::tenant_api::list_app_oauth_clients,
            post: crate::tenant_api::create_app_oauth_client
        ],
        "/v1/apps/{app_id}/oauth-clients/{client_id}" => [
            get: crate::tenant_api::get_app_oauth_client,
            delete: crate::tenant_api::revoke_app_oauth_client
        ],
        "/v1/apps/{app_id}/oauth-clients/{client_id}/rotate" => [
            post: crate::tenant_api::rotate_app_oauth_client
        ],
        "/v1/apps/{app_id}/oauth-client-metadata" => [
            post: crate::oauth_registration::approve_client_metadata_document
        ],
        "/v1/apps/{app_id}/registration-tokens" => [
            get: crate::oauth_registration::list_registration_tokens,
            post: crate::oauth_registration::create_registration_token
        ],
        "/v1/apps/{app_id}/registration-tokens/{token_id}" => [
            get: crate::oauth_registration::get_registration_token,
            delete: crate::oauth_registration::revoke_registration_token
        ],
        "/v1/apps/{app_id}/destinations" => [
            get: crate::tenant_api::list_app_destinations
        ],
        "/v1/apps/{app_id}/speaker-sources" => [
            get: crate::tenant_api::list_app_speaker_sources
        ],
        "/v1/apps/{app_id}/limits" => [
            put: crate::tenant_api::update_app_limit
        ],
        "/v1/limits" => [get: crate::tenant_api::get_limits],
        "/v1/management-history" => [
            get: crate::tenant_api::list_management_history
        ],
        "/v1/usage" => [get: crate::reporting::get_usage],
        "/v1/costs" => [get: crate::reporting::get_costs],
        "/v1/recordings/{recording_id}/cost" => [
            get: crate::reporting::get_recording_cost
        ],
        "/v1/contacts" => [
            get: crate::email_messages::list_contacts,
            post: crate::email_messages::create_contact
        ],
        "/v1/contacts/{contact_id}" => [
            delete: crate::email_messages::delete_contact
        ],
        "/v1/contacts/{contact_id}/verify" => [
            post: crate::email_messages::resend_contact_verification
        ],
        "/v1/contacts/{contact_id}/preferences" => [
            get: crate::email_messages::get_contact_preferences,
            put: crate::email_messages::update_contact_preferences
        ],
        "/v1/email/messages" => [post: crate::email_messages::send_panel_message],
        "/v1/spend-limit" => [
            get: crate::spend::get_spend_limit,
            put: crate::spend::set_spend_limit,
            delete: crate::spend::delete_spend_limit
        ],
        "/v1/budget-alerts" => [
            get: crate::budget_alerts::get_budget_alerts,
            put: crate::budget_alerts::set_budget_alerts
        ],
        "/v1/budget-alerts/history" => [
            get: crate::budget_alerts::list_budget_alert_history
        ],
        "/v1/privacy/exports" => [post: crate::privacy::create_export],
        "/v1/privacy/deletions" => [post: crate::privacy::create_deletion],
        "/v1/privacy/jobs/{job_id}" => [get: crate::privacy::get_job],
        "/v1/privacy/jobs/{job_id}/retry" => [post: crate::privacy::retry_job],
        "/v1/privacy/exports/{job_id}/download" => [get: crate::privacy::download_export],
    )
}

fn register_admin_protected_routes(
    router: Router<AppState>,
    inventory: &mut Vec<(&'static str, &'static str)>,
) -> Router<AppState> {
    register_routes!(
        router,
        inventory,
        "/openapi/admin.json" => [get: crate::openapi::admin_openapi],
        "/v1/admin/tenants" => [
            get: crate::admin::list_tenants,
            post: crate::admin::create_tenant
        ],
        "/v1/admin/tenants/{tenant_id}" => [
            get: crate::admin::get_tenant,
            patch: crate::admin::update_tenant,
            delete: crate::admin::delete_tenant
        ],
        "/v1/admin/tenants/{tenant_id}/suspend" => [
            post: crate::admin::suspend_tenant
        ],
        "/v1/admin/tenants/{tenant_id}/activate" => [
            post: crate::admin::activate_tenant
        ],
        "/v1/admin/tenants/{tenant_id}/approve" => [
            post: crate::signup::approve_pending_tenant
        ],
        "/v1/admin/tenants/{tenant_id}/reject" => [
            post: crate::signup::reject_pending_tenant
        ],
        "/v1/admin/tenant-invites" => [
            get: crate::signup::list_tenant_invites,
            post: crate::signup::create_tenant_invite
        ],
        "/v1/admin/tenant-invites/{invite_id}" => [
            delete: crate::signup::revoke_tenant_invite
        ],
        "/v1/admin/tenants/{tenant_id}/keys" => [
            get: crate::admin::list_tenant_keys,
            post: crate::admin::create_tenant_key
        ],
        "/v1/admin/apps" => [
            get: crate::admin::list_apps,
            post: crate::admin::create_app
        ],
        "/v1/admin/apps/{app_id}" => [
            get: crate::admin::get_app,
            patch: crate::admin::update_app,
            delete: crate::admin::delete_app
        ],
        "/v1/admin/apps/{app_id}/keys" => [
            get: crate::admin::list_app_keys,
            post: crate::admin::create_app_key
        ],
        "/v1/admin/keys" => [get: crate::admin::list_keys],
        "/v1/admin/keys/{key_id}" => [
            get: crate::admin::get_key,
            patch: crate::admin::update_key,
            delete: crate::admin::revoke_key
        ],
        "/v1/admin/keys/{key_id}/rotate" => [post: crate::admin::rotate_key],
        "/v1/admin/credentials" => [
            get: crate::admin::list_admin_credentials,
            post: crate::admin::create_admin_credential
        ],
        "/v1/admin/credentials/{key_id}" => [
            get: crate::admin::get_admin_credential,
            patch: crate::admin::update_admin_credential,
            delete: crate::admin::revoke_admin_credential
        ],
        "/v1/admin/credentials/{key_id}/rotate" => [
            post: crate::admin::rotate_admin_credential
        ],
        "/v1/admin/apps/{app_id}/destinations" => [
            get: crate::admin::list_destinations,
            post: crate::admin::allow_destination
        ],
        "/v1/admin/apps/{app_id}/destinations/{name}" => [
            get: crate::admin::get_destination,
            put: crate::admin::put_destination,
            delete: crate::admin::delete_destination
        ],
        "/v1/admin/apps/{app_id}/speaker-sources" => [
            get: crate::admin::list_speaker_sources,
            post: crate::admin::allow_speaker_source
        ],
        "/v1/admin/apps/{app_id}/speaker-sources/{name}" => [
            get: crate::admin::get_speaker_source,
            put: crate::admin::put_speaker_source,
            delete: crate::admin::delete_speaker_source
        ],
        "/v1/admin/oidc-identities" => [
            get: crate::admin::list_oidc_identities,
            post: crate::admin::bind_oidc
        ],
        "/v1/admin/oidc-identities/{identity_id}" => [
            get: crate::admin::get_oidc_identity,
            patch: crate::admin::update_oidc_identity,
            delete: crate::admin::delete_oidc_identity
        ],
        "/v1/admin/worker-keys" => [
            get: crate::admin::list_worker_keys,
            post: crate::admin::create_worker_key
        ],
        "/v1/admin/worker-keys/{key_id}" => [
            get: crate::admin::get_worker_key,
            patch: crate::admin::update_worker_key,
            delete: crate::admin::revoke_worker_key
        ],
        "/v1/admin/worker-keys/{key_id}/rotate" => [
            post: crate::admin::rotate_worker_key
        ],
        "/v1/admin/quotas" => [
            get: crate::admin::list_quotas,
            post: crate::admin::set_quota
        ],
        "/v1/admin/quotas/{policy_id}" => [
            get: crate::admin::get_quota,
            patch: crate::admin::update_quota,
            delete: crate::admin::delete_quota
        ],
        "/v1/admin/audit" => [get: crate::admin::list_admin_audit],
        "/v1/admin/model-audit" => [get: crate::admin::list_admin_model_audit],
        "/v1/admin/usage" => [get: crate::admin_reporting::list_admin_usage],
        "/v1/admin/costs" => [get: crate::admin_reporting::list_admin_costs],
        "/v1/admin/costs/machines" => [
            get: crate::admin_reporting::list_admin_machine_costs
        ],
        "/v1/admin/costs/overhead" => [get: crate::admin_reporting::list_admin_overhead],
        "/v1/admin/performance" => [get: crate::admin_reporting::get_admin_performance],
        "/v1/admin/jobs" => [get: crate::admin_ops::list_admin_jobs],
        "/v1/admin/jobs/{job_id}" => [get: crate::admin_ops::get_admin_job],
        "/v1/admin/queues" => [get: crate::admin_ops::list_admin_work_queues],
        "/v1/admin/workers" => [get: crate::admin_ops::list_admin_workers],
        "/v1/admin/models" => [get: crate::admin_ops::list_admin_models],
        "/v1/admin/models/{model_id}" => [get: crate::admin_ops::get_admin_model],
        "/v1/admin/models/{model_id}/versions" => [
            get: crate::admin_ops::list_admin_model_versions
        ],
        "/v1/admin/model-evaluations" => [
            get: crate::admin_ops::list_admin_model_evaluations,
            post: crate::admin_ops::record_admin_model_evaluation
        ],
        "/v1/admin/model-shadows" => [get: crate::admin_ops::list_admin_model_shadows],
        "/v1/admin/models/{model_id}/promote" => [
            post: crate::admin_ops::promote_admin_model
        ],
        "/v1/admin/models/{model_id}/rollback" => [
            post: crate::admin_ops::rollback_admin_model
        ],
        "/v1/admin/cluster" => [get: crate::admin_ops::get_admin_cluster_state],
        "/v1/admin/tenants/{tenant_id}/spend-limit" => [
            get: crate::spend::get_admin_spend_limit,
            put: crate::spend::set_admin_spend_limit
        ],
        "/v1/admin/tenants/{tenant_id}/spend-period" => [
            put: crate::spend::set_admin_spend_period
        ],
        "/v1/admin/spend-defaults" => [
            get: crate::spend::get_admin_spend_defaults,
            put: crate::spend::update_admin_spend_defaults
        ],
        "/v1/admin/tenants/{tenant_id}/budget-alerts" => [
            get: crate::budget_alerts::get_admin_budget_alerts,
            put: crate::budget_alerts::set_admin_budget_alerts
        ],
        "/v1/admin/tenants/{tenant_id}/budget-alerts/history" => [
            get: crate::budget_alerts::list_admin_budget_alert_history
        ],
        "/v1/admin/settings" => [
            get: crate::admin_settings::get_settings,
            post: crate::admin_settings::save_settings
        ],
        "/v1/admin/settings/preview" => [post: crate::admin_settings::preview_settings],
        "/v1/admin/settings/restore/{version}" => [
            post: crate::admin_settings::restore_settings
        ],
        "/v1/admin/settings/history" => [get: crate::admin_settings::list_settings_history],
        "/v1/admin/settings/history/{version}" => [
            get: crate::admin_settings::get_settings_version
        ],
        "/v1/admin/settings/export" => [get: crate::admin_settings::export_settings],
        "/v1/admin/settings/status" => [get: crate::admin_settings::settings_status],
        "/v1/admin/tenants/{tenant_id}/settings" => [
            get: crate::admin_settings::get_tenant_settings,
            put: crate::admin_settings::put_tenant_settings,
            delete: crate::admin_settings::delete_tenant_settings
        ],
        "/v1/admin/oauth-clients" => [
            get: crate::oauth_admin::list_oauth_clients,
            post: crate::oauth_admin::create_oauth_client
        ],
        "/v1/admin/oauth-clients/{client_id}" => [
            get: crate::oauth_admin::get_oauth_client,
            delete: crate::oauth_admin::revoke_oauth_client
        ],
        "/v1/admin/oauth-clients/{client_id}/rotate" => [
            post: crate::oauth_admin::rotate_oauth_client
        ],
        "/v1/admin/email/stats" => [get: crate::admin_email::email_stats],
        "/v1/admin/email/suppressions" => [get: crate::admin_email::list_suppressions],
        "/v1/admin/email/suppressions/{address_hash}" => [
            delete: crate::admin_email::clear_suppression
        ],
    )
}

fn attach_docs(router: Router<AppState>, admin_docs: bool) -> Router<AppState> {
    let router = router
        .route("/docs", get(crate::docs::public_docs))
        .route("/docs/assets/swagger-ui.css", get(crate::docs::swagger_css))
        .route(
            "/docs/assets/swagger-ui-bundle.js",
            get(crate::docs::swagger_bundle),
        );
    if admin_docs {
        router.route("/admin/docs", get(crate::docs::admin_docs))
    } else {
        router
    }
}

fn admin_auth_layer(router: Router<AppState>, state: &AppState) -> Router<AppState> {
    router.route_layer(middleware::from_fn_with_state(state.clone(), authenticate))
}

/// Builds the router and route inventory for same-listener serving.
#[doc(hidden)]
pub fn router_with_inventory(state: AppState) -> (Router, Vec<(&'static str, &'static str)>) {
    let mut inventory = Vec::new();
    let protected = register_non_admin_protected_routes(Router::new(), &mut inventory);
    let protected = register_admin_protected_routes(protected, &mut inventory);
    let protected = admin_auth_layer(protected, &state);
    let public = register_public_routes(Router::new(), &mut inventory);
    let router = Router::new().merge(public).merge(protected);
    let router = attach_docs(router, true)
        .layer(CorsLayer::very_permissive())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            report_settings_version,
        ))
        .layer(middleware::from_fn(
            sap_telemetry::axum_support::track_http_request,
        ))
        .with_state(state);
    (router, inventory)
}

pub fn router(state: AppState) -> Router {
    router_with_inventory(state).0
}

/// Serves public and app routes only; admin routes are omitted.
pub fn router_without_admin(state: AppState) -> Router {
    let mut inventory = Vec::new();
    let protected = register_non_admin_protected_routes(Router::new(), &mut inventory);
    let protected = admin_auth_layer(protected, &state);
    let public = register_public_routes(Router::new(), &mut inventory);
    let router = Router::new().merge(public).merge(protected);
    attach_docs(router, false)
        .layer(CorsLayer::very_permissive())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            report_settings_version,
        ))
        .with_state(state)
}

/// Serves only admin routes and admin documentation on a private listener.
pub fn admin_router(state: AppState) -> Router {
    let mut inventory = Vec::new();
    let protected = register_admin_protected_routes(Router::new(), &mut inventory);
    let protected = admin_auth_layer(protected, &state);
    let router = Router::new()
        .merge(protected)
        .route("/health", get(health))
        .route("/ready", get(ready));
    attach_docs(router, true)
        .layer(CorsLayer::very_permissive())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            report_settings_version,
        ))
        .with_state(state)
}

async fn report_settings_version(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let mut response = next.run(request).await;
    let version = state.settings.applied_version().await;
    if let Ok(value) = HeaderValue::from_str(&version.to_string()) {
        response
            .headers_mut()
            .insert("x-sap-settings-version", value);
    }
    response
}

fn apply_reported_actor(
    headers: &HeaderMap,
    caller: &mut crate::auth::Caller,
) -> Result<(), ApiError> {
    let Some(value) = headers.get("x-sap-actor") else {
        return Ok(());
    };
    let value = value
        .to_str()
        .map_err(|_| ApiError::BadRequest("invalid reported actor".into()))?
        .trim();
    if value.is_empty() || value.chars().count() > 512 {
        return Err(ApiError::BadRequest(
            "reported actor must contain 1 to 512 characters".into(),
        ));
    }
    caller.reported_actor = Some(value.to_owned());
    Ok(())
}

async fn authenticate(State(state): State<AppState>, mut request: Request, next: Next) -> Response {
    let source = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(address)| address.ip().to_string())
        .unwrap_or_else(|| "unknown".into());
    let source_key = format!("source:{source}");
    if let Some((key, value)) =
        crate::recording_credentials::query_credential(request.uri().query())
    {
        let failure_key = format!(
            "{source}:query:{key}:{:?}",
            crate::auth::hash_credential(&value)
        );
        for key in [&source_key, &failure_key] {
            if state
                .store
                .auth_failure_limited(key, 20)
                .await
                .unwrap_or(false)
            {
                return ApiError::RateLimited.into_response();
            }
        }
        let _ = state.store.record_auth_failure(&source_key).await;
        let _ = state.store.record_auth_failure(&failure_key).await;
        return ApiError::Unauthorized.into_response();
    }
    let authorization = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let path = request.uri().path().to_owned();
    let admin_path = is_admin_path(&path);
    let method = request.method().as_str().to_owned();
    let is_websocket = request
        .headers()
        .get(header::UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    let pending_ws = !state.auth.is_disabled()
        && authorization.is_none()
        && is_websocket
        && crate::recording_credentials::is_ws_auth_path(&path);
    let failure_key = if let Some(authorization) = authorization.as_deref() {
        format!("{source}:{:?}", crate::auth::hash_credential(authorization))
    } else {
        format!("{source}:{:?}", crate::auth::hash_credential("missing"))
    };
    for key in [&source_key, &failure_key] {
        if state
            .store
            .auth_failure_limited(key, 20)
            .await
            .unwrap_or(false)
        {
            return ApiError::RateLimited.into_response();
        }
    }
    if pending_ws {
        request
            .extensions_mut()
            .insert(ClientSource(source.clone()));
        return next.run(request).await;
    }
    if let Some(token) = authorization
        .as_deref()
        .and_then(|value| value.strip_prefix("Bearer "))
        && token.starts_with("sapt_")
    {
        let Some((resource_kind, resource_id, operation)) =
            crate::recording_credentials::capability_target(&path, &method)
        else {
            let _ = state.store.record_auth_failure(&source_key).await;
            let _ = state.store.record_auth_failure(&failure_key).await;
            return ApiError::Unauthorized.into_response();
        };
        let origin = request
            .headers()
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        match state
            .auth
            .authenticate_capability(
                token,
                resource_kind,
                resource_id,
                operation,
                origin.as_deref(),
            )
            .await
        {
            Ok(mut caller) => {
                if let Err(error) = apply_user_reference(&mut caller, request.headers()) {
                    return error.into_response();
                }
                if let Err(error) = enforce_user_deletion(&state, &caller, &path).await {
                    return error.into_response();
                }
                if let Ok(owner) = caller.owner() {
                    let user_ref = caller.user_ref().map(str::to_owned);
                    match state
                        .store
                        .check_rate_limit(
                            owner,
                            user_ref.as_deref(),
                            crate::quotas::REQUESTS_PER_MINUTE,
                        )
                        .await
                    {
                        Ok(sap_store::RateLimitDecision::Allowed) => {}
                        Ok(sap_store::RateLimitDecision::Limited) => {
                            return ApiError::RateLimited.into_response();
                        }
                        Err(error) => return ApiError::from(error).into_response(),
                    }
                }
                request
                    .extensions_mut()
                    .insert(ClientSource(source.clone()));
                request.extensions_mut().insert(caller);
                return next.run(request).await;
            }
            Err(error) => {
                let _ = state.store.record_auth_failure(&source_key).await;
                let _ = state.store.record_auth_failure(&failure_key).await;
                return error.into_response();
            }
        }
    }
    match state.auth.authenticate(authorization.as_deref()).await {
        Ok(mut caller) => {
            if caller.oauth_client && admin_path {
                return ApiError::Forbidden.into_response();
            }
            if let Err(error) = apply_reported_actor(request.headers(), &mut caller) {
                return error.into_response();
            }
            if let Err(error) = apply_user_reference(&mut caller, request.headers()) {
                return error.into_response();
            }
            if let Err(error) = enforce_user_deletion(&state, &caller, &path).await {
                return error.into_response();
            }
            if let Ok(owner) = caller.owner() {
                let user_ref = caller.user_ref().map(str::to_owned);
                match state
                    .store
                    .check_rate_limit(
                        owner,
                        user_ref.as_deref(),
                        crate::quotas::REQUESTS_PER_MINUTE,
                    )
                    .await
                {
                    Ok(sap_store::RateLimitDecision::Allowed) => {}
                    Ok(sap_store::RateLimitDecision::Limited) => {
                        return ApiError::RateLimited.into_response();
                    }
                    Err(error) => return ApiError::from(error).into_response(),
                }
            }
            request
                .extensions_mut()
                .insert(ClientSource(source.clone()));
            request.extensions_mut().insert(caller);
            next.run(request).await
        }
        Err(error) => {
            let _ = state.store.record_auth_failure(&source_key).await;
            let _ = state.store.record_auth_failure(&failure_key).await;
            error.into_response()
        }
    }
}

async fn enforce_user_deletion(
    state: &AppState,
    caller: &crate::auth::Caller,
    path: &str,
) -> Result<(), ApiError> {
    if path.starts_with("/v1/privacy/") {
        return Ok(());
    }
    let Ok(owner) = caller.owner() else {
        return Ok(());
    };
    let Some(user_ref) = caller.user_ref() else {
        return Ok(());
    };
    if state
        .store
        .user_deletion_pending(owner, user_ref)
        .await
        .map_err(ApiError::from)?
    {
        return Err(ApiError::Conflict("user deletion is in progress".into()));
    }
    Ok(())
}

fn apply_user_reference(
    caller: &mut crate::auth::Caller,
    headers: &HeaderMap,
) -> Result<(), ApiError> {
    if caller.grant().is_some() || caller.capability.is_some() {
        return Ok(());
    }
    let Some(value) = headers.get(crate::auth::USER_REFERENCE_HEADER) else {
        return Ok(());
    };
    let value = value
        .to_str()
        .map_err(|_| ApiError::BadRequest("invalid user reference".into()))?;
    if value.trim().is_empty() || value.chars().count() > 512 {
        return Err(ApiError::BadRequest(
            "user reference must contain 1 to 512 characters".into(),
        ));
    }
    if caller.user_reference.is_none() {
        caller.user_reference = Some(value.to_owned());
    }
    Ok(())
}

fn is_admin_path(path: &str) -> bool {
    path == "/openapi/admin.json" || path == "/v1/admin" || path.starts_with("/v1/admin/")
}

#[utoipa::path(
    get,
    path = "/health",
    operation_id = "health",
    tag = "system",
    summary = "Check server health",
    responses((status = 200, description = "Successful response"))
)]
async fn health() -> &'static str {
    "ok"
}

#[utoipa::path(
    get,
    path = "/ready",
    operation_id = "ready",
    tag = "system",
    summary = "Check server readiness",
    responses((status = 200, description = "Successful response"))
)]
async fn ready(State(state): State<AppState>) -> (StatusCode, &'static str) {
    match crate::health::readiness(state.pipeline.as_ref(), &state.shutdown) {
        Ok(()) => (StatusCode::OK, "ready"),
        Err(reason) => (StatusCode::SERVICE_UNAVAILABLE, reason),
    }
}

#[utoipa::path(
    get,
    path = "/v1/cluster/metrics",
    operation_id = "clusterMetrics",
    tag = "system",
    summary = "Read per-model cluster metrics",
    responses((status = 200, description = "Successful response"))
)]
async fn cluster_metrics(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<Value>, ApiError> {
    caller.require(Action::MetricsRead)?;
    let metrics = state
        .cluster
        .as_ref()
        .map(sap_cluster::ClusterHandle::metrics)
        .unwrap_or_default();
    let value =
        serde_json::to_value(metrics).map_err(|error| ApiError::Internal(error.to_string()))?;
    Ok(Json(value))
}

#[utoipa::path(
    get,
    path = "/metrics",
    operation_id = "metrics",
    tag = "system",
    summary = "Prometheus metrics including GPU worker model health",
    responses((status = 200, description = "Prometheus text exposition format", body = String))
)]
async fn metrics(State(state): State<AppState>) -> impl IntoResponse {
    let body = crate::health::metrics_body(
        state.pipeline.as_ref(),
        Some(&state.scheduling),
        Some(&state.store),
    )
    .await;
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], body)
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct UploadQuery {
    pub destination: Option<String>,
}

#[utoipa::path(
    post,
    path = "/v1/audio",
    operation_id = "uploadAudio",
    tag = "audio",
    summary = "Upload complete audio",
    params(UploadQuery),
    request_body(content = inline(crate::wire::BinaryBody), content_type = "application/octet-stream"),
    responses((status = 200, description = "Successful response", body = crate::wire::UploadedAudio))
)]
async fn upload_audio(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Query(query): Query<UploadQuery>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<Value>, ApiError> {
    caller.require(Action::AudioWrite)?;
    let owner = caller.owner()?;
    let destination = query
        .destination
        .unwrap_or_else(|| state.audio_stores.default_name().to_owned());
    if !state
        .store
        .destination_allowed(owner.app_id, &destination)
        .await?
    {
        return Err(ApiError::Forbidden);
    }
    let mut policy = json!({});
    let requirements = crate::compliance::resolve_policy(&state, &caller, &mut policy).await?;
    crate::compliance::validate_backends(&state, caller.tenant_id, &requirements).await?;
    let mut audit_records =
        crate::audit::plan_session_audit(&state, &requirements, &policy, None, None, None).await?;
    let content_length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value >= 0)
        .ok_or_else(|| ApiError::BadRequest("content-length is required".into()))?;
    let user_ref = caller.user_ref().map(str::to_owned);
    let expected_cost = crate::spend::expected_upload_cost(
        &state,
        owner.tenant_id,
        u64::try_from(content_length).unwrap_or(0),
    )
    .await;
    let reservation = crate::quotas::Reservation::create_with_cost(
        &state,
        owner,
        user_ref.as_deref(),
        "uploaded_bytes_month",
        content_length,
        300,
        expected_cost,
    )
    .await?;
    let audio_store = state
        .audio_stores
        .get(&destination)
        .ok_or_else(|| ApiError::BadRequest(format!("unknown destination '{destination}'")))?;
    let media_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let id = AudioObjectId::new();
    let key = id.to_string();
    crate::metering::begin_object_upload(
        &state.store,
        owner,
        user_ref.as_deref(),
        &destination,
        &key,
        sap_store::StorageObjectKind::Audio,
        None,
        None,
    )
    .await;
    let stream = body
        .into_data_stream()
        .map_err(|error| io::Error::other(error.to_string()));
    let mut reader = StreamReader::new(stream);
    let stored = match audio_store.put(&key, &mut reader).await {
        Ok(stored) => stored,
        Err(error) => {
            let _ = state.store.abort_storage_object(&destination, &key).await;
            return Err(ApiError::Internal(error.to_string()));
        }
    };
    let size_bytes = match i64::try_from(stored.size) {
        Ok(size_bytes) => size_bytes,
        Err(_) => {
            let _ = audio_store.delete(&key).await;
            let _ = state.store.abort_storage_object(&destination, &key).await;
            return Err(ApiError::Internal("audio object is too large".into()));
        }
    };
    let audio = AudioObject {
        id,
        destination: destination.clone(),
        object_key: key.clone(),
        media_type: media_type.clone(),
        size_bytes,
    };
    let session_id = match state
        .store
        .create_session(
            owner,
            &destination,
            sap_domain::DraftMode::Server,
            &media_type,
            policy.clone(),
        )
        .await
    {
        Ok(session_id) => session_id,
        Err(error) => {
            let _ = audio_store.delete(&key).await;
            let _ = state.store.abort_storage_object(&destination, &key).await;
            return Err(error.into());
        }
    };
    for record in &mut audit_records {
        record.session_id = Some(session_id);
    }
    if let Some(user_ref) = user_ref.as_deref()
        && let Err(error) = state
            .store
            .set_session_user_ref(owner, session_id, user_ref)
            .await
    {
        let _ = state.store.delete_session(owner, session_id).await;
        let _ = audio_store.delete(&key).await;
        let _ = state.store.abort_storage_object(&destination, &key).await;
        return Err(error.into());
    }
    if let Err(error) = crate::audit::append_session_audit(&state, owner, &audit_records).await {
        crate::recordings::delete_session_and_objects(&state, owner, session_id).await;
        let _ = audio_store.delete(&key).await;
        let _ = state.store.abort_storage_object(&destination, &key).await;
        return Err(error);
    }
    let recording_id = match state
        .store
        .create_recording(
            owner,
            session_id,
            sap_domain::RecordingSource::Upload,
            None,
            Some(size_bytes),
            None,
        )
        .await
    {
        Ok(recording_id) => recording_id,
        Err(error) => {
            crate::recordings::delete_session_and_objects(&state, owner, session_id).await;
            let _ = audio_store.delete(&key).await;
            let _ = state.store.abort_storage_object(&destination, &key).await;
            return Err(error.into());
        }
    };
    if let Err(error) = state
        .store
        .create_audio_linked(owner, &audio, session_id)
        .await
    {
        let _ = state.store.delete_recording(owner, recording_id).await;
        let _ = audio_store.delete(&key).await;
        let _ = state.store.abort_storage_object(&destination, &key).await;
        return Err(error.into());
    }
    state
        .store
        .append_usage_record(
            &sap_store::NewUsageRecord::new(
                owner,
                "upload_audio",
                sap_domain::usage_dimensions::BYTES,
                size_bytes as f64,
                sap_domain::UsageQuality::Measured,
            )
            .key(format!("upload:{recording_id}:bytes"))
            .user_ref(user_ref.as_deref())
            .session(session_id.0)
            .recording(recording_id.0)
            .resource("recording", recording_id.0),
        )
        .await?;
    reservation.settle(size_bytes).await?;
    crate::metering::record_network(
        &state.store,
        owner,
        "upload",
        sap_domain::NetworkDirection::In,
        state.audio_stores.classifier().client_class,
        u64::try_from(size_bytes).unwrap_or(0),
        None,
        user_ref.as_deref(),
        None,
        Some(session_id.0),
        Some(recording_id.0),
        None,
        None,
        format!("network:upload:recording:{recording_id}:in"),
    )
    .await;
    Ok(Json(json!({
        "id": id,
        "size_bytes": size_bytes,
        "recording_id": recording_id,
    })))
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateJob {
    #[schema(value_type = Uuid)]
    audio_id: AudioObjectId,
    #[serde(default)]
    #[schema(value_type = crate::wire::TranscribePolicy)]
    policy: Value,
    #[serde(default)]
    #[schema(nullable = false)]
    queue: Option<String>,
    #[serde(default)]
    #[schema(nullable = false)]
    priority: Option<i16>,
}

#[utoipa::path(
    post,
    path = "/v1/jobs",
    operation_id = "createJob",
    tag = "jobs",
    summary = "Create a transcription job",
    params(crate::wire::IdempotencyKeyHeader),
    request_body = CreateJob,
    responses((status = 200, description = "Successful response", body = crate::wire::CreatedJob))
)]
async fn create_job(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    caller.require(Action::JobsCreate)?;
    let owner = caller.owner()?;
    let key = crate::idempotency::key(&headers)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let fingerprint = crate::idempotency::fingerprint(&body);
    crate::idempotency::precheck(
        &state.store,
        owner,
        "jobs.create",
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let request: CreateJob = crate::idempotency::parse_json(&headers, &body)
        .map_err(|message| ApiError::BadRequest(message.into()))?;
    let mut policy = if request.policy.is_null() {
        json!({})
    } else {
        request.policy
    };
    sap_processing::normalize_policy_json(&mut policy).map_err(ApiError::BadRequest)?;
    let requirements = crate::compliance::resolve_policy(&state, &caller, &mut policy).await?;
    crate::speaker_sources::validate_policy(&state, owner, &mut policy, &requirements).await?;
    crate::compliance::validate_backends(&state, caller.tenant_id, &requirements).await?;
    let mut audit_records =
        crate::audit::plan_session_audit(&state, &requirements, &policy, None, None, None).await?;
    let queue = request.queue.unwrap_or_else(|| "default".into());
    let priority = request.priority.unwrap_or(0);
    let user_ref = caller.user_ref().map(str::to_owned);
    let expected_cost = crate::spend::expected_job_cost(&state, owner, request.audio_id).await;
    let Some(key) = key else {
        let reservation_id = Uuid::now_v7();
        let sinks = state.audit.sink_names();
        let mut tx = state
            .store
            .pool()
            .begin()
            .await
            .map_err(sap_store::StoreError::from)?;
        sap_store::reserve_quota_in_tx_with_spend(
            &mut tx,
            reservation_id,
            owner,
            user_ref.as_deref(),
            &[sap_store::QuotaRequest {
                dimension: "concurrent_jobs".into(),
                amount: 1,
            }],
            86_400,
            expected_cost,
        )
        .await?;
        let id = sap_store::create_job_in_tx_with_user_ref(
            &mut tx,
            owner,
            request.audio_id,
            policy,
            &queue,
            priority,
            user_ref.as_deref(),
        )
        .await
        .map_err(map_job_error)?;
        for record in &mut audit_records {
            record.job_id = Some(id);
        }
        sap_store::append_model_audit_tx(&mut tx, owner, &audit_records, &sinks).await?;
        sap_store::set_job_quota_reservation_tx(&mut tx, owner, id, reservation_id).await?;
        tx.commit().await.map_err(sap_store::StoreError::from)?;
        return Ok(Json(json!({"id": id, "queue": queue, "priority": priority})).into_response());
    };

    let reservation_id = Uuid::now_v7();
    let sinks = state.audit.sink_names();
    let result = state
        .store
        .idempotent(owner, "jobs.create", &key, &fingerprint, |tx| {
            let audit_records = audit_records.clone();
            let sinks = sinks.clone();
            let user_ref = user_ref.clone();
            Box::pin(async move {
                sap_store::reserve_quota_in_tx_with_spend(
                    tx,
                    reservation_id,
                    owner,
                    user_ref.as_deref(),
                    &[sap_store::QuotaRequest {
                        dimension: "concurrent_jobs".into(),
                        amount: 1,
                    }],
                    86_400,
                    expected_cost,
                )
                .await?;
                let id = sap_store::create_job_in_tx_with_user_ref(
                    tx,
                    owner,
                    request.audio_id,
                    policy,
                    &queue,
                    priority,
                    user_ref.as_deref(),
                )
                .await?;
                let mut audit_records = audit_records;
                for record in &mut audit_records {
                    record.job_id = Some(id);
                }
                sap_store::append_model_audit_tx(tx, owner, &audit_records, &sinks).await?;
                sap_store::set_job_quota_reservation_tx(tx, owner, id, reservation_id).await?;
                let body = serde_json::to_vec(&json!({
                    "id": id,
                    "queue": queue,
                    "priority": priority
                }))
                .map_err(|error| sap_store::StoreError::InvalidData(error.to_string()))?;
                Ok((StatusCode::OK.as_u16(), body))
            })
        })
        .await
        .map_err(map_job_error)?;
    crate::idempotency::json_response(result.status, result.body)
}

fn map_job_error(error: sap_store::StoreError) -> ApiError {
    match error {
        sap_store::StoreError::Validation(message) => ApiError::BadRequest(message),
        other => ApiError::from(other),
    }
}

#[utoipa::path(
    get,
    path = "/v1/jobs/{job_id}",
    operation_id = "getJob",
    tag = "jobs",
    summary = "Get a job",
    params(("job_id" = Uuid, Path)),
    responses((status = 200, description = "Successful response", body = crate::wire::Job))
)]
async fn get_job(
    State(state): State<AppState>,
    AuthCaller(caller): AuthCaller,
    Path(job_id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    caller.require(Action::JobsRead)?;
    let owner = caller.owner()?;
    let snapshot = state
        .store
        .get_job(owner, JobId(job_id))
        .await?
        .ok_or_else(|| ApiError::NotFound("job not found".into()))?;
    let mut result = snapshot.result;
    if let Some(result) = &mut result
        && result.get("utterances").is_some()
    {
        crate::wire::filter_echo_json(result, false);
    }
    Ok(Json(json!({
        "id": snapshot.job.id,
        "audio_id": snapshot.job.audio_id,
        "status": snapshot.job.status,
        "result": result,
        "error": snapshot.last_error,
    })))
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ApiError {
    #[error("unauthorized")]
    Unauthorized,
    #[error("forbidden")]
    Forbidden,
    #[error("{0}")]
    ForbiddenMessage(String),
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    NotFound(String),
    #[error("quota exceeded: {dimension}")]
    QuotaExceeded {
        dimension: String,
        retry_at: Option<String>,
        hard: bool,
    },
    #[error("spend limit exceeded; resets at {reset_at}")]
    SpendLimitExceeded { reset_at: String },
    #[error("rate limited")]
    RateLimited,
    #[error("dollar amounts are disabled on this deployment")]
    DollarAmountsDisabled,
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    Upstream(String),
    #[error("internal server error")]
    Internal(String),
}

impl From<sap_store::StoreError> for ApiError {
    fn from(error: sap_store::StoreError) -> Self {
        match error {
            sap_store::StoreError::NotFound(message) => Self::NotFound(message),
            sap_store::StoreError::Validation(message) => Self::BadRequest(message),
            sap_store::StoreError::Conflict(message) => Self::Conflict(message),
            sap_store::StoreError::Forbidden(_) => Self::Forbidden,
            sap_store::StoreError::QuotaExceeded {
                dimension,
                retry_at,
                hard,
            } => Self::QuotaExceeded {
                dimension,
                retry_at,
                hard,
            },
            sap_store::StoreError::SpendLimitExceeded { reset_at } => {
                Self::SpendLimitExceeded { reset_at }
            }
            sap_store::StoreError::Database(error) => {
                if let Some(message) = error.as_database_error().map(|db| db.message())
                    && let Some(dimension) = message.strip_prefix("quota_exceeded:")
                {
                    return Self::QuotaExceeded {
                        dimension: dimension.to_owned(),
                        retry_at: None,
                        hard: false,
                    };
                }
                Self::Internal(error.to_string())
            }
            other => Self::Internal(other.to_string()),
        }
    }
}

impl From<AuthError> for ApiError {
    fn from(error: AuthError) -> Self {
        match error {
            AuthError::Unauthorized => Self::Unauthorized,
            AuthError::Forbidden => Self::Forbidden,
            AuthError::TenantInactive => Self::Forbidden,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            Self::QuotaExceeded {
                dimension,
                retry_at,
                hard,
            } => {
                let status = if hard {
                    StatusCode::FORBIDDEN
                } else {
                    StatusCode::TOO_MANY_REQUESTS
                };
                let mut response = (
                    status,
                    Json(json!({
                        "error": "quota_exceeded",
                        "dimension": dimension,
                        "retry_at": retry_at,
                    })),
                )
                    .into_response();
                if !hard {
                    response
                        .headers_mut()
                        .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
                }
                response
            }
            Self::SpendLimitExceeded { reset_at } => (
                StatusCode::PAYMENT_REQUIRED,
                Json(json!({
                    "error": "spend_limit_exceeded",
                    "reset_at": reset_at,
                })),
            )
                .into_response(),
            Self::RateLimited => {
                let mut response = (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({"error": "rate_limited"})),
                )
                    .into_response();
                response
                    .headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
                response
            }
            Self::DollarAmountsDisabled => (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": "dollar_amounts_disabled",
                    "message": "dollar amounts are disabled on this deployment; use /v1/usage"
                })),
            )
                .into_response(),
            other => {
                let (status, message) = match other {
                    Self::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized".to_owned()),
                    Self::Forbidden => (StatusCode::FORBIDDEN, "forbidden".to_owned()),
                    Self::ForbiddenMessage(message) => (StatusCode::FORBIDDEN, message),
                    Self::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
                    Self::Conflict(message) => (StatusCode::CONFLICT, message),
                    Self::NotFound(message) => (StatusCode::NOT_FOUND, message),
                    Self::Unavailable(message) => (StatusCode::SERVICE_UNAVAILABLE, message),
                    Self::Upstream(message) => (StatusCode::BAD_GATEWAY, message),
                    Self::Internal(message) => {
                        tracing::error!(%message, "API request failed");
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "internal server error".to_owned(),
                        )
                    }
                    Self::QuotaExceeded { .. }
                    | Self::SpendLimitExceeded { .. }
                    | Self::RateLimited
                    | Self::DollarAmountsDisabled => unreachable!(),
                };
                (status, Json(json!({"error": message}))).into_response()
            }
        }
    }
}
