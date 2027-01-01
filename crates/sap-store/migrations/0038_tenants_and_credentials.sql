-- Tenant lifecycle state and deployment-wide defaults for new tenants.
ALTER TABLE tenants
    ADD COLUMN state text NOT NULL DEFAULT 'active'
        CHECK (state IN ('pending', 'active', 'suspended', 'deleting')),
    ADD COLUMN updated_at timestamptz NOT NULL DEFAULT now();

ALTER TABLE principals DROP CONSTRAINT principals_check;
ALTER TABLE principals DROP CONSTRAINT principals_kind_check;
ALTER TABLE principals ADD CONSTRAINT principals_kind_check CHECK (
    kind IN ('sysadmin', 'service', 'tenant_admin', 'app', 'user')
) NOT VALID;
ALTER TABLE principals VALIDATE CONSTRAINT principals_kind_check;
ALTER TABLE principals ADD CONSTRAINT principals_scope_check CHECK (
    (kind IN ('sysadmin', 'service') AND tenant_id IS NULL AND app_id IS NULL AND external_ref IS NULL)
    OR
    (kind = 'tenant_admin' AND tenant_id IS NOT NULL AND app_id IS NULL AND external_ref IS NULL)
    OR
    (kind = 'app' AND tenant_id IS NOT NULL AND app_id IS NOT NULL AND external_ref IS NULL)
    OR
    (kind = 'user' AND tenant_id IS NOT NULL AND app_id IS NOT NULL AND external_ref IS NOT NULL)
);

CREATE UNIQUE INDEX principals_one_tenant_admin
    ON principals (tenant_id)
    WHERE kind = 'tenant_admin';

ALTER TABLE api_keys DROP CONSTRAINT api_keys_role_check;
ALTER TABLE api_keys ADD CONSTRAINT api_keys_role_check
    CHECK (role IN ('sysadmin', 'tenant_admin', 'member', 'viewer', 'worker'));

ALTER TABLE oidc_identities DROP CONSTRAINT oidc_identities_role_check;
ALTER TABLE oidc_identities ADD CONSTRAINT oidc_identities_role_check
    CHECK (role IN ('sysadmin', 'tenant_admin', 'member', 'viewer', 'worker'));

-- Usage and billing rows survive tenant content deletion with their original ids.
ALTER TABLE usage_events DROP CONSTRAINT usage_events_app_id_fkey;
ALTER TABLE quota_reservations DROP CONSTRAINT quota_reservations_app_id_fkey;

-- Audit history outlives deleted tenant principals while recording who acted when known.
ALTER TABLE admin_audit DROP CONSTRAINT admin_audit_actor_principal_id_fkey;
ALTER TABLE admin_audit ADD CONSTRAINT admin_audit_actor_principal_id_fkey
    FOREIGN KEY (actor_principal_id) REFERENCES principals (id) ON DELETE SET NULL;

CREATE TABLE tenant_default_limits (
    dimension text PRIMARY KEY CHECK (dimension <> ''),
    limit_value bigint NOT NULL CHECK (limit_value >= -1),
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- Explicit finite defaults; unlimited (-1) must be chosen by the operator.
INSERT INTO tenant_default_limits (dimension, limit_value) VALUES
    ('concurrent_jobs', 64),
    ('concurrent_live_sessions', 64),
    ('uploaded_bytes_month', 107374182400),
    ('processed_audio_seconds_month', 1000000),
    ('llm_tokens_month', 100000000),
    ('tts_characters_month', 100000000),
    ('stored_bytes', 214748364800),
    ('ws_connections', 256),
    ('requests_per_minute', 6000)
ON CONFLICT (dimension) DO NOTHING;
