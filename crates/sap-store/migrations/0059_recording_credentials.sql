-- Browser recording capabilities and WebSocket reconnect tokens.
-- Capability tickets stay in live_tickets; reconnect tokens are a separate family so
-- rotation and reuse detection never change capability semantics.
CREATE TABLE recording_reconnect_tokens (
    id uuid PRIMARY KEY,
    token_hash bytea NOT NULL UNIQUE,
    grant_id uuid REFERENCES resource_grants (id) ON DELETE CASCADE,
    principal_id uuid NOT NULL REFERENCES principals (id) ON DELETE CASCADE,
    tenant_id uuid NOT NULL REFERENCES tenants (id),
    app_id uuid NOT NULL REFERENCES apps (id),
    resource_kind text NOT NULL,
    resource_id uuid NOT NULL,
    session_id uuid NOT NULL,
    operation text NOT NULL,
    user_ref text,
    role text NOT NULL,
    scopes text[] NOT NULL DEFAULT '{}',
    expires_at timestamptz NOT NULL,
    consumed_at timestamptz,
    revoked_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz
);

CREATE INDEX recording_reconnect_tokens_session
    ON recording_reconnect_tokens (session_id);
CREATE INDEX recording_reconnect_tokens_resource
    ON recording_reconnect_tokens (resource_kind, resource_id);
CREATE INDEX recording_reconnect_tokens_principal
    ON recording_reconnect_tokens (principal_id);
CREATE INDEX recording_reconnect_tokens_app
    ON recording_reconnect_tokens (app_id);
CREATE INDEX recording_reconnect_tokens_tenant
    ON recording_reconnect_tokens (tenant_id);

CREATE TABLE ws_handshake_counters (
    key text NOT NULL,
    window_start timestamptz NOT NULL,
    attempts bigint NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    PRIMARY KEY (key, window_start)
);
