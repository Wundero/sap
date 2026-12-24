CREATE TABLE tenants (
    id uuid PRIMARY KEY,
    name text NOT NULL UNIQUE CHECK (char_length(name) BETWEEN 1 AND 200),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE apps (
    id uuid PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id),
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 200),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, name)
);

CREATE TABLE principals (
    id uuid PRIMARY KEY,
    tenant_id uuid REFERENCES tenants (id),
    app_id uuid REFERENCES apps (id),
    kind text NOT NULL CHECK (kind IN ('app', 'user', 'sysadmin', 'service')),
    external_ref text,
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK (
        (kind IN ('sysadmin', 'service') AND tenant_id IS NULL AND app_id IS NULL AND external_ref IS NULL)
        OR
        (kind = 'app' AND tenant_id IS NOT NULL AND app_id IS NOT NULL AND external_ref IS NULL)
        OR
        (kind = 'user' AND tenant_id IS NOT NULL AND app_id IS NOT NULL AND external_ref IS NOT NULL)
    )
);

CREATE UNIQUE INDEX principals_one_app_principal
    ON principals (app_id)
    WHERE kind = 'app';

CREATE UNIQUE INDEX principals_user_ref
    ON principals (app_id, external_ref)
    WHERE kind = 'user';

CREATE TABLE api_keys (
    id uuid PRIMARY KEY,
    principal_id uuid NOT NULL REFERENCES principals (id),
    secret_hash bytea NOT NULL UNIQUE,
    role text NOT NULL CHECK (role IN ('sysadmin', 'member', 'viewer', 'worker')),
    scopes text[] NOT NULL DEFAULT '{}',
    expires_at timestamptz,
    revoked_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz
);

CREATE INDEX api_keys_principal ON api_keys (principal_id);

CREATE TABLE oidc_identities (
    id uuid PRIMARY KEY,
    issuer text NOT NULL,
    subject text NOT NULL,
    principal_id uuid NOT NULL REFERENCES principals (id),
    role text NOT NULL CHECK (role IN ('sysadmin', 'member', 'viewer', 'worker')),
    scopes text[] NOT NULL DEFAULT '{}',
    disabled_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (issuer, subject)
);

CREATE TABLE app_destinations (
    app_id uuid NOT NULL REFERENCES apps (id) ON DELETE CASCADE,
    destination_name text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (app_id, destination_name)
);

CREATE TABLE admin_audit (
    id bigserial PRIMARY KEY,
    actor_principal_id uuid REFERENCES principals (id),
    action text NOT NULL,
    target_type text NOT NULL,
    target_id text NOT NULL,
    details jsonb NOT NULL DEFAULT '{}'::jsonb,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX admin_audit_created ON admin_audit (created_at DESC);

ALTER TABLE audio_objects
    ADD COLUMN tenant_id uuid NOT NULL REFERENCES tenants (id),
    ADD COLUMN app_id uuid NOT NULL REFERENCES apps (id);

ALTER TABLE jobs
    ADD COLUMN tenant_id uuid NOT NULL REFERENCES tenants (id),
    ADD COLUMN app_id uuid NOT NULL REFERENCES apps (id);

ALTER TABLE work_items
    ADD COLUMN tenant_id uuid NOT NULL REFERENCES tenants (id),
    ADD COLUMN app_id uuid NOT NULL REFERENCES apps (id);

ALTER TABLE sessions
    ADD COLUMN tenant_id uuid NOT NULL REFERENCES tenants (id),
    ADD COLUMN app_id uuid NOT NULL REFERENCES apps (id);

ALTER TABLE session_chunks
    ADD COLUMN tenant_id uuid NOT NULL REFERENCES tenants (id),
    ADD COLUMN app_id uuid NOT NULL REFERENCES apps (id);

ALTER TABLE session_drafts
    ADD COLUMN tenant_id uuid NOT NULL REFERENCES tenants (id),
    ADD COLUMN app_id uuid NOT NULL REFERENCES apps (id);

ALTER TABLE speakers
    ADD COLUMN tenant_id uuid NOT NULL REFERENCES tenants (id),
    ADD COLUMN app_id uuid NOT NULL REFERENCES apps (id);

ALTER TABLE speakers DROP CONSTRAINT speakers_external_id_key;
CREATE UNIQUE INDEX speakers_app_external_id ON speakers (app_id, external_id);

ALTER TABLE speaker_samples
    ADD COLUMN tenant_id uuid NOT NULL REFERENCES tenants (id),
    ADD COLUMN app_id uuid NOT NULL REFERENCES apps (id);

ALTER TABLE transcripts
    ADD COLUMN tenant_id uuid NOT NULL REFERENCES tenants (id),
    ADD COLUMN app_id uuid NOT NULL REFERENCES apps (id);

ALTER TABLE tts_requests
    ADD COLUMN tenant_id uuid NOT NULL REFERENCES tenants (id),
    ADD COLUMN app_id uuid NOT NULL REFERENCES apps (id);

ALTER TABLE conversations
    ADD COLUMN tenant_id uuid NOT NULL REFERENCES tenants (id),
    ADD COLUMN app_id uuid NOT NULL REFERENCES apps (id);

ALTER TABLE conversation_turns
    ADD COLUMN tenant_id uuid NOT NULL REFERENCES tenants (id),
    ADD COLUMN app_id uuid NOT NULL REFERENCES apps (id);

ALTER TABLE session_jobs
    ADD COLUMN tenant_id uuid NOT NULL REFERENCES tenants (id),
    ADD COLUMN app_id uuid NOT NULL REFERENCES apps (id);

ALTER TABLE recordings
    ADD COLUMN tenant_id uuid NOT NULL REFERENCES tenants (id),
    ADD COLUMN app_id uuid NOT NULL REFERENCES apps (id);

ALTER TABLE recording_events
    ADD COLUMN tenant_id uuid NOT NULL REFERENCES tenants (id),
    ADD COLUMN app_id uuid NOT NULL REFERENCES apps (id);

DROP INDEX recordings_list;
CREATE INDEX recordings_list ON recordings (app_id, created_at DESC, id DESC);
CREATE INDEX tts_requests_app_created ON tts_requests (app_id, created_at DESC);
CREATE INDEX conversations_app_created ON conversations (app_id, created_at DESC);
CREATE INDEX speakers_app_created ON speakers (app_id, created_at);
