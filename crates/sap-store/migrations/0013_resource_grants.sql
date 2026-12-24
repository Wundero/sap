CREATE TABLE resource_grants (
    id uuid PRIMARY KEY,
    secret_hash bytea NOT NULL UNIQUE,
    tenant_id uuid NOT NULL REFERENCES tenants (id),
    app_id uuid NOT NULL REFERENCES apps (id),
    resource_kind text NOT NULL CHECK (resource_kind IN ('recording', 'conversation', 'tts_request', 'speaker')),
    resource_id uuid NOT NULL,
    user_ref text NOT NULL CHECK (char_length(user_ref) BETWEEN 1 AND 512),
    role text NOT NULL CHECK (role IN ('member', 'viewer')),
    scopes text[] NOT NULL DEFAULT '{}',
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz
);

CREATE INDEX resource_grants_resource
    ON resource_grants (tenant_id, app_id, resource_kind, resource_id);

CREATE TABLE live_tickets (
    id uuid PRIMARY KEY,
    grant_id uuid NOT NULL REFERENCES resource_grants (id) ON DELETE CASCADE,
    tenant_id uuid NOT NULL REFERENCES tenants (id),
    app_id uuid NOT NULL REFERENCES apps (id),
    resource_kind text NOT NULL,
    resource_id uuid NOT NULL,
    operation text NOT NULL,
    origin text,
    ticket_hash bytea NOT NULL UNIQUE,
    expires_at timestamptz NOT NULL,
    consumed_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX live_tickets_grant ON live_tickets (grant_id);
