-- OAuth client-credentials clients, rotating credentials, short-lived DB-checked tokens,
-- and assertion replay records.
CREATE TABLE oauth_clients (
    id uuid PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id),
    app_id uuid NOT NULL REFERENCES apps (id),
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 200),
    client_type text NOT NULL CHECK (client_type IN ('secret', 'private_key_jwt', 'workload')),
    allowed_scopes text[] NOT NULL DEFAULT '{}',
    allowed_algorithms text[] NOT NULL DEFAULT '{}',
    jwks_url text,
    workload_issuer text,
    workload_audience text,
    workload_subject_patterns text[] NOT NULL DEFAULT '{}',
    created_at timestamptz NOT NULL DEFAULT now(),
    revoked_at timestamptz,
    CHECK (
        client_type = 'secret'
        OR cardinality(allowed_algorithms) > 0
    ),
    CHECK (
        client_type <> 'workload'
        OR (
            workload_issuer IS NOT NULL
            AND workload_audience IS NOT NULL
            AND cardinality(workload_subject_patterns) > 0
            AND jwks_url IS NOT NULL
        )
    )
);

CREATE INDEX oauth_clients_app ON oauth_clients (app_id);
CREATE INDEX oauth_clients_tenant ON oauth_clients (tenant_id);

CREATE TABLE oauth_client_secrets (
    id uuid PRIMARY KEY,
    client_id uuid NOT NULL REFERENCES oauth_clients (id) ON DELETE CASCADE,
    secret_hash bytea NOT NULL UNIQUE,
    expires_at timestamptz,
    revoked_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz
);

CREATE INDEX oauth_client_secrets_client ON oauth_client_secrets (client_id);

CREATE TABLE oauth_client_keys (
    id uuid PRIMARY KEY,
    client_id uuid NOT NULL REFERENCES oauth_clients (id) ON DELETE CASCADE,
    kid text NOT NULL,
    alg text NOT NULL,
    jwk jsonb NOT NULL,
    expires_at timestamptz,
    revoked_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX oauth_client_keys_kid ON oauth_client_keys (client_id, kid);

CREATE TABLE oauth_tokens (
    id uuid PRIMARY KEY,
    token_hash bytea NOT NULL UNIQUE,
    client_id uuid NOT NULL REFERENCES oauth_clients (id) ON DELETE CASCADE,
    principal_id uuid NOT NULL REFERENCES principals (id) ON DELETE CASCADE,
    tenant_id uuid NOT NULL REFERENCES tenants (id),
    app_id uuid NOT NULL REFERENCES apps (id),
    scopes text[] NOT NULL DEFAULT '{}',
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz
);

CREATE INDEX oauth_tokens_client ON oauth_tokens (client_id);
CREATE INDEX oauth_tokens_expires ON oauth_tokens (expires_at);

CREATE TABLE oauth_assertion_replays (
    client_id uuid NOT NULL REFERENCES oauth_clients (id) ON DELETE CASCADE,
    jti text NOT NULL,
    expires_at timestamptz NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (client_id, jti)
);

CREATE INDEX oauth_assertion_replays_expires ON oauth_assertion_replays (expires_at);
