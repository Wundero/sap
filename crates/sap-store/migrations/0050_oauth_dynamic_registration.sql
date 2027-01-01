-- Dynamic OAuth client registration: tenant registration tokens, RFC 7591/7592 client
-- management state, client ID metadata document approvals, and unused-client expiry.
CREATE TABLE oauth_registration_tokens (
    id uuid PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id),
    app_id uuid NOT NULL REFERENCES apps (id) ON DELETE CASCADE,
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 200),
    token_hash bytea NOT NULL UNIQUE,
    allowed_scopes text[] NOT NULL DEFAULT '{}',
    allowed_client_types text[] NOT NULL,
    expires_at timestamptz NOT NULL,
    max_uses bigint NOT NULL CHECK (max_uses > 0),
    uses_count bigint NOT NULL DEFAULT 0 CHECK (uses_count >= 0),
    created_by_principal_id uuid REFERENCES principals (id),
    created_at timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz,
    revoked_at timestamptz,
    CHECK (cardinality(allowed_client_types) > 0)
);

CREATE INDEX oauth_registration_tokens_app
    ON oauth_registration_tokens (app_id, created_at DESC, id DESC);
CREATE INDEX oauth_registration_tokens_tenant
    ON oauth_registration_tokens (tenant_id);

ALTER TABLE oauth_clients
    ADD COLUMN registration_token_id uuid REFERENCES oauth_registration_tokens (id) ON DELETE SET NULL,
    ADD COLUMN registration_access_token_hash bytea UNIQUE,
    ADD COLUMN registration_source text NOT NULL DEFAULT 'management'
        CHECK (registration_source IN ('management', 'rfc7591', 'metadata_document')),
    ADD COLUMN external_client_id text UNIQUE,
    ADD COLUMN expires_at timestamptz,
    ADD COLUMN last_used_at timestamptz;

CREATE INDEX oauth_clients_registration_token
    ON oauth_clients (registration_token_id)
    WHERE registration_token_id IS NOT NULL;
CREATE INDEX oauth_clients_expires
    ON oauth_clients (expires_at)
    WHERE expires_at IS NOT NULL;
