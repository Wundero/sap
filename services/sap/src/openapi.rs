//! OpenAPI documents for the public app API and the separate admin API.

use axum::Json;
use axum::extract::State;
use serde_json::Value;
use utoipa::openapi::response::Response;
use utoipa::openapi::security::{Http, HttpAuthScheme, SecurityRequirement, SecurityScheme};
use utoipa::{Modify, OpenApi};

use crate::api::{ApiError, AppState};
use crate::auth::{Action, AuthCaller};

#[derive(OpenApi)]
#[openapi(
    info(title = "SAP API", version = "1.0.0"),
    servers((url = "/")),
    paths(
        crate::api::health,
        crate::api::ready,
        crate::api::cluster_metrics,
        crate::reporting::get_usage,
        crate::reporting::get_costs,
        crate::reporting::get_recording_cost,
        crate::api::metrics,
        crate::openapi::public_openapi,
        crate::models::manifest,
        crate::models::serve_file,
        crate::api::upload_audio,
        crate::api::create_job,
        crate::api::get_job,
        crate::audit::list_audit_records,
        crate::session::create_session,
        crate::session::get_session,
        crate::session::attach_stream,
        crate::session::get_transcript,
        crate::recordings::create_recording,
        crate::recordings::create_grant,
        crate::recordings::list_recordings,
        crate::recordings::get_recording,
        crate::recordings::delete_recording,
        crate::recordings::get_transcript,
        crate::recordings::get_revisions,
        crate::recordings::get_audio,
        crate::recordings::transcribe_again,
        crate::recordings::get_events,
        crate::recordings::upload_http_chunk,
        crate::recordings::finalize_http,
        crate::recording_stream::attach_recording_stream,
        crate::recording_stream::attach_events_stream,
        crate::snippets::create_speaker,
        crate::snippets::create_speaker_grant,
        crate::snippets::get_speaker,
        crate::snippets::add_sample,
        crate::snippets::delete_sample,
        crate::snippets::delete_speaker,
        crate::tts::tts_stream,
        crate::tts::create_tts_resource,
        crate::tts::create_tts_grant,
        crate::tts::tts_stream_existing,
        crate::tts::cancel_tts,
        crate::conversations::create_conversation,
        crate::conversations::create_conversation_grant,
        crate::conversations::get_conversation,
        crate::conversations::stop_conversation,
        crate::conversations::create_turn,
        crate::conversations::turn_audio,
        crate::conversations::attach_stream,
        crate::grants::revoke_grant,
        crate::grants::create_live_ticket,
        crate::webhooks::create_endpoint,
        crate::webhooks::list_endpoints,
        crate::webhooks::delete_endpoint,
        crate::webhooks::verify_endpoint,
        crate::webhooks::rotate_secret,
        crate::webhooks::list_deliveries,
        crate::webhooks::redeliver,
        crate::tenant_api::list_apps,
        crate::tenant_api::create_app,
        crate::tenant_api::get_app,
        crate::tenant_api::update_app,
        crate::tenant_api::delete_app,
        crate::tenant_api::get_app_deletion_impact,
        crate::tenant_api::list_app_keys,
        crate::tenant_api::create_app_key,
        crate::tenant_api::get_app_key,
        crate::tenant_api::revoke_app_key,
        crate::tenant_api::rotate_app_key,
        crate::tenant_api::list_app_oauth_clients,
        crate::tenant_api::create_app_oauth_client,
        crate::tenant_api::get_app_oauth_client,
        crate::tenant_api::revoke_app_oauth_client,
        crate::tenant_api::rotate_app_oauth_client,
        crate::tenant_api::list_app_destinations,
        crate::tenant_api::list_app_speaker_sources,
        crate::tenant_api::get_limits,
        crate::tenant_api::update_app_limit,
        crate::tenant_api::list_management_history,
        crate::oauth_registration::create_registration_token,
        crate::oauth_registration::list_registration_tokens,
        crate::oauth_registration::get_registration_token,
        crate::oauth_registration::revoke_registration_token,
        crate::oauth_registration::approve_client_metadata_document,
        crate::oauth::authorization_server_metadata,
        crate::oauth::token,
        crate::oauth::authorize,
        crate::oauth_registration::register_oauth_client,
        crate::oauth_registration::get_registered_oauth_client,
        crate::oauth_registration::update_registered_oauth_client,
        crate::oauth_registration::delete_registered_oauth_client,
        crate::email_messages::list_contacts,
        crate::email_messages::create_contact,
        crate::email_messages::delete_contact,
        crate::email_messages::resend_contact_verification,
        crate::email_messages::get_contact_preferences,
        crate::email_messages::update_contact_preferences,
        crate::email_messages::send_panel_message,
        crate::email_messages::confirm_email_verification,
        crate::email_messages::unsubscribe_email,
        crate::signup::start_signup,
        crate::signup::recover_signup,
        crate::signup::signup_options,
        crate::spend::get_spend_limit,
        crate::spend::set_spend_limit,
        crate::spend::delete_spend_limit,
        crate::budget_alerts::get_budget_alerts,
        crate::budget_alerts::set_budget_alerts,
        crate::budget_alerts::list_budget_alert_history,
        crate::privacy::create_export,
        crate::privacy::create_deletion,
        crate::privacy::get_job,
        crate::privacy::retry_job,
        crate::privacy::download_export,
        crate::privacy::download_audio
    ),
    components(schemas(
        crate::api::CreateJob,
        crate::reporting::UsageReportRow,
        crate::reporting::UsageReportResponse,
        crate::reporting::CostReportRow,
        crate::reporting::CostReportResponse,
        crate::reporting::RecordingCostStatus,
        crate::reporting::RecordingCostAdjustment,
        crate::reporting::RecordingCostResponse,
        crate::session::CreateSession,
        crate::recordings::CreateRecording,
        crate::recordings::RetryRequest,
        crate::recordings::FinalizeRequest,
        crate::snippets::CreateSpeaker,
        crate::conversations::CreateConversation,
        crate::conversations::CreateTurn,
        crate::tts::TtsRequest,
        crate::tts::CreateTtsResource,
        crate::grants::NewGrant,
        crate::wire::CreateWebhookEndpoint,
        crate::wire::CreateLiveTicket,
        crate::wire::WebhookEventType,
        crate::wire::AddedSpeakerSample,
        crate::wire::ChunkAck,
        crate::wire::Conversation,
        crate::wire::CreatedConversation,
        crate::wire::CandidateNames,
        crate::wire::ChannelSpeakers,
        crate::wire::CreatedGrant,
        crate::wire::CreatedJob,
        crate::wire::CreatedRecording,
        crate::wire::CreatedSession,
        crate::wire::CreatedSpeaker,
        crate::wire::CreatedTtsResource,
        crate::wire::CreatedTurn,
        crate::wire::CreatedWebhookEndpoint,
        crate::wire::ModelAuditRecord,
        crate::wire::ModelAuditRecordList,
        sap_domain::DraftAnnotation,
        sap_domain::TrackRef,
        sap_domain::TrackRelationship,
        sap_domain::CorrectionEvent,
        sap_domain::CorrectionSpan,
        crate::wire::Job,
        crate::wire::JobCreatedEventData,
        crate::wire::JobEventData,
        crate::wire::JobIds,
        crate::wire::LiveTicket,
        crate::wire::ModelDescriptor,
        crate::wire::ModelFileDescriptor,
        crate::wire::ModelManifest,
        crate::wire::OpenApiDocument,
        crate::wire::CompliancePolicy,
        crate::wire::CompliancePolicyInput,
        crate::wire::Policy,
        crate::wire::PolicyInput,
        crate::wire::SpeakerSourceSelection,
        crate::wire::TranscribePolicy,
        sap_domain::KeytermEntry,
        sap_domain::KeytermMatch,
        sap_domain::FindReplaceEntry,
        crate::wire::RollingCorrectionConfig,
        crate::wire::Recording,
        crate::wire::RecordingEvent,
        crate::wire::RecordingEvents,
        crate::wire::RecordingPage,
        crate::wire::RecordingPart,
        crate::wire::RecordingSummary,
        crate::wire::RecordingTranscript,
        crate::wire::RecordingTranscriptPart,
        crate::wire::RedeliveredWebhook,
        crate::wire::RevokedGrant,
        crate::wire::RotateWebhookSecretResult,
        crate::wire::Session,
        crate::wire::SessionClosedEventData,
        crate::wire::SpendLimitUpdatedEventData,
        crate::wire::SpendPeriodUpdatedEventData,
        crate::wire::BudgetAlertAmountEventData,
        crate::wire::SpendAlertsUpdatedEventData,
        crate::wire::SpendAlertTriggeredEventData,
        crate::wire::SessionTranscript,
        crate::wire::SessionTranscriptEntry,
        crate::wire::SpeakerRecord,
        sap_domain::LanguageEvidence,
        sap_domain::ModelProvenance,
        sap_domain::ModelPurpose,
        sap_domain::ModelStatus,
        sap_domain::Transcript,
        crate::wire::TranscriptRevision,
        crate::wire::TranscriptRevisions,
        sap_domain::Speaker,
        sap_domain::EchoInfo,
        sap_domain::ContestedSpan,
        sap_domain::SpeechDisagreementRange,
        sap_domain::InventedTextRemovals,
        sap_domain::FlagReason,
        sap_domain::LanguageSource,
        sap_domain::Utterance,
        sap_domain::Word,
        crate::wire::TranscriptReadyEventData,
        crate::wire::UploadedAudio,
        crate::wire::VerifiedWebhookEndpoint,
        crate::wire::WebhookDelivery,
        crate::wire::WebhookDeliveryList,
        crate::wire::WebhookEndpoint,
        crate::wire::WebhookEndpointList,
        crate::wire::WebhookEndpointVerificationData,
        crate::wire::WebhookEventEnvelope,
        crate::oauth::OAuthTokenRequest,
        crate::oauth::OAuthTokenResponse,
        crate::oauth::OAuthAuthorizationServerMetadata,
        crate::oauth_registration::CreateRegistrationToken,
        crate::oauth_registration::RegistrationTokenInfo,
        crate::oauth_registration::CreatedRegistrationToken,
        crate::oauth_registration::RegistrationTokenPage,
        crate::oauth_registration::RevokedRegistrationToken,
        crate::oauth_registration::ApproveMetadataDocument,
        crate::oauth_registration::OAuthClientMetadataRequest,
        crate::oauth_registration::OAuthClientRegistrationResponse,
        crate::tenant_api::CreateManagedApp,
        crate::tenant_api::UpdateManagedApp,
        crate::tenant_api::DeleteManagedApp,
        crate::tenant_api::ManagedAppInfo,
        crate::tenant_api::ManagedAppList,
        crate::tenant_api::AppDeletionImpact,
        crate::tenant_api::DeletedManagedApp,
        crate::tenant_api::ManagedApiKeyInfo,
        crate::tenant_api::ManagedApiKeyList,
        crate::tenant_api::CreateManagedOAuthClient,
        crate::tenant_api::OAuthClientPage,
        crate::tenant_api::AllowedNamePage,
        crate::tenant_api::LimitStatus,
        crate::tenant_api::LimitsView,
        crate::tenant_api::UpdateAppLimit,
        crate::tenant_api::LimitUpdated,
        crate::tenant_api::ManagementEvent,
        crate::tenant_api::ManagementHistoryPage,
        crate::wire::CreateAppKey,
        crate::wire::AdminKeyRole,
        crate::wire::RotateKey,
        crate::wire::CreatedKey,
        crate::wire::RevokedKey,
        sap_domain::OAuthClientKind,
        sap_domain::OAuthClientRegistrationSource,
        crate::oauth_admin::OAuthJwkInput,
        crate::oauth_admin::OAuthClientKeyInfo,
        crate::oauth_admin::OAuthClientInfo,
        crate::oauth_admin::CreatedOAuthClient,
        crate::oauth_admin::RotateOAuthClient,
        crate::oauth_admin::RotatedOAuthClient,
        crate::oauth_admin::RevokedOAuthClient,
        crate::email_messages::EmailContactInfo,
        crate::email_messages::EmailContactList,
        crate::email_messages::CreateEmailContactRequest,
        crate::email_messages::ContactMessagePreferences,
        crate::email_messages::UpdateContactMessagePreferences,
        crate::email_messages::EmailAccepted,
        crate::email_messages::PanelEmailMessageRequest,
        crate::email_messages::EmailVerificationConfirmRequest,
        crate::email_messages::EmailVerificationConfirmed,
        crate::email_messages::EmailUnsubscribeRequest,
        crate::email_messages::EmailUnsubscribed,
        crate::signup::CreateSignupRequest,
        crate::signup::RecoverSignupRequest,
        crate::signup::SignupAccepted,
        crate::signup::SignupOptions,
        crate::signup::SignupCredential,
        crate::signup::SignupVerificationOutcome,
        crate::wire::SpendPeriodInfo,
        crate::wire::PendingSpendPeriodInfo,
        crate::wire::SpendLimitInfo,
        crate::wire::SetSpendLimitRequest,
        crate::wire::BudgetAlertAmountInfo,
        crate::wire::BudgetAlertsInfo,
        crate::wire::SetBudgetAlertsRequest,
        crate::wire::BudgetAlertHistoryItem,
        crate::wire::BudgetAlertHistory,
        sap_domain::ResetUnit,
        crate::privacy::PrivacyJobCreated,
        crate::privacy::PrivacyJobInfo
    )),
    modifiers(&ApiContract)
)]
pub(crate) struct PublicApi;

#[derive(OpenApi)]
#[openapi(
    info(title = "SAP Admin API", version = "1.0.0"),
    servers((url = "/")),
    paths(
        crate::openapi::admin_openapi,
        crate::admin::list_tenants,
        crate::admin::create_tenant,
        crate::admin::get_tenant,
        crate::admin::update_tenant,
        crate::admin::suspend_tenant,
        crate::admin::activate_tenant,
        crate::admin::delete_tenant,
        crate::signup::create_tenant_invite,
        crate::signup::list_tenant_invites,
        crate::signup::revoke_tenant_invite,
        crate::signup::approve_pending_tenant,
        crate::signup::reject_pending_tenant,
        crate::admin::create_tenant_key,
        crate::admin::list_tenant_keys,
        crate::admin::list_apps,
        crate::admin::create_app,
        crate::admin::get_app,
        crate::admin::update_app,
        crate::admin::delete_app,
        crate::admin::create_app_key,
        crate::admin::list_app_keys,
        crate::admin::list_keys,
        crate::admin::get_key,
        crate::admin::update_key,
        crate::admin::revoke_key,
        crate::admin::rotate_key,
        crate::admin::list_admin_credentials,
        crate::admin::create_admin_credential,
        crate::admin::get_admin_credential,
        crate::admin::update_admin_credential,
        crate::admin::revoke_admin_credential,
        crate::admin::rotate_admin_credential,
        crate::admin::allow_destination,
        crate::admin::list_destinations,
        crate::admin::get_destination,
        crate::admin::put_destination,
        crate::admin::delete_destination,
        crate::admin::allow_speaker_source,
        crate::admin::list_speaker_sources,
        crate::admin::get_speaker_source,
        crate::admin::put_speaker_source,
        crate::admin::delete_speaker_source,
        crate::admin::bind_oidc,
        crate::admin::list_oidc_identities,
        crate::admin::get_oidc_identity,
        crate::admin::update_oidc_identity,
        crate::admin::delete_oidc_identity,
        crate::admin::set_quota,
        crate::admin::list_quotas,
        crate::admin::get_quota,
        crate::admin::update_quota,
        crate::admin::delete_quota,
        crate::admin::create_worker_key,
        crate::admin::list_worker_keys,
        crate::admin::get_worker_key,
        crate::admin::update_worker_key,
        crate::admin::revoke_worker_key,
        crate::admin::rotate_worker_key,
        crate::admin::list_admin_audit,
        crate::admin::list_admin_model_audit,
        crate::admin_reporting::list_admin_usage,
        crate::admin_reporting::list_admin_costs,
        crate::admin_reporting::list_admin_machine_costs,
        crate::admin_reporting::list_admin_overhead,
        crate::admin_reporting::get_admin_performance,
        crate::admin_ops::list_admin_jobs,
        crate::admin_ops::get_admin_job,
        crate::admin_ops::list_admin_work_queues,
        crate::admin_ops::list_admin_workers,
        crate::admin_ops::list_admin_models,
        crate::admin_ops::get_admin_model,
        crate::admin_ops::list_admin_model_versions,
        crate::admin_ops::list_admin_model_evaluations,
        crate::admin_ops::record_admin_model_evaluation,
        crate::admin_ops::list_admin_model_shadows,
        crate::admin_ops::promote_admin_model,
        crate::admin_ops::rollback_admin_model,
        crate::admin_ops::get_admin_cluster_state,
        crate::spend::get_admin_spend_limit,
        crate::spend::set_admin_spend_limit,
        crate::spend::set_admin_spend_period,
        crate::spend::get_admin_spend_defaults,
        crate::spend::update_admin_spend_defaults,
        crate::budget_alerts::get_admin_budget_alerts,
        crate::budget_alerts::set_admin_budget_alerts,
        crate::budget_alerts::list_admin_budget_alert_history,
        crate::admin_settings::get_settings,
        crate::admin_settings::save_settings,
        crate::admin_settings::preview_settings,
        crate::admin_settings::restore_settings,
        crate::admin_settings::list_settings_history,
        crate::admin_settings::get_settings_version,
        crate::admin_settings::export_settings,
        crate::admin_settings::settings_status,
        crate::admin_settings::get_tenant_settings,
        crate::admin_settings::put_tenant_settings,
        crate::admin_settings::delete_tenant_settings,
        crate::oauth_admin::list_oauth_clients,
        crate::oauth_admin::create_oauth_client,
        crate::oauth_admin::get_oauth_client,
        crate::oauth_admin::rotate_oauth_client,
        crate::oauth_admin::revoke_oauth_client,
        crate::admin_email::email_stats,
        crate::admin_email::list_suppressions,
        crate::admin_email::clear_suppression
    ),
    components(schemas(
        crate::wire::CreateTenant,
        crate::wire::CreatedTenant,
        crate::wire::TenantInfo,
        crate::wire::TenantList,
        crate::wire::UpdateTenant,
        crate::wire::CreateTenantKey,
        crate::wire::RotateKey,
        crate::wire::TenantApiKeyInfo,
        crate::wire::TenantApiKeyList,
        crate::wire::ApiKeyInfo,
        crate::wire::ApiKeyList,
        crate::wire::UpdateKey,
        crate::wire::AdminCredentialList,
        crate::wire::CreateAdminCredential,
        crate::wire::UpdateAdminCredential,
        crate::wire::CreateApp,
        crate::wire::CreatedApp,
        crate::wire::AppInfo,
        crate::wire::AppList,
        crate::wire::UpdateApp,
        crate::wire::CreateAppKey,
        crate::wire::AllowDestination,
        crate::wire::DestinationInfo,
        crate::wire::DestinationList,
        crate::wire::AllowSpeakerSource,
        crate::wire::SpeakerSourceInfo,
        crate::wire::SpeakerSourceList,
        crate::wire::BindOidcIdentity,
        crate::wire::BoundOidcIdentity,
        crate::wire::OidcIdentityInfo,
        crate::wire::OidcIdentityList,
        crate::wire::UpdateOidcIdentity,
        crate::wire::SetQuota,
        crate::wire::QuotaPolicyInfo,
        crate::wire::QuotaPolicyList,
        crate::wire::UpdateQuota,
        crate::wire::CreatedKey,
        crate::wire::RevokedKey,
        crate::wire::DeletedResource,
        crate::wire::AllowedDestination,
        crate::wire::AllowedSpeakerSource,
        crate::wire::QuotaUpdated,
        crate::wire::AdminAuditItem,
        crate::wire::AdminAuditList,
        crate::wire::AdminModelAuditCompliance,
        crate::wire::AdminModelAuditItem,
        crate::wire::AdminModelAuditList,
        crate::wire::AdminModelLifecycleRequest,
        crate::wire::AdminModelLifecycleResult,
        crate::wire::AdminJobModel,
        crate::wire::AdminJobInfo,
        crate::wire::AdminJobDetail,
        crate::wire::AdminJobList,
        crate::wire::AdminWorkQueue,
        crate::wire::AdminWorkQueueList,
        crate::wire::AdminWorkerInfo,
        crate::wire::AdminWorkerList,
        crate::wire::AdminModelInfo,
        crate::wire::AdminModelList,
        crate::wire::AdminModelVersionInfo,
        crate::wire::AdminModelVersionList,
        crate::wire::AdminModelEvaluationMetric,
        crate::wire::AdminModelEvaluationInfo,
        crate::wire::AdminModelEvaluationList,
        crate::wire::CreateModelEvaluation,
        crate::wire::CreatedModelEvaluation,
        crate::wire::AdminModelShadowResult,
        crate::wire::AdminModelShadowResultList,
        crate::wire::AdminClusterGpu,
        crate::wire::AdminClusterModelKey,
        crate::wire::AdminClusterNode,
        crate::wire::AdminClusterFreeSlots,
        crate::wire::AdminClusterModelMetrics,
        crate::wire::AdminClusterState,
        crate::wire::AdminReportIndicators,
        crate::wire::AdminUsageRow,
        crate::wire::AdminUsageReport,
        crate::wire::AdminCostRow,
        crate::wire::AdminCostTotals,
        crate::wire::AdminCostReport,
        crate::wire::AdminMachineCostRow,
        crate::wire::AdminMachineCostReport,
        crate::wire::AdminOverheadRow,
        crate::wire::AdminOverheadReport,
        crate::wire::AdminPerformanceThroughputRow,
        crate::wire::AdminPerformanceLatencyRow,
        crate::wire::AdminPerformanceErrorRow,
        crate::wire::AdminPerformanceQueueDepth,
        crate::wire::AdminPerformanceMachine,
        crate::wire::AdminPerformanceCapacity,
        crate::wire::AdminPerformanceReport,
        crate::wire::AdminSettingsCurrent,
        crate::wire::AdminSettingsPreviewRequest,
        crate::wire::AdminSettingsSaveRequest,
        crate::wire::AdminSettingsRestoreRequest,
        crate::wire::AdminSettingsVersion,
        crate::wire::AdminSettingsHistory,
        crate::wire::AdminSettingsSaved,
        crate::wire::AdminSettingsExport,
        crate::wire::AdminSettingsNodeStatus,
        crate::wire::AdminSettingsAlert,
        crate::wire::AdminSettingsStatus,
        crate::wire::AdminTenantSettingsRequest,
        crate::wire::AdminTenantSettings,
        crate::wire::AdminEmailStats,
        crate::wire::AdminEmailStatsRow,
        crate::wire::AdminEmailSuppression,
        crate::wire::AdminEmailSuppressionList,
        crate::signup::CreateTenantInviteRequest,
        crate::signup::CreatedTenantInvite,
        crate::signup::TenantInviteInfo,
        crate::signup::TenantInviteList,
        crate::wire::SpendPeriodInfo,
        crate::wire::PendingSpendPeriodInfo,
        crate::wire::SpendLimitInfo,
        crate::wire::SetSpendLimitRequest,
        crate::wire::SetSpendPeriodRequest,
        crate::wire::SpendDefaultsInfo,
        crate::wire::UpdateSpendDefaultsRequest,
        crate::wire::BudgetAlertAmountInfo,
        crate::wire::BudgetAlertsInfo,
        crate::wire::SetBudgetAlertsRequest,
        crate::wire::BudgetAlertHistoryItem,
        crate::wire::BudgetAlertHistory,
        sap_domain::ResetUnit,

        crate::settings::ValidationOutcome,
        crate::settings::SettingChange,
        crate::settings::DangerousChange,
        sap_domain::TenantState,
        sap_domain::OAuthClientKind,
        sap_domain::OAuthClientRegistrationSource,
        crate::oauth_admin::OAuthJwkInput,
        crate::oauth_admin::CreateOAuthClient,
        crate::oauth_admin::OAuthClientKeyInfo,
        crate::oauth_admin::OAuthClientInfo,
        crate::oauth_admin::CreatedOAuthClient,
        crate::oauth_admin::OAuthClientList,
        crate::oauth_admin::RotateOAuthClient,
        crate::oauth_admin::RotatedOAuthClient,
        crate::oauth_admin::RevokedOAuthClient,
        crate::wire::OpenApiDocument
    )),
    modifiers(&ApiContract)
)]
pub(crate) struct AdminApi;

struct ApiContract;

impl Modify for ApiContract {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        use utoipa::openapi::Required;
        use utoipa::openapi::path::{ParameterBuilder, ParameterIn};
        use utoipa::openapi::schema::{ObjectBuilder, Schema, Type};

        let components = openapi.components.get_or_insert_with(Default::default);
        components.security_schemes.insert(
            "bearerAuth".to_owned(),
            SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)),
        );
        openapi.security = Some(vec![SecurityRequirement::new(
            "bearerAuth",
            Vec::<String>::new(),
        )]);
        let user_reference = ParameterBuilder::new()
            .name(crate::auth::USER_REFERENCE_HEADER)
            .parameter_in(ParameterIn::Header)
            .required(Required::False)
            .description(Some(
                "Optional app-local end user reference for app credentials; ignored for \
                 delegated grants and never logged.",
            ))
            .schema(Some(Schema::Object(
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .min_length(Some(1))
                    .max_length(Some(512))
                    .build(),
            )))
            .build();
        let is_public = openapi.info.title == "SAP API";
        for path_item in openapi.paths.paths.values_mut() {
            for operation in operations_mut(path_item) {
                if is_public
                    && !operation.parameters.as_ref().is_some_and(|parameters| {
                        parameters
                            .iter()
                            .any(|parameter| parameter.name == crate::auth::USER_REFERENCE_HEADER)
                    })
                {
                    operation
                        .parameters
                        .get_or_insert_with(Vec::new)
                        .push(user_reference.clone());
                }
                for (status, description) in [
                    ("400", "Invalid request"),
                    ("401", "Authentication failed"),
                    ("403", "Permission denied"),
                ] {
                    operation
                        .responses
                        .responses
                        .entry(status.to_owned())
                        .or_insert_with(|| Response::new(description).into());
                }
            }
        }
    }
}

fn operations_mut(
    item: &mut utoipa::openapi::path::PathItem,
) -> Vec<&mut utoipa::openapi::path::Operation> {
    [
        &mut item.get,
        &mut item.put,
        &mut item.post,
        &mut item.delete,
        &mut item.options,
        &mut item.head,
        &mut item.patch,
        &mut item.trace,
    ]
    .into_iter()
    .filter_map(Option::as_mut)
    .collect()
}

#[utoipa::path(
    get,
    path = "/openapi/public.json",
    operation_id = "openapiPublic",
    tag = "system",
    summary = "Fetch the public OpenAPI document",
    responses((status = 200, description = "Successful response", body = crate::wire::OpenApiDocument))
)]
pub(crate) async fn public_openapi() -> Json<Value> {
    Json(public_document())
}

#[utoipa::path(
    get,
    path = "/openapi/admin.json",
    operation_id = "openapiAdmin",
    tag = "admin",
    summary = "Fetch the admin OpenAPI document",
    responses((status = 200, description = "Successful response", body = crate::wire::OpenApiDocument))
)]
pub(crate) async fn admin_openapi(
    State(_state): State<AppState>,
    AuthCaller(caller): AuthCaller,
) -> Result<Json<Value>, ApiError> {
    caller.require(Action::Admin)?;
    Ok(Json(admin_document()))
}

pub fn public_document() -> Value {
    let document = PublicApi::openapi();
    serde_json::to_value(document).expect("OpenAPI document serializes")
}

pub fn admin_document() -> Value {
    let document = AdminApi::openapi();
    serde_json::to_value(document).expect("OpenAPI document serializes")
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema<'a>(doc: &'a Value, reference: &str) -> &'a Value {
        let name = reference
            .strip_prefix("#/components/schemas/")
            .unwrap_or_else(|| panic!("unexpected schema reference {reference}"));
        &doc["components"]["schemas"][name]
    }

    fn assert_refs_resolve(value: &Value, doc: &Value) {
        match value {
            Value::Object(map) => {
                if let Some(reference) = map.get("$ref").and_then(Value::as_str) {
                    assert!(
                        schema(doc, reference).is_object(),
                        "unresolved schema reference {reference}"
                    );
                }
                for child in map.values() {
                    assert_refs_resolve(child, doc);
                }
            }
            Value::Array(items) => {
                for item in items {
                    assert_refs_resolve(item, doc);
                }
            }
            _ => {}
        }
    }

    fn success_response<'a>(doc: &'a Value, path: &str, method: &str) -> &'a Value {
        let responses = doc["paths"][path][method]["responses"]
            .as_object()
            .unwrap_or_else(|| panic!("missing responses for {method} {path}"));
        let status = responses
            .keys()
            .find(|status| status.starts_with('2'))
            .unwrap_or_else(|| panic!("missing success response for {method} {path}"));
        &responses[status]
    }

    fn response_ref<'a>(doc: &'a Value, path: &str, method: &str) -> &'a str {
        success_response(doc, path, method)["content"]["application/json"]["schema"]["$ref"]
            .as_str()
            .unwrap_or_else(|| panic!("missing response schema for {method} {path}"))
    }

    fn request_ref<'a>(doc: &'a Value, path: &str, method: &str) -> &'a str {
        doc["paths"][path][method]["requestBody"]["content"]["application/json"]["schema"]["$ref"]
            .as_str()
            .unwrap_or_else(|| panic!("missing request schema for {method} {path}"))
    }

    fn assert_required(schema: &Value, fields: &[&str]) {
        let required = schema["required"]
            .as_array()
            .expect("schema has required array");
        for field in fields {
            assert!(
                required.iter().any(|value| value == field),
                "schema missing required field {field}"
            );
        }
    }

    #[test]
    fn public_and_admin_refs_resolve() {
        for doc in [public_document(), admin_document()] {
            assert_refs_resolve(&doc, &doc);
        }
    }

    #[test]
    fn list_endpoints_use_array_or_page_schemas() {
        let doc = public_document();

        let recordings = schema(&doc, response_ref(&doc, "/v1/recordings", "get"));
        assert_eq!(recordings["type"], "object");
        assert_eq!(recordings["properties"]["items"]["type"], "array");
        assert_eq!(
            recordings["properties"]["items"]["items"]["$ref"],
            "#/components/schemas/RecordingSummary"
        );
        assert_required(recordings, &["items", "next_cursor"]);

        let endpoints = schema(&doc, response_ref(&doc, "/v1/webhook-endpoints", "get"));
        assert_eq!(endpoints["type"], "array");
        assert_eq!(
            endpoints["items"]["$ref"],
            "#/components/schemas/WebhookEndpoint"
        );

        let deliveries = schema(&doc, response_ref(&doc, "/v1/webhook-deliveries", "get"));
        assert_eq!(deliveries["type"], "array");
        assert_eq!(
            deliveries["items"]["$ref"],
            "#/components/schemas/WebhookDelivery"
        );
    }

    #[test]
    fn public_operations_reference_typed_contracts() {
        let doc = public_document();
        let contracts = [
            (
                "/v1/audit-records",
                "get",
                None,
                Some("ModelAuditRecordList"),
            ),
            (
                "/v1/sessions/{session_id}/transcript",
                "get",
                None,
                Some("SessionTranscript"),
            ),
            ("/v1/recordings", "get", None, Some("RecordingPage")),
            (
                "/v1/recordings",
                "post",
                Some("CreateRecording"),
                Some("CreatedRecording"),
            ),
            (
                "/v1/recordings/{recording_id}",
                "get",
                None,
                Some("Recording"),
            ),
            (
                "/v1/recordings/{recording_id}/transcript",
                "get",
                None,
                Some("RecordingTranscript"),
            ),
            (
                "/v1/recordings/{recording_id}/transcript/revisions",
                "get",
                None,
                Some("TranscriptRevisions"),
            ),
            (
                "/v1/recordings/{recording_id}/transcriptions",
                "post",
                Some("RetryRecordingTranscription"),
                Some("JobIds"),
            ),
            (
                "/v1/recordings/{recording_id}/events",
                "get",
                None,
                Some("RecordingEvents"),
            ),
            (
                "/v1/recordings/{recording_id}/finalize",
                "post",
                Some("FinalizeRecording"),
                Some("JobIds"),
            ),
            (
                "/v1/recordings/{recording_id}/grants",
                "post",
                Some("NewGrant"),
                Some("CreatedGrant"),
            ),
            (
                "/v1/grants/{grant_id}",
                "delete",
                None,
                Some("RevokedGrant"),
            ),
            (
                "/v1/live-tickets",
                "post",
                Some("CreateLiveTicket"),
                Some("LiveTicket"),
            ),
            (
                "/v1/speakers/{speaker_id}/grants",
                "post",
                Some("NewGrant"),
                Some("CreatedGrant"),
            ),
            (
                "/v1/tts/requests",
                "post",
                Some("CreateTtsResource"),
                Some("CreatedTtsResource"),
            ),
            (
                "/v1/tts/requests/{request_id}/grants",
                "post",
                Some("NewGrant"),
                Some("CreatedGrant"),
            ),
            (
                "/v1/conversations/{conversation_id}",
                "get",
                None,
                Some("Conversation"),
            ),
            (
                "/v1/conversations/{conversation_id}/turns",
                "post",
                Some("CreateTurn"),
                Some("CreatedTurn"),
            ),
            (
                "/v1/conversations/{conversation_id}/grants",
                "post",
                Some("NewGrant"),
                Some("CreatedGrant"),
            ),
            (
                "/v1/webhook-endpoints",
                "get",
                None,
                Some("WebhookEndpointList"),
            ),
            (
                "/v1/webhook-deliveries",
                "get",
                None,
                Some("WebhookDeliveryList"),
            ),
            (
                "/v1/webhook-endpoints/{endpoint_id}/verify",
                "post",
                None,
                Some("VerifiedWebhookEndpoint"),
            ),
            (
                "/v1/webhook-endpoints/{endpoint_id}/rotate-secret",
                "post",
                None,
                Some("RotateWebhookSecretResult"),
            ),
            (
                "/v1/webhook-deliveries/{delivery_id}/redeliver",
                "post",
                None,
                Some("RedeliveredWebhook"),
            ),
        ];
        for (path, method, request, response) in contracts {
            match request {
                Some(name) => {
                    assert_eq!(
                        request_ref(&doc, path, method),
                        format!("#/components/schemas/{name}").as_str()
                    );
                }
                None => {
                    assert!(
                        doc["paths"][path][method].get("requestBody").is_none(),
                        "unexpected request schema for {method} {path}"
                    );
                }
            }
            match response {
                Some(name) => {
                    assert_eq!(
                        response_ref(&doc, path, method),
                        format!("#/components/schemas/{name}").as_str()
                    );
                }
                None => {
                    assert!(
                        success_response(&doc, path, method)
                            .get("content")
                            .is_none(),
                        "unexpected response schema for {method} {path}"
                    );
                }
            }
        }
    }

    #[test]
    fn recording_transcript_and_conversation_shapes_match_handlers() {
        let doc = public_document();
        let schemas = &doc["components"]["schemas"];

        let create_recording = &schemas["CreateRecording"];
        assert_required(create_recording, &["source"]);
        assert_eq!(
            create_recording["properties"]["source"]["enum"],
            json!(["live", "upload"])
        );

        let recording = &schemas["Recording"];
        assert_required(
            recording,
            &[
                "id",
                "source",
                "title",
                "created_at",
                "status",
                "session_id",
                "destination",
                "media_type",
                "policy",
                "draft_mode",
                "expected_size_bytes",
                "checksum_sha256",
                "uploaded_bytes",
                "parts",
                "provisional",
                "drafts",
                "event_cursor",
                "stream_url",
                "events_url",
                "chunk_url",
                "finalize_url",
            ],
        );
        assert_eq!(
            recording["properties"]["parts"]["items"]["$ref"],
            "#/components/schemas/RecordingPart"
        );
        assert_eq!(
            recording["properties"]["drafts"]["items"]["$ref"],
            "#/components/schemas/DraftAnnotation"
        );

        let part = &schemas["RecordingPart"];
        assert_required(
            part,
            &[
                "stream_id",
                "channel_index",
                "status",
                "audio_id",
                "job_id",
                "job_status",
                "acked_chunks",
                "next_sequence",
                "bytes_acked",
                "revision",
                "transcript",
            ],
        );

        let created_recording = &schemas["CreatedRecording"];
        assert_eq!(
            created_recording["properties"]["grant"]["$ref"],
            "#/components/schemas/CreatedGrant"
        );

        let transcript = &schemas["Transcript"];
        assert_required(
            transcript,
            &["status", "language", "utterances", "model_provenance"],
        );
        assert_eq!(
            transcript["properties"]["languages"]["items"]["type"],
            "string"
        );
        assert_eq!(
            transcript["properties"]["utterances"]["items"]["$ref"],
            "#/components/schemas/TranscriptUtterance"
        );
        assert_eq!(
            transcript["properties"]["model_provenance"]["items"]["$ref"],
            "#/components/schemas/ModelProvenance"
        );
        assert_required(
            &schemas["ModelProvenance"],
            &[
                "model",
                "version",
                "purpose",
                "status",
                "error",
                "manifest_id",
            ],
        );
        assert_eq!(
            transcript["properties"]["skipped_speaker_ids"]["items"]["type"],
            "string"
        );
        assert_eq!(
            transcript["properties"]["language_evidence"]["oneOf"][1]["$ref"],
            "#/components/schemas/LanguageEvidence"
        );
        assert_required(
            &schemas["LanguageEvidence"],
            &["allowed_mass", "fallback_used", "low_score"],
        );
        assert_eq!(
            transcript["properties"]["skipped_audio_ms"]["format"],
            "int64"
        );
        assert_eq!(
            transcript["properties"]["speech_disagreements"]["items"]["$ref"],
            "#/components/schemas/TranscriptSpeechDisagreement"
        );
        assert_eq!(
            transcript["properties"]["second_check_model_ms"]["format"],
            "int64"
        );
        assert_eq!(
            transcript["properties"]["invented_text_removed"]["$ref"],
            "#/components/schemas/InventedTextRemovals"
        );
        assert_eq!(
            schemas["InventedTextRemovals"]["properties"]["prompt_echo"]["format"],
            "int64"
        );
        assert_eq!(
            schemas["InventedTextRemovals"]["properties"]["subtitle_credit"]["format"],
            "int64"
        );
        let policy = &schemas["PolicyInput"];
        assert_eq!(
            policy["properties"]["speaker_source"]["$ref"],
            "#/components/schemas/SpeakerSourceSelection"
        );
        let utterance = &schemas["TranscriptUtterance"];
        assert_required(
            utterance,
            &["id", "start_ms", "end_ms", "text", "speaker", "words"],
        );
        assert_eq!(
            utterance["properties"]["language_confidence"]["format"],
            "double"
        );
        assert_eq!(
            utterance["properties"]["language_source"]["oneOf"][1]["$ref"],
            "#/components/schemas/LanguageSource"
        );
        assert_eq!(
            schemas["LanguageSource"]["enum"],
            json!(["detected", "inherited", "caller"])
        );
        assert_eq!(
            schemas["ModelPurpose"]["enum"],
            json!(["asr", "diarization", "embedding", "alignment"])
        );
        assert_eq!(
            utterance["properties"]["confidence_score"]["format"],
            "double"
        );
        assert_eq!(
            utterance["properties"]["flag_reasons"]["items"]["$ref"],
            "#/components/schemas/FlagReason"
        );
        assert_eq!(
            schemas["FlagReason"]["enum"],
            json!([
                "low_agreement",
                "low_word_confidence",
                "uncertain_language",
                "repetition",
                "implausible_text_length",
                "unknown_word_confidence",
                "truncated_output",
                "uncertain_speech_detection",
                "prompt_echo",
                "subtitle_credit"
            ])
        );
        assert_eq!(
            utterance["properties"]["words"]["items"]["$ref"],
            "#/components/schemas/TranscriptWord"
        );
        assert_eq!(
            utterance["properties"]["keyterms"]["items"]["$ref"],
            "#/components/schemas/KeytermMatch"
        );

        let policy = &schemas["TranscribePolicy"];
        assert_eq!(
            policy["properties"]["keyterms"]["items"]["$ref"],
            "#/components/schemas/KeytermEntry"
        );
        let expected_languages = &schemas["TranscribePolicy"]["properties"]["expected_languages"];
        assert_eq!(expected_languages["maxItems"], 100);
        assert_eq!(expected_languages["minItems"], 1);
        assert_eq!(expected_languages["items"]["maxLength"], 32);
        assert_eq!(policy["properties"]["prompt"]["maxLength"], 512);
        assert_eq!(policy["properties"]["align_words"]["type"], "boolean");
        assert_eq!(policy["properties"]["align_words"]["default"], true);
        assert_eq!(
            policy["properties"]["filter_filler_words"]["type"],
            "boolean"
        );
        assert_eq!(
            policy["properties"]["filter_filler_words"]["default"],
            false
        );
        assert_eq!(policy["properties"]["find_replace"]["maxItems"], 128);
        assert_eq!(
            policy["properties"]["find_replace"]["items"]["$ref"],
            "#/components/schemas/FindReplaceEntry"
        );
        assert_eq!(
            policy["properties"]["mode"]["type"],
            json!(["string", "null"])
        );
        assert_eq!(policy["properties"]["speaker_ids"]["maxItems"], 100);
        assert_eq!(
            policy["properties"]["speaker_ids"]["items"]["maxLength"],
            512
        );
        assert_eq!(policy["properties"]["speaker_labels"]["maxProperties"], 128);
        assert_eq!(
            policy["properties"]["speaker_labels"]["additionalProperties"]["maxLength"],
            128
        );
        assert_eq!(
            policy["properties"]["replace_labels_in_transcript"]["default"],
            true
        );
        assert_eq!(policy["properties"]["channel_speakers"]["maxItems"], 64);
        assert_eq!(
            policy["properties"]["channel_speakers"]["items"]["$ref"],
            "#/components/schemas/ChannelSpeakers"
        );
        let channel_speakers = &schemas["ChannelSpeakers"];
        assert_eq!(
            channel_speakers["properties"]["speaker_labels"]["maxProperties"],
            128
        );
        assert_eq!(
            channel_speakers["properties"]["speaker_labels"]["additionalProperties"]["maxLength"],
            128
        );
        let candidate_names = &schemas["CandidateNames"];
        assert_eq!(candidate_names["maxItems"], 128);
        assert_eq!(candidate_names["items"]["maxLength"], 128);
        assert_eq!(
            schemas["CreateSpeaker"]["properties"]["candidate_names"]["oneOf"][1]["$ref"],
            "#/components/schemas/CandidateNames"
        );
        assert_required(
            &schemas["CreatedSpeaker"],
            &["id", "external_id", "candidate_names"],
        );
        assert_required(
            &schemas["Speaker"],
            &[
                "id",
                "external_id",
                "display_name",
                "candidate_names",
                "samples",
            ],
        );
        let find_replace = &schemas["FindReplaceEntry"];
        assert_required(find_replace, &["key", "value"]);
        assert_eq!(find_replace["properties"]["replace"]["default"], false);
        assert_eq!(find_replace["properties"]["key"]["maxLength"], 128);
        assert_eq!(find_replace["properties"]["value"]["maxLength"], 512);
        assert_eq!(find_replace["properties"]["keys"]["maxItems"], 128);
        assert_eq!(
            find_replace["properties"]["keys"]["items"]["maxLength"],
            128
        );

        let recording_transcript = &schemas["RecordingTranscript"];
        assert_required(
            recording_transcript,
            &["recording_id", "status", "parts", "provisional", "drafts"],
        );
        assert_eq!(
            recording_transcript["properties"]["parts"]["items"]["$ref"],
            "#/components/schemas/RecordingTranscriptPart"
        );

        let revisions = &schemas["TranscriptRevisions"];
        assert_required(revisions, &["revisions"]);
        assert_eq!(
            revisions["properties"]["revisions"]["items"]["$ref"],
            "#/components/schemas/TranscriptRevision"
        );

        let events = &schemas["RecordingEvents"];
        assert_required(events, &["event_cursor", "events"]);
        assert_eq!(
            events["properties"]["events"]["items"]["$ref"],
            "#/components/schemas/RecordingEvent"
        );
        assert_required(&schemas["RecordingEvent"], &["id", "type", "data"]);

        let chunk_ack = &schemas["ChunkAck"];
        assert_required(
            chunk_ack,
            &[
                "type",
                "stream_id",
                "channel_index",
                "sequence_index",
                "watermark",
                "bytes_acked",
            ],
        );
        assert_eq!(
            chunk_ack["properties"]["type"]["enum"],
            json!(["chunk_ack"])
        );

        let new_grant = &schemas["NewGrant"];
        assert_required(new_grant, &["user_ref"]);
        assert_required(&schemas["CreatedGrant"], &["id", "token", "user_ref"]);
        assert_required(&schemas["RevokedGrant"], &["revoked"]);

        let ticket = &schemas["CreateLiveTicket"];
        let options = ticket["oneOf"].as_array().expect("live ticket is a union");
        assert_eq!(options.len(), 2);
        assert_required(&options[0], &["resource_kind", "resource_id", "operation"]);
        assert_required(&options[1], &["resource_kind", "resource_id", "operation"]);
        assert_eq!(
            options[0]["properties"]["resource_kind"]["enum"],
            json!(["recording"])
        );
        assert_eq!(options[0]["additionalProperties"], false);
        assert_eq!(
            options[0]["properties"]["operation"]["enum"],
            json!(["stream", "events", "upload", "download"])
        );
        assert_eq!(
            options[1]["properties"]["resource_kind"]["enum"],
            json!(["conversation"])
        );
        assert_eq!(options[1]["additionalProperties"], false);
        assert_eq!(
            options[1]["properties"]["operation"]["enum"],
            json!(["stream"])
        );
        assert_required(
            &schemas["LiveTicket"],
            &["ticket", "url", "operation", "expires_in_seconds"],
        );

        let tts = &schemas["TtsRequest"];
        assert_required(tts, &["text"]);
        assert_eq!(tts["additionalProperties"], false);

        let conversation = &schemas["Conversation"];
        assert_required(conversation, &["id", "session_id", "state", "config"]);
        assert_eq!(
            conversation["properties"]["state"]["enum"],
            json!(["active", "stopped"])
        );
        assert_required(&schemas["CreateTurn"], &["text"]);
        assert_required(&schemas["CreatedTurn"], &["turn_id", "reply", "audio_url"]);

        let session_transcript = &schemas["SessionTranscript"];
        assert_required(
            session_transcript,
            &[
                "session_id",
                "status",
                "final_job_id",
                "transcript",
                "transcripts",
                "provisional",
            ],
        );
        assert_eq!(
            session_transcript["properties"]["transcripts"]["items"]["$ref"],
            "#/components/schemas/SessionTranscriptEntry"
        );

        assert_required(&schemas["AddedSpeakerSample"], &["id", "audio_id"]);
        assert_eq!(schemas["WebhookEndpointList"]["type"], "array");
        assert_eq!(schemas["WebhookDeliveryList"]["type"], "array");
    }

    #[test]
    fn binary_uploads_streams_and_websockets_are_described_accurately() {
        let doc = public_document();
        for (path, method) in [
            ("/v1/audio", "post"),
            ("/v1/recordings/{recording_id}/chunks", "post"),
            ("/v1/speakers/{speaker_id}/samples", "post"),
        ] {
            let content = &doc["paths"][path][method]["requestBody"]["content"];
            assert_eq!(
                content["application/octet-stream"]["schema"]["format"], "binary",
                "missing binary request body for {method} {path}"
            );
        }
        for (path, method, media, status) in [
            ("/v1/tts/stream", "post", "audio/wav", "202"),
            (
                "/v1/tts/requests/{request_id}/stream",
                "post",
                "audio/wav",
                "202",
            ),
            (
                "/v1/conversations/{conversation_id}/turns/{turn_id}/audio",
                "post",
                "audio/wav",
                "202",
            ),
            (
                "/v1/recordings/{recording_id}/audio",
                "get",
                "application/octet-stream",
                "200",
            ),
            (
                "/v1/models/{model_id}/files/{file_name}",
                "get",
                "application/octet-stream",
                "200",
            ),
        ] {
            let responses = &doc["paths"][path][method]["responses"];
            assert!(
                responses[status]["content"][media]["schema"]["format"] == "binary",
                "missing binary response for {method} {path}"
            );
            assert!(
                !doc["paths"][path][method]["parameters"]
                    .as_array()
                    .is_some_and(|parameters| parameters
                        .iter()
                        .any(|parameter| parameter["name"] == "Idempotency-Key")),
                "streaming or non-idempotent operation advertised Idempotency-Key: {method} {path}"
            );
        }
        for (path, method) in [
            ("/v1/sessions/{session_id}/stream", "get"),
            ("/v1/recordings/{recording_id}/stream", "get"),
            ("/v1/recordings/{recording_id}/events/stream", "get"),
            ("/v1/conversations/{conversation_id}/stream", "get"),
        ] {
            let operation = &doc["paths"][path][method];
            assert_eq!(
                operation["x-websocket"], true,
                "missing websocket marker for {method} {path}"
            );
            assert!(operation["responses"]["101"].is_object());
        }
    }

    #[test]
    fn public_and_admin_documents_are_separate() {
        let public = public_document();
        let admin = admin_document();
        assert!(public["paths"].get("/v1/admin/tenants").is_none());
        assert!(public["paths"].get("/openapi/admin.json").is_none());
        assert!(admin["paths"].get("/v1/admin/tenants").is_some());
        assert!(admin["paths"].get("/v1/jobs").is_none());
        assert!(admin["paths"].get("/openapi/public.json").is_none());
        assert!(
            public["components"]["schemas"]
                .get("CreateTenant")
                .is_none()
        );
        assert!(admin["components"]["schemas"].get("CreateTenant").is_some());
        assert!(admin["components"]["schemas"].get("CreateJob").is_none());
    }

    #[test]
    fn admin_operations_reference_typed_contracts() {
        let doc = admin_document();
        let contracts = [
            (
                "/v1/admin/tenants",
                "post",
                Some("CreateTenant"),
                "CreatedTenant",
            ),
            ("/v1/admin/apps", "post", Some("CreateApp"), "CreatedApp"),
            (
                "/v1/admin/apps/{app_id}/keys",
                "post",
                Some("CreateAppKey"),
                "CreatedKey",
            ),
            ("/v1/admin/keys/{key_id}", "delete", None, "RevokedKey"),
            (
                "/v1/admin/apps/{app_id}/destinations",
                "post",
                Some("AllowDestination"),
                "AllowedDestination",
            ),
            (
                "/v1/admin/oidc-identities",
                "post",
                Some("BindOidcIdentity"),
                "BoundOidcIdentity",
            ),
            ("/v1/admin/quotas", "post", Some("SetQuota"), "QuotaUpdated"),
            ("/v1/admin/worker-keys", "post", None, "CreatedKey"),
        ];
        for (path, method, request, response) in contracts {
            match request {
                Some(name) => assert_eq!(
                    request_ref(&doc, path, method),
                    format!("#/components/schemas/{name}").as_str()
                ),
                None => assert!(doc["paths"][path][method].get("requestBody").is_none()),
            }
            assert_eq!(
                response_ref(&doc, path, method),
                format!("#/components/schemas/{response}").as_str()
            );
        }
    }

    #[test]
    fn query_and_header_parameters_are_documented() {
        let doc = public_document();
        let parameters = |path: &str, method: &str| {
            doc["paths"][path][method]["parameters"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        };
        let query_names = |path: &str, method: &str| {
            parameters(path, method)
                .into_iter()
                .filter(|parameter| parameter["in"] == "query")
                .filter_map(|parameter| parameter["name"].as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        };
        assert_eq!(query_names("/v1/recordings", "get"), ["limit", "cursor"]);
        assert_eq!(
            query_names("/v1/recordings/{recording_id}/events", "get"),
            ["after", "limit"]
        );
        assert!(query_names("/v1/audio", "post").contains(&"destination".to_owned()));
        assert!(query_names("/v1/webhook-deliveries", "get").contains(&"endpoint_id".to_owned()));
        assert!(parameters("/v1/jobs", "post").iter().any(|parameter| {
            parameter["in"] == "header" && parameter["name"] == "Idempotency-Key"
        }));
        assert!(
            !parameters("/v1/recordings/{recording_id}/finalize", "post")
                .iter()
                .any(|parameter| parameter["name"] == "Idempotency-Key")
        );
        for (path, method) in [
            ("/v1/recordings", "post"),
            ("/v1/audio", "post"),
            ("/v1/tts/stream", "post"),
            ("/v1/conversations/{conversation_id}/stream", "get"),
        ] {
            assert!(
                parameters(path, method).iter().any(|parameter| {
                    parameter["in"] == "header"
                        && parameter["name"] == crate::auth::USER_REFERENCE_HEADER
                }),
                "missing user-reference header on {method} {path}"
            );
        }
        let admin = admin_document();
        let admin_parameters = admin["paths"]["/v1/admin/tenants"]["post"]["parameters"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            !admin_parameters
                .iter()
                .any(|parameter| { parameter["name"] == crate::auth::USER_REFERENCE_HEADER })
        );
    }

    #[test]
    fn webhook_status_codes_and_idempotency_headers_match_handlers() {
        let doc = public_document();
        let status = |path: &str, method: &str| {
            doc["paths"][path][method]["responses"]
                .as_object()
                .unwrap()
                .keys()
                .find(|key| key.starts_with('2'))
                .cloned()
                .unwrap_or_default()
        };
        assert_eq!(status("/v1/webhook-endpoints", "post"), "201");
        assert_eq!(
            status("/v1/webhook-endpoints/{endpoint_id}/verify", "post"),
            "202"
        );
        assert_eq!(
            status("/v1/webhook-deliveries/{delivery_id}/redeliver", "post"),
            "202"
        );
        let idempotent = |path: &str, method: &str| {
            doc["paths"][path][method]["parameters"]
                .as_array()
                .is_some_and(|parameters| {
                    parameters
                        .iter()
                        .any(|parameter| parameter["name"] == "Idempotency-Key")
                })
        };
        for (path, method) in [
            ("/v1/webhook-endpoints", "post"),
            ("/v1/webhook-endpoints/{endpoint_id}/verify", "post"),
            ("/v1/webhook-endpoints/{endpoint_id}/rotate-secret", "post"),
            ("/v1/webhook-deliveries/{delivery_id}/redeliver", "post"),
            ("/v1/live-tickets", "post"),
            ("/v1/tts/stream", "post"),
            ("/v1/recordings/{recording_id}/finalize", "post"),
            ("/v1/audio", "post"),
        ] {
            let expected = !matches!(
                (path, method),
                ("/v1/tts/stream", "post")
                    | ("/v1/recordings/{recording_id}/finalize", "post")
                    | ("/v1/audio", "post")
            );
            assert_eq!(
                idempotent(path, method),
                expected,
                "wrong idempotency header for {method} {path}"
            );
        }
    }
}
