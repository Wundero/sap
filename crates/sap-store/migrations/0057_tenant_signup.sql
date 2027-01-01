-- Tenant sign-up invites, verified sign-up requests, rate limits, and rejected tenants.

ALTER TABLE tenants DROP CONSTRAINT tenants_state_check;
ALTER TABLE tenants ADD CONSTRAINT tenants_state_check
    CHECK (state IN ('pending', 'active', 'suspended', 'deleting', 'rejected'));

CREATE TABLE tenant_invites (
    id uuid PRIMARY KEY,
    token_hash text NOT NULL UNIQUE CHECK (char_length(token_hash) = 64),
    recipient_hash text NOT NULL CHECK (char_length(recipient_hash) = 64),
    preset_limits jsonb NOT NULL DEFAULT '{}'::jsonb
        CHECK (jsonb_typeof(preset_limits) = 'object'),
    preset_spend_limit_usd numeric
        CHECK (preset_spend_limit_usd IS NULL OR preset_spend_limit_usd >= 0),
    preset_markup_bps integer
        CHECK (preset_markup_bps IS NULL OR preset_markup_bps BETWEEN 0 AND 100000),
    preset_compliance_level text CHECK (
        preset_compliance_level IS NULL
        OR preset_compliance_level IN ('local', 'private', 'baa', 'open')
    ),
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz,
    consumed_at timestamptz,
    consumed_tenant_id uuid REFERENCES tenants (id) ON DELETE SET NULL,
    created_by_principal_id uuid REFERENCES principals (id) ON DELETE SET NULL,
    created_by_key_id uuid REFERENCES api_keys (id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX tenant_invites_created ON tenant_invites (created_at, id);
CREATE INDEX tenant_invites_expiry ON tenant_invites (expires_at);

CREATE TABLE signup_requests (
    id uuid PRIMARY KEY,
    mode text NOT NULL CHECK (mode IN ('invite', 'approval', 'open')),
    invite_id uuid REFERENCES tenant_invites (id) ON DELETE SET NULL,
    tenant_id uuid REFERENCES tenants (id) ON DELETE SET NULL,
    tenant_name text NOT NULL CHECK (char_length(tenant_name) BETWEEN 1 AND 200),
    address_ciphertext text NOT NULL CHECK (char_length(address_ciphertext) > 0),
    address_hash text NOT NULL UNIQUE CHECK (char_length(address_hash) = 64),
    status text NOT NULL CHECK (
        status IN ('pending_verification', 'verified_pending', 'active', 'rejected')
    ),
    verified_at timestamptz,
    credential_issued_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX signup_requests_tenant ON signup_requests (tenant_id)
    WHERE tenant_id IS NOT NULL;
CREATE INDEX signup_requests_status ON signup_requests (status, created_at);

ALTER TABLE email_verification_tokens
    ADD COLUMN signup_id uuid REFERENCES signup_requests (id) ON DELETE CASCADE;
CREATE INDEX email_verification_tokens_signup
    ON email_verification_tokens (signup_id)
    WHERE signup_id IS NOT NULL;

CREATE TABLE signup_rate_limits (
    key text NOT NULL CHECK (char_length(key) BETWEEN 1 AND 200),
    window_start timestamptz NOT NULL,
    used bigint NOT NULL CHECK (used >= 0),
    PRIMARY KEY (key, window_start)
);

CREATE INDEX signup_rate_limits_window ON signup_rate_limits (window_start);
