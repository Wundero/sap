/**
 * Generated from openapi/admin.json. Run `bun run generate:api` to regenerate.
 * Do not edit directly.
 */
export interface components {
    schemas: {
    AdminAuditItem: { action: string; actor_key_id: string | null; actor_principal_id: string | null; after: unknown; before: unknown; created_at: string; id: number; reported_actor: string | null; target_id: string; target_type: string; tenant_id: string | null; };
    AdminAuditList: { items: Array<components["schemas"]["AdminAuditItem"]>; next_cursor: number | null; };
    AdminClusterFreeSlots: { free: number; kind: string; };
    AdminClusterGpu: { memory_mb: number; name: string; };
    AdminClusterModelKey: { model_id: string; model_version: string; };
    AdminClusterModelMetrics: { copies: number; free_slots: Array<components["schemas"]["AdminClusterFreeSlots"]>; loaded_copies: number; model_id: string; model_version: string; moves: number; refused_work: number; };
    AdminClusterNode: { active_requests: number; cpu_cores: number; draining: boolean; gpus: Array<components["schemas"]["AdminClusterGpu"]>; healthy: boolean; loaded_models: Array<components["schemas"]["AdminClusterModelKey"]>; memory_mb: number; node_id: string; queued_requests: number; zone: string | null; };
    AdminClusterState: { enabled: boolean; local_node: string | null; models: Array<components["schemas"]["AdminClusterModelMetrics"]>; nodes: Array<components["schemas"]["AdminClusterNode"]>; unplaced_models: Array<components["schemas"]["AdminClusterModelKey"]>; };
    AdminCostReport: { from: string | null; group_by: Array<string>; indicators: components["schemas"]["AdminReportIndicators"]; next_cursor: string | null; rows: Array<components["schemas"]["AdminCostRow"]>; step: string; to: string | null; totals: components["schemas"]["AdminCostTotals"]; };
    AdminCostRow: { app_id: string | null; attributed_raw_cost_usd: string; billing_class: string | null; bucket_start: string; category: string | null; dimension: string | null; estimated: boolean; estimated_records: number; idle_raw_cost_usd: string; machine: string | null; markup_usd: string; model: string | null; operation: string | null; overhead_cause: string | null; overhead_raw_cost_usd: string; provisional_records: number; raw_cost_usd: string; record_count: number; recording_id: string | null; resource_type: string | null; settling: boolean; tenant_id: string | null; tenant_price_usd: string; unpriced: boolean; unpriced_records: number; user_id: string | null; };
    AdminCostTotals: { attributed_raw_cost_usd: string; estimated_records: number; idle_raw_cost_usd: string; markup_usd: string; overhead_raw_cost_usd: string; provisional_records: number; raw_cost_usd: string; record_count: number; tenant_price_usd: string; unpriced_records: number; };
    AdminCredentialList: { credentials: Array<components["schemas"]["ApiKeyInfo"]>; next_cursor?: string | null; };
    AdminEmailStats: { backend: string | null; configured: boolean; rows: Array<components["schemas"]["AdminEmailStatsRow"]>; };
    AdminEmailStatsRow: { attempts: number; blocked: number; bounced: number; complained: number; cost_usd: string; failed: number; message_type: string; pending: number; sent: number; tenant_id: string | null; total: number; };
    AdminEmailSuppression: { address_hash: string; cleared_at: string | null; created_at: string; provider_message_id: string | null; reason: string; updated_at: string; };
    AdminEmailSuppressionList: { suppressions: Array<components["schemas"]["AdminEmailSuppression"]>; };
    AdminJobDetail: { app_id: string; audio_id: string | null; created_at: string; error_code: string | null; id: string; models: Array<components["schemas"]["AdminJobModel"]>; priority: number; queue: string; session_id: string | null; status: string; tenant_id: string; updated_at: string; };
    AdminJobInfo: { app_id: string; audio_id: string | null; created_at: string; error_code: string | null; id: string; priority: number; queue: string; session_id: string | null; status: string; tenant_id: string; updated_at: string; };
    AdminJobList: { jobs: Array<components["schemas"]["AdminJobInfo"]>; next_cursor: string | null; };
    AdminJobModel: { checksum: string; model_id: string; model_version: string; purpose: string; };
    AdminKeyRole: "member" | "viewer";
    AdminMachineCostReport: { from: string | null; indicators: components["schemas"]["AdminReportIndicators"]; next_cursor: string | null; rows: Array<components["schemas"]["AdminMachineCostRow"]>; to: string | null; totals: components["schemas"]["AdminCostTotals"]; };
    AdminMachineCostRow: { attributed_raw_cost_usd: string; attributed_seconds: number; estimated: boolean; estimated_records: number; idle_raw_cost_usd: string; idle_seconds: number; machine: string; markup_usd: string; overhead_raw_cost_usd: string; provisional_records: number; raw_cost_usd: string; record_count: number; settling: boolean; tenant_price_usd: string; unpriced: boolean; unpriced_records: number; uptime_seconds: number; utilization: number; };
    AdminModelAuditCompliance: { allow_foreign_residency: boolean; level: string; overridden: boolean; zero_retention: boolean; };
    AdminModelAuditItem: { app_id: string; checksum: string; compliance: components["schemas"]["AdminModelAuditCompliance"]; created_at: string; event_id: string; id: string; job_id: string | null; model_id: string; model_version: string; parameters: unknown; prev_hash: string; purpose: string; record_hash: string; seq: number; session_id: string | null; tenant_id: string; };
    AdminModelAuditList: { items: Array<components["schemas"]["AdminModelAuditItem"]>; next_cursor: number | null; };
    AdminModelEvaluationInfo: { candidate_system: string; checksum: string; created_at: string; current_system: string; failed_metrics: number; golden_commit: string; golden_version: string; id: string; metrics: Array<components["schemas"]["AdminModelEvaluationMetric"]>; missing_items: number; model_id: string; model_version: string; passed: boolean; split: string; };
    AdminModelEvaluationList: { evaluations: Array<components["schemas"]["AdminModelEvaluationInfo"]>; next_cursor: string | null; };
    AdminModelEvaluationMetric: { candidate: number | null; current: number | null; passed: boolean; slot: string; };
    AdminModelInfo: { active_checksum: string | null; active_version: string | null; backend: string | null; commercial_use: string | null; compliance_level: string | null; model_id: string; spdx: string | null; versions: number; };
    AdminModelLifecycleRequest: { manifest: string; };
    AdminModelLifecycleResult: { active_checksum: string; active_version: string; model_id: string; retired_checksum: string | null; retired_version: string | null; };
    AdminModelList: { models: Array<components["schemas"]["AdminModelInfo"]>; next_cursor: string | null; };
    AdminModelShadowResult: { checksum: string; created_at: string; error_code: string | null; id: string; job_id: string | null; latency_ms: number; model_id: string; model_version: string; outcome: string; session_id: string | null; utterances: number | null; };
    AdminModelShadowResultList: { next_cursor: string | null; results: Array<components["schemas"]["AdminModelShadowResult"]>; };
    AdminModelVersionInfo: { activated_at: string; active: boolean; checksum: string; model_id: string; model_version: string; retired_at: string | null; };
    AdminModelVersionList: { versions: Array<components["schemas"]["AdminModelVersionInfo"]>; };
    AdminOverheadReport: { from: string | null; indicators: components["schemas"]["AdminReportIndicators"]; next_cursor: string | null; rows: Array<components["schemas"]["AdminOverheadRow"]>; to: string | null; totals: components["schemas"]["AdminCostTotals"]; };
    AdminOverheadRow: { cause: string; estimated: boolean; estimated_records: number; markup_usd: string; provisional_records: number; raw_cost_usd: string; record_count: number; settling: boolean; tenant_id: string | null; tenant_price_usd: string; unpriced: boolean; unpriced_records: number; };
    AdminPerformanceCapacity: { active_leases: number; active_workers: number; machines: Array<components["schemas"]["AdminPerformanceMachine"]>; queues: Array<components["schemas"]["AdminPerformanceQueueDepth"]>; };
    AdminPerformanceErrorRow: { bucket_start: string | null; count: number; error_type: string | null; method: string | null; metric: string; model: string | null; operation: string | null; queue: string | null; route: string | null; service_name: string; service_role: string; status_code: string | null; work_kind: string | null; };
    AdminPerformanceLatencyRow: { average_seconds: number; bucket_start: string | null; count: number; max_seconds: number; metric: string; model: string | null; operation: string | null; p50_seconds: number; p90_seconds: number; p95_seconds: number; p99_seconds: number; queue: string | null; route: string | null; service_name: string; service_role: string; stage: string | null; status: string | null; work_kind: string | null; };
    AdminPerformanceMachine: { cpu_count: number; gpu_count: number; gpu_device_share: number; gpu_memory_mb: number; instance_type: string; machine_id: string; memory_bytes: number; service_name: string; service_role: string; uptime_seconds: number; };
    AdminPerformanceQueueDepth: { leased: number; oldest_pending_seconds: number | null; pending: number; queue: string; work_kind: string; };
    AdminPerformanceReport: { capacity: components["schemas"]["AdminPerformanceCapacity"]; errors: Array<components["schemas"]["AdminPerformanceErrorRow"]>; from: string | null; indicators: components["schemas"]["AdminReportIndicators"]; latency: Array<components["schemas"]["AdminPerformanceLatencyRow"]>; queue_delay: Array<components["schemas"]["AdminPerformanceLatencyRow"]>; step: string | null; throughput: Array<components["schemas"]["AdminPerformanceThroughputRow"]>; to: string | null; };
    AdminPerformanceThroughputRow: { average: number | null; bucket_start: string | null; count: number; metric: string; model: string | null; operation: string | null; queue: string | null; route: string | null; service_name: string; service_role: string; total: number; work_kind: string | null; };
    AdminReportIndicators: { estimated: boolean; estimated_records: number; provisional_records: number; settling: boolean; unpriced: boolean; unpriced_records: number; };
    AdminSettingsAlert: { attempted_version: number; created_at: string; error: string; id: number; last_good_version: number; node_id: string; };
    AdminSettingsCurrent: { locked: Array<string>; settings: unknown; version: number; };
    AdminSettingsExport: { toml: string; version: number; };
    AdminSettingsHistory: { next_cursor: number | null; versions: Array<components["schemas"]["AdminSettingsVersion"]>; };
    AdminSettingsNodeStatus: { applied_version: number; last_error: string | null; last_good_version: number; node_id: string; reported_at: string; role: string; };
    AdminSettingsPreviewRequest: { reason?: string; settings: unknown; };
    AdminSettingsRestoreRequest: { expected_version: number; reason: string; };
    AdminSettingsSaved: { applied: boolean; apply_error: string | null; settings: unknown; validation: unknown; version: number; };
    AdminSettingsSaveRequest: { expected_version: number; reason: string; settings: unknown; };
    AdminSettingsStatus: { alerts: Array<components["schemas"]["AdminSettingsAlert"]>; applied_version: number; nodes: Array<components["schemas"]["AdminSettingsNodeStatus"]>; };
    AdminSettingsVersion: { after: unknown; author: string; before: unknown; created_at: string; reason: string; restored_from: number | null; validation: unknown; version: number; };
    AdminTenantSettings: { allowed_models: Array<string>; compliance_level: string | null; limits: Record<string, number>; markup_bps: number | null; reason: string | null; retention: Record<string, number>; spend_reset_period: string | null; tenant_id: string; updated_at: string; updated_by: string | null; };
    AdminTenantSettingsRequest: { allowed_models?: Array<string> | null; compliance_level?: string; limits?: Record<string, number> | null; markup_bps?: number; reason?: string; retention?: Record<string, number> | null; spend_reset_period?: string; };
    AdminUsageReport: { from: string | null; group_by: Array<string>; indicators: components["schemas"]["AdminReportIndicators"]; next_cursor: string | null; rows: Array<components["schemas"]["AdminUsageRow"]>; step: string; to: string | null; };
    AdminUsageRow: { amount: number; app_id: string | null; billable: boolean; bucket_start: string; dimension: string; estimated: boolean; estimated_amount: number; machine: string | null; measured_amount: number; model: string | null; operation: string; overhead_cause: string | null; record_count: number; recording_id: string | null; resource_type: string | null; tenant_id: string | null; user_id: string | null; };
    AdminWorkerInfo: { active_leases: number; kinds: Array<string>; oldest_lease_expires_at: string | null; queues: Array<string>; worker_id: string; };
    AdminWorkerList: { workers: Array<components["schemas"]["AdminWorkerInfo"]>; };
    AdminWorkQueue: { failed: number; leased: number; oldest_pending_at: string | null; pending: number; queue: string; succeeded: number; };
    AdminWorkQueueList: { queues: Array<components["schemas"]["AdminWorkQueue"]>; };
    AllowDestination: { name: string; };
    AllowedDestination: { allowed: boolean; };
    AllowedSpeakerSource: { allowed: boolean; };
    AllowSpeakerSource: { name: string; };
    ApiKeyInfo: { app_id: string | null; created_at: string; expires_at: string | null; id: string; last_used_at: string | null; principal_id: string; principal_kind: string; revoked_at: string | null; role: string; scopes: Array<string>; tenant_id: string | null; };
    ApiKeyList: { keys: Array<components["schemas"]["ApiKeyInfo"]>; next_cursor?: string | null; };
    AppInfo: { created_at: string; id: string; principal_id: string | null; tenant_id: string; };
    AppList: { apps: Array<components["schemas"]["AppInfo"]>; next_cursor?: string | null; };
    BindOidcIdentity: { app_id: string; issuer: string; role: "member" | "viewer"; scopes?: Array<string>; subject: string; };
    BoundOidcIdentity: { id: string; principal_id: string; };
    BudgetAlertAmountInfo: { active: boolean; amount_usd: string; };
    BudgetAlertHistory: { items: Array<components["schemas"]["BudgetAlertHistoryItem"]>; };
    BudgetAlertHistoryItem: { batch_id: string; current_spend_usd: string; id: string; kind: string; limit_usd: string | null; period_start: string; tenant_id: string; threshold_usd: string | null; triggered_at: string; };
    BudgetAlertsInfo: { admin_limit_usd: string | null; alerts: Array<components["schemas"]["BudgetAlertAmountInfo"]>; current_spend_usd: string; effective_limit_usd: string | null; period: components["schemas"]["SpendPeriodInfo"]; reserved_spend_usd: string; tenant_id: string; tenant_limit_usd: string | null; updated_at: string; };
    CreateAdminCredential: { expires_at?: string | null; scopes: Array<string>; };
    CreateApp: { name: string; tenant_id: string; };
    CreateAppKey: { expires_at?: string | null; role: components["schemas"]["AdminKeyRole"]; scopes?: Array<string>; };
    CreatedApp: { id: string; principal_id: string; };
    CreatedKey: { id: string; key: string; };
    CreatedModelEvaluation: { id: string; };
    CreatedOAuthClient: { client: components["schemas"]["OAuthClientInfo"]; secret?: string | null; };
    CreatedTenant: { id: string; state: components["schemas"]["TenantState"]; };
    CreatedTenantInvite: { invite: components["schemas"]["TenantInviteInfo"]; token: string; };
    CreateModelEvaluation: { candidate_system: string; checksum: string; current_system: string; golden_commit: string; golden_version: string; metrics: Array<components["schemas"]["AdminModelEvaluationMetric"]>; missing_items?: number; model_id: string; model_version: string; passed: boolean; split: string; };
    CreateOAuthClient: { allowed_algorithms?: Array<string>; allowed_scopes?: Array<string>; app_id: string; aws_role_arn?: string | null; client_type: components["schemas"]["OAuthClientKind"]; jwks?: Array<components["schemas"]["OAuthJwkInput"]>; jwks_url?: string | null; name: string; workload_audience?: string | null; workload_issuer?: string | null; workload_subject_patterns?: Array<string>; };
    CreateTenant: { name: string; state?: "pending" | "active" | "suspended" | "deleting" | "rejected"; };
    CreateTenantInviteRequest: { compliance_level?: string | null; email: string; expires_in_seconds?: number | null; limits?: Record<string, number> | null; markup_bps?: number | null; spend_limit_usd?: string | null; };
    CreateTenantKey: { expires_at?: string | null; role?: string; scopes?: Array<string>; };
    DangerousChange: { loosens_compliance: boolean; shortens_audit_retention: boolean; };
    DeletedResource: { deleted: boolean; };
    DestinationInfo: { name: string; };
    DestinationList: { destinations: Array<components["schemas"]["DestinationInfo"]>; next_cursor?: string | null; };
    OAuthClientInfo: { allowed_algorithms: Array<string>; allowed_scopes: Array<string>; app_id: string; aws_role_arn?: string | null; client_type: components["schemas"]["OAuthClientKind"]; created_at: string; expires_at?: string | null; id: string; jwks_url?: string | null; keys: Array<components["schemas"]["OAuthClientKeyInfo"]>; last_used_at?: string | null; metadata_document_url?: string | null; name: string; registration_source: components["schemas"]["OAuthClientRegistrationSource"]; registration_token_id?: string | null; revoked_at?: string | null; tenant_id: string; workload_audience?: string | null; workload_issuer?: string | null; workload_subject_patterns: Array<string>; };
    OAuthClientKeyInfo: { alg: string; created_at: string; expires_at?: string | null; id: string; jwk: unknown; kid: string; revoked_at?: string | null; };
    OAuthClientKind: "secret" | "private_key_jwt" | "workload" | "aws_role";
    OAuthClientList: { clients: Array<components["schemas"]["OAuthClientInfo"]>; };
    OAuthClientRegistrationSource: "management" | "rfc7591" | "metadata_document";
    OAuthJwkInput: { alg: string; jwk: unknown; kid: string; };
    OidcIdentityInfo: { app_id: string | null; created_at: string; disabled_at: string | null; id: string; issuer: string; principal_id: string; role: string; scopes: Array<string>; tenant_id: string | null; };
    OidcIdentityList: { identities: Array<components["schemas"]["OidcIdentityInfo"]>; next_cursor?: string | null; };
    OpenApiDocument: Record<string, unknown>;
    PendingSpendPeriodInfo: { effective_at: string; length: number; start_date: string; unit: "day" | "week" | "month"; };
    QuotaPolicyInfo: { app_id: string | null; created_at: string; dimension: string; id: string; limit_value: number; scope_kind: string; tenant_id: string; };
    QuotaPolicyList: { next_cursor?: string | null; policies: Array<components["schemas"]["QuotaPolicyInfo"]>; };
    QuotaUpdated: { id: string; updated: boolean; };
    ResetUnit: "day" | "week" | "month";
    RevokedKey: { revoked: boolean; };
    RevokedOAuthClient: { revoked: boolean; };
    RotatedOAuthClient: { client: components["schemas"]["OAuthClientInfo"]; key?: null | components["schemas"]["OAuthClientKeyInfo"]; secret?: string | null; };
    RotateKey: { overlap_seconds?: number; };
    RotateOAuthClient: { jwk?: null | components["schemas"]["OAuthJwkInput"]; overlap_seconds?: number; };
    SetBudgetAlertsRequest: { alert_amounts_usd: Array<string>; reason?: string; };
    SetQuota: { app_id?: string | null; dimension: string; limit_value: number; tenant_id: string; user_ref?: string | null; };
    SetSpendLimitRequest: { limit_usd: string | null; reason?: string; };
    SetSpendPeriodRequest: { length: number; reason?: string; start_date?: string; start_new_period_now?: boolean; unit: "day" | "week" | "month"; };
    SettingChange: { after: unknown; before: unknown; key: string; locked: boolean; };
    SpeakerSourceInfo: { name: string; };
    SpeakerSourceList: { next_cursor?: string | null; sources: Array<components["schemas"]["SpeakerSourceInfo"]>; };
    SpendDefaultsInfo: { admin_limit_usd: string | null; alert_amounts_usd: Array<string>; period_length: number; period_start_date: string; period_unit: "day" | "week" | "month"; tenant_limit_usd: string | null; updated_at: string; };
    SpendLimitInfo: { admin_limit_usd: string | null; current_spend_usd: string; effective_limit_usd: string | null; pending_period: null | components["schemas"]["PendingSpendPeriodInfo"]; period: components["schemas"]["SpendPeriodInfo"]; reserved_spend_usd: string; tenant_id: string; tenant_limit_usd: string | null; updated_at: string; };
    SpendPeriodInfo: { length: number; next_reset_at: string; period_start: string; start_date: string; unit: "day" | "week" | "month"; };
    TenantApiKeyInfo: { created_at: string; expires_at?: string | null; id: string; last_used_at?: string | null; principal_id: string; revoked_at?: string | null; role: string; scopes: Array<string>; };
    TenantApiKeyList: { keys: Array<components["schemas"]["TenantApiKeyInfo"]>; next_cursor?: string | null; };
    TenantInfo: { created_at: string; id: string; name: string; state: components["schemas"]["TenantState"]; updated_at: string; };
    TenantInviteInfo: { consumed_at: string | null; consumed_tenant_id: string | null; created_at: string; expires_at: string; id: string; preset_compliance_level: string | null; preset_limits: Record<string, number>; preset_markup_bps: number | null; preset_spend_limit_usd: string | null; revoked_at: string | null; status: string; };
    TenantInviteList: { invites: Array<components["schemas"]["TenantInviteInfo"]>; next_cursor?: string | null; };
    TenantList: { next_cursor?: string | null; tenants: Array<components["schemas"]["TenantInfo"]>; };
    TenantState: "pending" | "active" | "suspended" | "deleting" | "rejected";
    UpdateAdminCredential: { expires_at?: string | null; scopes?: Array<string> | null; };
    UpdateApp: { name: string; };
    UpdateKey: { expires_at?: string | null; scopes?: Array<string> | null; };
    UpdateOidcIdentity: { disabled?: boolean | null; role?: "member" | "viewer"; scopes?: Array<string> | null; };
    UpdateQuota: { limit_value: number; };
    UpdateSpendDefaultsRequest: { admin_limit_usd: string | null; alert_amounts_usd?: Array<string> | null; apply_to_existing?: boolean; period_length: number; period_start_date?: string; period_unit: "day" | "week" | "month"; reason?: string; tenant_limit_usd: string | null; };
    UpdateTenant: { name?: string | null; state?: "pending" | "active" | "suspended" | "deleting" | "rejected"; };
    ValidationOutcome: { changes: Array<components["schemas"]["SettingChange"]>; dangerous: components["schemas"]["DangerousChange"]; errors: Array<string>; valid: boolean; warnings: Array<string>; };
    };
}

export interface operations {
    openapiAdmin: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["OpenApiDocument"] } };
        };
    };
    listApps: {
        parameters: {
            query?: { tenant_id?: string; limit?: number; cursor?: string; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AppList"] } };
        };
    };
    createApp: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["CreateApp"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["CreatedApp"] } };
        };
    };
    getApp: {
        parameters: {
            query?: never;
            header?: never;
            path?: { app_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AppInfo"] } };
        };
    };
    deleteApp: {
        parameters: {
            query?: never;
            header?: never;
            path?: { app_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["DeletedResource"] } };
        };
    };
    updateApp: {
        parameters: {
            query?: never;
            header?: never;
            path?: { app_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["UpdateApp"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["AppInfo"] } };
        };
    };
    listDestinations: {
        parameters: {
            query?: { limit?: number; cursor?: string; };
            header?: never;
            path?: { app_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["DestinationList"] } };
        };
    };
    allowDestination: {
        parameters: {
            query?: never;
            header?: never;
            path?: { app_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["AllowDestination"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["AllowedDestination"] } };
        };
    };
    getDestination: {
        parameters: {
            query?: never;
            header?: never;
            path?: { app_id: string; name: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["DestinationInfo"] } };
        };
    };
    putDestination: {
        parameters: {
            query?: never;
            header?: never;
            path?: { app_id: string; name: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AllowedDestination"] } };
        };
    };
    deleteDestination: {
        parameters: {
            query?: never;
            header?: never;
            path?: { app_id: string; name: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["DeletedResource"] } };
        };
    };
    listAppKeys: {
        parameters: {
            query?: { limit?: number; cursor?: string; };
            header?: never;
            path?: { app_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["ApiKeyList"] } };
        };
    };
    createAppKey: {
        parameters: {
            query?: never;
            header?: never;
            path?: { app_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["CreateAppKey"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["CreatedKey"] } };
        };
    };
    listSpeakerSources: {
        parameters: {
            query?: { limit?: number; cursor?: string; };
            header?: never;
            path?: { app_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["SpeakerSourceList"] } };
        };
    };
    allowSpeakerSource: {
        parameters: {
            query?: never;
            header?: never;
            path?: { app_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["AllowSpeakerSource"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["AllowedSpeakerSource"] } };
        };
    };
    getSpeakerSource: {
        parameters: {
            query?: never;
            header?: never;
            path?: { app_id: string; name: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["SpeakerSourceInfo"] } };
        };
    };
    putSpeakerSource: {
        parameters: {
            query?: never;
            header?: never;
            path?: { app_id: string; name: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AllowedSpeakerSource"] } };
        };
    };
    deleteSpeakerSource: {
        parameters: {
            query?: never;
            header?: never;
            path?: { app_id: string; name: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["DeletedResource"] } };
        };
    };
    listAdminAudit: {
        parameters: {
            query?: { tenant_id?: string; action?: string; target_type?: string; target_id?: string; actor_principal_id?: string; actor_key_id?: string; reported_actor?: string; after?: string; before?: string; cursor?: number; limit?: number; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminAuditList"] } };
        };
    };
    getAdminClusterState: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminClusterState"] } };
        };
    };
    listAdminCosts: {
        parameters: {
            query?: { from?: string; to?: string; tenant_id?: string; app_id?: string; user_id?: string; recording_id?: string; model?: string; machine?: string; resource_type?: string; group_by?: Array<string>; step?: string; cursor?: string; limit?: number; format?: string; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminCostReport"] } };
        };
    };
    listAdminMachineCosts: {
        parameters: {
            query?: { from?: string; to?: string; machine?: string; cursor?: string; limit?: number; format?: string; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminMachineCostReport"] } };
        };
    };
    listAdminOverheadCosts: {
        parameters: {
            query?: { from?: string; to?: string; tenant_id?: string; cursor?: string; limit?: number; format?: string; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminOverheadReport"] } };
        };
    };
    listAdminCredentials: {
        parameters: {
            query?: { limit?: number; cursor?: string; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminCredentialList"] } };
        };
    };
    createAdminCredential: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["CreateAdminCredential"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["CreatedKey"] } };
        };
    };
    getAdminCredential: {
        parameters: {
            query?: never;
            header?: never;
            path?: { key_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["ApiKeyInfo"] } };
        };
    };
    revokeAdminCredential: {
        parameters: {
            query?: never;
            header?: never;
            path?: { key_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["RevokedKey"] } };
        };
    };
    updateAdminCredential: {
        parameters: {
            query?: never;
            header?: never;
            path?: { key_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["UpdateAdminCredential"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["ApiKeyInfo"] } };
        };
    };
    rotateAdminCredential: {
        parameters: {
            query?: never;
            header?: never;
            path?: { key_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["RotateKey"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["CreatedKey"] } };
        };
    };
    getAdminEmailStats: {
        parameters: {
            query?: { tenant_id?: string; message_type?: string; after?: string; before?: string; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminEmailStats"] } };
        };
    };
    listAdminEmailSuppressions: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminEmailSuppressionList"] } };
        };
    };
    clearAdminEmailSuppression: {
        parameters: {
            query?: never;
            header?: never;
            path?: { address_hash: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["DeletedResource"] } };
        };
    };
    listAdminJobs: {
        parameters: {
            query?: { tenant_id?: string; app_id?: string; session_id?: string; status?: string; queue?: string; model_id?: string; cursor?: string; limit?: number; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminJobList"] } };
        };
    };
    getAdminJob: {
        parameters: {
            query?: never;
            header?: never;
            path?: { job_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminJobDetail"] } };
        };
    };
    listKeys: {
        parameters: {
            query?: { tenant_id?: string; app_id?: string; role?: string; limit?: number; cursor?: string; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["ApiKeyList"] } };
        };
    };
    getKey: {
        parameters: {
            query?: never;
            header?: never;
            path?: { key_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["ApiKeyInfo"] } };
        };
    };
    revokeKey: {
        parameters: {
            query?: never;
            header?: never;
            path?: { key_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["RevokedKey"] } };
        };
    };
    updateKey: {
        parameters: {
            query?: never;
            header?: never;
            path?: { key_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["UpdateKey"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["ApiKeyInfo"] } };
        };
    };
    rotateKey: {
        parameters: {
            query?: never;
            header?: never;
            path?: { key_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["RotateKey"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["CreatedKey"] } };
        };
    };
    listAdminModelAudit: {
        parameters: {
            query?: { tenant_id?: string; app_id?: string; session_id?: string; job_id?: string; model?: string; checksum?: string; override?: boolean; purpose?: string; after?: string; before?: string; cursor?: number; limit?: number; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminModelAuditList"] } };
        };
    };
    listAdminModelEvaluations: {
        parameters: {
            query?: { model_id?: string; model_version?: string; after?: string; before?: string; cursor?: string; limit?: number; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminModelEvaluationList"] } };
        };
    };
    recordAdminModelEvaluation: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["CreateModelEvaluation"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["CreatedModelEvaluation"] } };
        };
    };
    listAdminModelShadows: {
        parameters: {
            query?: { model_id?: string; model_version?: string; session_id?: string; job_id?: string; outcome?: string; after?: string; before?: string; cursor?: string; limit?: number; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminModelShadowResultList"] } };
        };
    };
    listAdminModels: {
        parameters: {
            query?: { cursor?: string; limit?: number; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminModelList"] } };
        };
    };
    getAdminModel: {
        parameters: {
            query?: never;
            header?: never;
            path?: { model_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminModelInfo"] } };
        };
    };
    promoteAdminModel: {
        parameters: {
            query?: never;
            header?: never;
            path?: { model_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["AdminModelLifecycleRequest"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminModelLifecycleResult"] } };
        };
    };
    rollbackAdminModel: {
        parameters: {
            query?: never;
            header?: never;
            path?: { model_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminModelLifecycleResult"] } };
        };
    };
    listAdminModelVersions: {
        parameters: {
            query?: never;
            header?: never;
            path?: { model_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminModelVersionList"] } };
        };
    };
    listOAuthClients: {
        parameters: {
            query?: { tenant_id?: string; app_id?: string; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["OAuthClientList"] } };
        };
    };
    createOAuthClient: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["CreateOAuthClient"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["CreatedOAuthClient"] } };
        };
    };
    getOAuthClient: {
        parameters: {
            query?: never;
            header?: never;
            path?: { client_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["OAuthClientInfo"] } };
        };
    };
    revokeOAuthClient: {
        parameters: {
            query?: never;
            header?: never;
            path?: { client_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["RevokedOAuthClient"] } };
        };
    };
    rotateOAuthClient: {
        parameters: {
            query?: never;
            header?: never;
            path?: { client_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["RotateOAuthClient"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["RotatedOAuthClient"] } };
        };
    };
    listOidcIdentities: {
        parameters: {
            query?: { app_id?: string; principal_id?: string; issuer?: string; include_disabled?: boolean; limit?: number; cursor?: string; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["OidcIdentityList"] } };
        };
    };
    bindOidcIdentity: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["BindOidcIdentity"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["BoundOidcIdentity"] } };
        };
    };
    getOidcIdentity: {
        parameters: {
            query?: never;
            header?: never;
            path?: { identity_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["OidcIdentityInfo"] } };
        };
    };
    deleteOidcIdentity: {
        parameters: {
            query?: never;
            header?: never;
            path?: { identity_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["DeletedResource"] } };
        };
    };
    updateOidcIdentity: {
        parameters: {
            query?: never;
            header?: never;
            path?: { identity_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["UpdateOidcIdentity"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["OidcIdentityInfo"] } };
        };
    };
    getAdminPerformance: {
        parameters: {
            query?: { from?: string; to?: string; step?: string; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminPerformanceReport"] } };
        };
    };
    listAdminWorkQueues: {
        parameters: {
            query?: { tenant_id?: string; app_id?: string; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminWorkQueueList"] } };
        };
    };
    listQuotas: {
        parameters: {
            query?: { tenant_id?: string; app_id?: string; scope_kind?: string; dimension?: string; limit?: number; cursor?: string; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["QuotaPolicyList"] } };
        };
    };
    setQuota: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["SetQuota"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["QuotaUpdated"] } };
        };
    };
    getQuota: {
        parameters: {
            query?: never;
            header?: never;
            path?: { policy_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["QuotaPolicyInfo"] } };
        };
    };
    deleteQuota: {
        parameters: {
            query?: never;
            header?: never;
            path?: { policy_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["DeletedResource"] } };
        };
    };
    updateQuota: {
        parameters: {
            query?: never;
            header?: never;
            path?: { policy_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["UpdateQuota"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["QuotaPolicyInfo"] } };
        };
    };
    getSettings: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminSettingsCurrent"] } };
        };
    };
    saveSettings: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["AdminSettingsSaveRequest"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminSettingsSaved"] } };
        };
    };
    exportSettings: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminSettingsExport"] } };
        };
    };
    listSettingsHistory: {
        parameters: {
            query?: { limit?: number; before?: number; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminSettingsHistory"] } };
        };
    };
    getSettingsVersion: {
        parameters: {
            query?: never;
            header?: never;
            path?: { version: number; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminSettingsVersion"] } };
        };
    };
    previewSettings: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["AdminSettingsPreviewRequest"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["ValidationOutcome"] } };
        };
    };
    restoreSettings: {
        parameters: {
            query?: never;
            header?: never;
            path?: { version: number; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["AdminSettingsRestoreRequest"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminSettingsSaved"] } };
        };
    };
    getSettingsStatus: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminSettingsStatus"] } };
        };
    };
    getAdminSpendDefaults: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["SpendDefaultsInfo"] } };
        };
    };
    updateAdminSpendDefaults: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["UpdateSpendDefaultsRequest"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["SpendDefaultsInfo"] } };
        };
    };
    listTenantInvites: {
        parameters: {
            query?: { limit?: number; cursor?: string; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["TenantInviteList"] } };
        };
    };
    createTenantInvite: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["CreateTenantInviteRequest"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["CreatedTenantInvite"] } };
        };
    };
    revokeTenantInvite: {
        parameters: {
            query?: never;
            header?: never;
            path?: { invite_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["TenantInviteInfo"] } };
        };
    };
    listTenants: {
        parameters: {
            query?: { state?: components["schemas"]["TenantState"]; limit?: number; cursor?: string; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["TenantList"] } };
        };
    };
    createTenant: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["CreateTenant"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["CreatedTenant"] } };
        };
    };
    getTenant: {
        parameters: {
            query?: never;
            header?: never;
            path?: { tenant_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["TenantInfo"] } };
        };
    };
    deleteTenant: {
        parameters: {
            query?: never;
            header?: never;
            path?: { tenant_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["TenantInfo"] } };
        };
    };
    updateTenant: {
        parameters: {
            query?: never;
            header?: never;
            path?: { tenant_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["UpdateTenant"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["TenantInfo"] } };
        };
    };
    activateTenant: {
        parameters: {
            query?: never;
            header?: never;
            path?: { tenant_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["TenantInfo"] } };
        };
    };
    approveTenantSignup: {
        parameters: {
            query?: never;
            header?: never;
            path?: { tenant_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["TenantInfo"] } };
        };
    };
    getAdminBudgetAlerts: {
        parameters: {
            query?: never;
            header?: never;
            path?: { tenant_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["BudgetAlertsInfo"] } };
        };
    };
    setAdminBudgetAlerts: {
        parameters: {
            query?: never;
            header?: never;
            path?: { tenant_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["SetBudgetAlertsRequest"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["BudgetAlertsInfo"] } };
        };
    };
    listAdminBudgetAlertHistory: {
        parameters: {
            query?: never;
            header?: never;
            path?: { tenant_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["BudgetAlertHistory"] } };
        };
    };
    listTenantKeys: {
        parameters: {
            query?: { limit?: number; cursor?: string; };
            header?: never;
            path?: { tenant_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["TenantApiKeyList"] } };
        };
    };
    createTenantKey: {
        parameters: {
            query?: never;
            header?: never;
            path?: { tenant_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["CreateTenantKey"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["CreatedKey"] } };
        };
    };
    rejectTenantSignup: {
        parameters: {
            query?: never;
            header?: never;
            path?: { tenant_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["TenantInfo"] } };
        };
    };
    getTenantSettings: {
        parameters: {
            query?: never;
            header?: never;
            path?: { tenant_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminTenantSettings"] } };
        };
    };
    putTenantSettings: {
        parameters: {
            query?: never;
            header?: never;
            path?: { tenant_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["AdminTenantSettingsRequest"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminTenantSettings"] } };
        };
    };
    deleteTenantSettings: {
        parameters: {
            query?: never;
            header?: never;
            path?: { tenant_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["DeletedResource"] } };
        };
    };
    getAdminSpendLimit: {
        parameters: {
            query?: never;
            header?: never;
            path?: { tenant_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["SpendLimitInfo"] } };
        };
    };
    setAdminSpendLimit: {
        parameters: {
            query?: never;
            header?: never;
            path?: { tenant_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["SetSpendLimitRequest"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["SpendLimitInfo"] } };
        };
    };
    setAdminSpendPeriod: {
        parameters: {
            query?: never;
            header?: never;
            path?: { tenant_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["SetSpendPeriodRequest"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["SpendLimitInfo"] } };
        };
    };
    suspendTenant: {
        parameters: {
            query?: never;
            header?: never;
            path?: { tenant_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["TenantInfo"] } };
        };
    };
    listAdminUsage: {
        parameters: {
            query?: { from?: string; to?: string; tenant_id?: string; app_id?: string; user_id?: string; recording_id?: string; model?: string; machine?: string; resource_type?: string; group_by?: Array<string>; step?: string; cursor?: string; limit?: number; format?: string; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminUsageReport"] } };
        };
    };
    listWorkerKeys: {
        parameters: {
            query?: { limit?: number; cursor?: string; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["ApiKeyList"] } };
        };
    };
    createWorkerKey: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["CreatedKey"] } };
        };
    };
    getWorkerKey: {
        parameters: {
            query?: never;
            header?: never;
            path?: { key_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["ApiKeyInfo"] } };
        };
    };
    revokeWorkerKey: {
        parameters: {
            query?: never;
            header?: never;
            path?: { key_id: string; };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["RevokedKey"] } };
        };
    };
    updateWorkerKey: {
        parameters: {
            query?: never;
            header?: never;
            path?: { key_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["UpdateKey"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["ApiKeyInfo"] } };
        };
    };
    rotateWorkerKey: {
        parameters: {
            query?: never;
            header?: never;
            path?: { key_id: string; };
            cookie?: never;
        };
        requestBody?: { content: { "application/json": components["schemas"]["RotateKey"] } };
        responses: {
        200: { content: { "application/json": components["schemas"]["CreatedKey"] } };
        };
    };
    listAdminWorkers: {
        parameters: {
            query?: { tenant_id?: string; app_id?: string; };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
        200: { content: { "application/json": components["schemas"]["AdminWorkerList"] } };
        };
    };
}
