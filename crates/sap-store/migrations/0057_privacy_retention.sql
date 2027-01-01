-- App-scoped GDPR privacy jobs, short-lived export audio links, user
-- attribution for speech/speaker data, and tenant retention overrides.

ALTER TABLE tts_requests ADD COLUMN user_ref text;
ALTER TABLE speakers ADD COLUMN user_ref text;

CREATE INDEX tts_requests_user_ref
    ON tts_requests (tenant_id, app_id, user_ref)
    WHERE user_ref IS NOT NULL;
CREATE INDEX speakers_user_ref
    ON speakers (tenant_id, app_id, user_ref)
    WHERE user_ref IS NOT NULL;

ALTER TABLE tenant_setting_overrides
    ADD COLUMN retention jsonb NOT NULL DEFAULT '{}'::jsonb
    CHECK (jsonb_typeof(retention) = 'object');

DO $$
DECLARE
    constraint_name text;
BEGIN
    SELECT c.conname INTO constraint_name
    FROM pg_constraint c
    WHERE c.conrelid = 'storage_objects'::regclass
      AND c.contype = 'c'
      AND c.conname = 'storage_objects_deletion_source_check'
    LIMIT 1;
    IF constraint_name IS NOT NULL THEN
        EXECUTE format('ALTER TABLE storage_objects DROP CONSTRAINT %I', constraint_name);
    END IF;
END;
$$;

ALTER TABLE storage_objects
    ADD CONSTRAINT storage_objects_deletion_source_check CHECK (
        deletion_source IS NULL OR deletion_source IN (
            'internal', 'external_lifecycle', 'tenant_deletion',
            'privacy_deletion', 'retention', 'multipart_aborted'
        )
    );

CREATE TABLE privacy_jobs (
    id uuid PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id),
    app_id uuid NOT NULL REFERENCES apps (id) ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('export', 'deletion')),
    user_ref text CHECK (user_ref IS NULL OR char_length(user_ref) BETWEEN 1 AND 512),
    target_user_id uuid NOT NULL,
    status text NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'running', 'completed', 'failed')),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    lease_owner text,
    lease_expires_at timestamptz,
    result jsonb,
    error text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    completed_at timestamptz
);

CREATE INDEX privacy_jobs_app
    ON privacy_jobs (tenant_id, app_id, created_at DESC);
CREATE INDEX privacy_jobs_claim
    ON privacy_jobs (status, updated_at)
    WHERE status IN ('pending', 'running');
CREATE INDEX privacy_jobs_active_deletion
    ON privacy_jobs (tenant_id, app_id, user_ref)
    WHERE kind = 'deletion' AND status IN ('pending', 'running');

CREATE TABLE privacy_audio_links (
    token_hash bytea PRIMARY KEY,
    tenant_id uuid NOT NULL,
    app_id uuid NOT NULL,
    job_id uuid NOT NULL REFERENCES privacy_jobs (id) ON DELETE CASCADE,
    audio_id uuid NOT NULL,
    expires_at timestamptz NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX privacy_audio_links_expiry ON privacy_audio_links (expires_at);
