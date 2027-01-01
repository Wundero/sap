-- Verified tenant email contacts, hashed single-use verification links,
-- message preferences/unsubscribe tokens, and address rate limits.

CREATE TABLE email_contacts (
    id uuid PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    purpose text NOT NULL CHECK (purpose IN ('billing', 'security', 'general')),
    address_ciphertext text NOT NULL CHECK (char_length(address_ciphertext) > 0),
    address_hash text NOT NULL CHECK (char_length(address_hash) = 64),
    verified_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, purpose, address_hash)
);

CREATE INDEX email_contacts_tenant
    ON email_contacts (tenant_id, created_at, id);
CREATE INDEX email_contacts_verified_purpose
    ON email_contacts (tenant_id, purpose)
    WHERE verified_at IS NOT NULL;

CREATE TABLE email_verification_tokens (
    id uuid PRIMARY KEY,
    tenant_id uuid REFERENCES tenants (id) ON DELETE CASCADE,
    contact_id uuid REFERENCES email_contacts (id) ON DELETE CASCADE,
    purpose text NOT NULL CHECK (purpose IN ('contact', 'signup')),
    address_hash text NOT NULL CHECK (char_length(address_hash) = 64),
    token_hash text NOT NULL UNIQUE CHECK (char_length(token_hash) = 64),
    expires_at timestamptz NOT NULL,
    consumed_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX email_verification_tokens_contact
    ON email_verification_tokens (contact_id, created_at DESC)
    WHERE contact_id IS NOT NULL;
CREATE INDEX email_verification_tokens_address
    ON email_verification_tokens (address_hash, created_at DESC);
CREATE INDEX email_verification_tokens_expiry
    ON email_verification_tokens (expires_at);

CREATE TABLE email_message_preferences (
    id uuid PRIMARY KEY,
    tenant_id uuid REFERENCES tenants (id) ON DELETE CASCADE,
    scope_key text NOT NULL CHECK (char_length(scope_key) BETWEEN 1 AND 80),
    address_hash text NOT NULL CHECK (char_length(address_hash) = 64),
    message_type text NOT NULL CHECK (
        message_type IN (
            'budget_alert',
            'credential_created',
            'credential_expiring',
            'admin_signup_waiting',
            'admin_email_failing'
        )
    ),
    enabled boolean NOT NULL DEFAULT true,
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (scope_key, address_hash, message_type)
);

CREATE INDEX email_message_preferences_tenant
    ON email_message_preferences (tenant_id)
    WHERE tenant_id IS NOT NULL;

CREATE TABLE email_unsubscribe_tokens (
    token_hash text PRIMARY KEY CHECK (char_length(token_hash) = 64),
    tenant_id uuid REFERENCES tenants (id) ON DELETE CASCADE,
    scope_key text NOT NULL CHECK (char_length(scope_key) BETWEEN 1 AND 80),
    address_hash text NOT NULL CHECK (char_length(address_hash) = 64),
    message_type text NOT NULL CHECK (
        message_type IN (
            'budget_alert',
            'credential_created',
            'credential_expiring',
            'admin_signup_waiting',
            'admin_email_failing'
        )
    ),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX email_unsubscribe_tokens_tenant
    ON email_unsubscribe_tokens (tenant_id)
    WHERE tenant_id IS NOT NULL;
CREATE INDEX email_unsubscribe_tokens_created
    ON email_unsubscribe_tokens (created_at);

CREATE TABLE email_address_rate_limits (
    address_hash text NOT NULL CHECK (char_length(address_hash) = 64),
    window_start timestamptz NOT NULL,
    used bigint NOT NULL CHECK (used >= 0),
    PRIMARY KEY (address_hash, window_start)
);

CREATE INDEX email_address_rate_limits_window
    ON email_address_rate_limits (window_start);
