/**
 * Generated from openapi/admin.json. Run `bun run generate:api` to regenerate.
 * Do not edit directly.
 */
export interface components {
    schemas: {
    AdminAuditItem: { action: string; actor_key_id: string | null; actor_principal_id: string | null; after: unknown; before: unknown; created_at: string; id: number; reported_actor: string | null; target_id: string; target_type: string; tenant_id: string | null; };
    AdminAuditList: { items: Array<components["schemas"]["AdminAuditItem"]>; next_cursor: number | null; };
    AdminCredentialList: { credentials: Array<components["schemas"]["ApiKeyInfo"]>; next_cursor?: string | null; };
    AdminKeyRole: "member" | "viewer";
    AdminModelAuditCompliance: { allow_foreign_residency: boolean; level: string; overridden: boolean; zero_retention: boolean; };
    AdminModelAuditItem: { app_id: string; checksum: string; compliance: components["schemas"]["AdminModelAuditCompliance"]; created_at: string; event_id: string; id: string; job_id: string | null; model_id: string; model_version: string; parameters: unknown; prev_hash: string; purpose: string; record_hash: string; seq: number; session_id: string | null; tenant_id: string; };
    AdminModelAuditList: { items: Array<components["schemas"]["AdminModelAuditItem"]>; next_cursor: number | null; };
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
    CreateAdminCredential: { expires_at?: string | null; scopes: Array<string>; };
    CreateApp: { name: string; tenant_id: string; };
    CreateAppKey: { expires_at?: string | null; role: components["schemas"]["AdminKeyRole"]; scopes?: Array<string>; };
    CreatedApp: { id: string; principal_id: string; };
    CreatedKey: { id: string; key: string; };
    CreatedTenant: { id: string; state: components["schemas"]["TenantState"]; };
    CreateTenant: { name: string; state?: "pending" | "active" | "suspended" | "deleting"; };
    CreateTenantKey: { expires_at?: string | null; role?: string; scopes?: Array<string>; };
    DeletedResource: { deleted: boolean; };
    DestinationInfo: { name: string; };
    DestinationList: { destinations: Array<components["schemas"]["DestinationInfo"]>; next_cursor?: string | null; };
    OidcIdentityInfo: { app_id: string | null; created_at: string; disabled_at: string | null; id: string; issuer: string; principal_id: string; role: string; scopes: Array<string>; tenant_id: string | null; };
    OidcIdentityList: { identities: Array<components["schemas"]["OidcIdentityInfo"]>; next_cursor?: string | null; };
    OpenApiDocument: Record<string, unknown>;
    QuotaPolicyInfo: { app_id: string | null; created_at: string; dimension: string; id: string; limit_value: number; scope_kind: string; tenant_id: string; };
    QuotaPolicyList: { next_cursor?: string | null; policies: Array<components["schemas"]["QuotaPolicyInfo"]>; };
    QuotaUpdated: { id: string; updated: boolean; };
    RevokedKey: { revoked: boolean; };
    RotateKey: { overlap_seconds?: number; };
    SetQuota: { app_id?: string | null; dimension: string; limit_value: number; tenant_id: string; user_ref?: string | null; };
    SpeakerSourceInfo: { name: string; };
    SpeakerSourceList: { next_cursor?: string | null; sources: Array<components["schemas"]["SpeakerSourceInfo"]>; };
    TenantApiKeyInfo: { created_at: string; expires_at?: string | null; id: string; last_used_at?: string | null; principal_id: string; revoked_at?: string | null; role: string; scopes: Array<string>; };
    TenantApiKeyList: { keys: Array<components["schemas"]["TenantApiKeyInfo"]>; next_cursor?: string | null; };
    TenantInfo: { created_at: string; id: string; name: string; state: components["schemas"]["TenantState"]; updated_at: string; };
    TenantList: { next_cursor?: string | null; tenants: Array<components["schemas"]["TenantInfo"]>; };
    TenantState: "pending" | "active" | "suspended" | "deleting";
    UpdateAdminCredential: { expires_at?: string | null; scopes?: Array<string> | null; };
    UpdateApp: { name: string; };
    UpdateKey: { expires_at?: string | null; scopes?: Array<string> | null; };
    UpdateOidcIdentity: { disabled?: boolean | null; role?: "member" | "viewer"; scopes?: Array<string> | null; };
    UpdateQuota: { limit_value: number; };
    UpdateTenant: { name?: string | null; state?: "pending" | "active" | "suspended" | "deleting"; };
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
}
