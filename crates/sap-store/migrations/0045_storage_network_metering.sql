-- Storage, object-request, network, temporary-disk, and shared-overhead metering.

ALTER TABLE usage_records
    ADD COLUMN destination text,
    ADD COLUMN network_class text CHECK (
        network_class IS NULL OR network_class IN ('internet', 'same_region', 'other_region')
    ),
    ADD COLUMN request_type text CHECK (
        request_type IS NULL OR request_type IN ('write', 'read', 'list')
    ),
    ADD COLUMN direction text CHECK (
        direction IS NULL OR direction IN ('in', 'out')
    );

CREATE INDEX usage_records_destination
    ON usage_records (tenant_id, destination, occurred_at DESC)
    WHERE destination IS NOT NULL;

ALTER TABLE usage_rollups
    ADD COLUMN destination text,
    ADD COLUMN network_class text,
    ADD COLUMN request_type text,
    ADD COLUMN direction text;

DO $$
DECLARE
    constraint_name text;
BEGIN
    SELECT c.conname INTO constraint_name
    FROM pg_constraint c
    WHERE c.conrelid = 'usage_rollups'::regclass
      AND c.contype = 'u'
      AND pg_get_constraintdef(c.oid) LIKE '%granularity%'
    LIMIT 1;
    IF constraint_name IS NOT NULL THEN
        EXECUTE format('ALTER TABLE usage_rollups DROP CONSTRAINT %I', constraint_name);
    END IF;
END;
$$;

ALTER TABLE usage_rollups
    ADD CONSTRAINT usage_rollups_unique_key UNIQUE NULLS NOT DISTINCT (
        granularity, bucket_start, tenant_id, app_id, app_user_id, recording_id,
        operation, dimension, quality, billable, overhead_cause,
        destination, network_class, request_type, direction
    );

CREATE TABLE storage_objects (
    id uuid PRIMARY KEY,
    object_id uuid,
    tenant_id uuid NOT NULL,
    app_id uuid NOT NULL,
    user_ref text,
    session_id uuid,
    recording_id uuid,
    destination text NOT NULL CHECK (char_length(destination) BETWEEN 1 AND 200),
    object_key text NOT NULL CHECK (char_length(object_key) BETWEEN 1 AND 1024),
    kind text NOT NULL CHECK (kind IN ('audio', 'session_chunk')),
    size_bytes bigint NOT NULL DEFAULT 0 CHECK (size_bytes >= 0),
    status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'deleted')),
    created_at timestamptz NOT NULL DEFAULT now(),
    last_seen_at timestamptz NOT NULL DEFAULT now(),
    last_metered_at timestamptz NOT NULL DEFAULT now(),
    deleted_at timestamptz,
    deletion_source text CHECK (
        deletion_source IS NULL OR deletion_source IN (
            'internal', 'external_lifecycle', 'tenant_deletion', 'retention', 'multipart_aborted'
        )
    ),
    lifecycle_expected_at timestamptz,
    CHECK (
        (status = 'active' AND deleted_at IS NULL)
        OR (status = 'deleted' AND deleted_at IS NOT NULL AND deletion_source IS NOT NULL)
    ),
    UNIQUE (destination, object_key, kind)
);

CREATE INDEX storage_objects_active
    ON storage_objects (destination, last_seen_at)
    WHERE status = 'active';
CREATE INDEX storage_objects_tenant
    ON storage_objects (tenant_id, created_at);
CREATE INDEX storage_objects_unsettled
    ON storage_objects (last_metered_at)
    WHERE status = 'active' OR (status = 'deleted' AND last_metered_at < deleted_at);

-- Backfill existing audio objects and staged session chunks so byte-hours start
-- from their original creation timestamp.
INSERT INTO storage_objects
    (id, object_id, tenant_id, app_id, user_ref, session_id, recording_id,
     destination, object_key, kind, size_bytes, created_at, last_seen_at, last_metered_at)
SELECT a.id, a.id, a.tenant_id, a.app_id, a.user_ref, a.session_id, r.id,
       a.destination, a.object_key, 'audio', a.size_bytes,
       a.created_at, a.created_at, a.created_at
FROM audio_objects a
LEFT JOIN recordings r ON r.session_id = a.session_id
ON CONFLICT (destination, object_key, kind) DO NOTHING;

INSERT INTO storage_objects
    (id, object_id, tenant_id, app_id, user_ref, session_id, recording_id,
     destination, object_key, kind, size_bytes, created_at, last_seen_at, last_metered_at)
SELECT gen_random_uuid(), NULL, c.tenant_id, c.app_id, c.user_ref, c.session_id, r.id,
       s.destination, c.object_key, 'session_chunk', c.size_bytes,
       c.received_at, c.received_at, c.received_at
FROM session_chunks c
JOIN sessions s ON s.id = c.session_id
LEFT JOIN recordings r ON r.session_id = c.session_id
ON CONFLICT (destination, object_key, kind) DO NOTHING;

CREATE FUNCTION storage_object_track_audio_insert() RETURNS trigger AS $$
BEGIN
    INSERT INTO storage_objects
        (id, object_id, tenant_id, app_id, user_ref, session_id, recording_id,
         destination, object_key, kind, size_bytes, created_at, last_seen_at, last_metered_at)
    VALUES
        (NEW.id, NEW.id, NEW.tenant_id, NEW.app_id, NEW.user_ref, NEW.session_id,
         (SELECT id FROM recordings WHERE session_id = NEW.session_id LIMIT 1),
         NEW.destination, NEW.object_key, 'audio', NEW.size_bytes,
         NEW.created_at, NEW.created_at, NEW.created_at)
    ON CONFLICT (destination, object_key, kind) DO UPDATE SET
        object_id = EXCLUDED.object_id,
        tenant_id = EXCLUDED.tenant_id,
        app_id = EXCLUDED.app_id,
        user_ref = COALESCE(EXCLUDED.user_ref, storage_objects.user_ref),
        session_id = COALESCE(EXCLUDED.session_id, storage_objects.session_id),
        recording_id = COALESCE(EXCLUDED.recording_id, storage_objects.recording_id),
        size_bytes = EXCLUDED.size_bytes,
        status = 'active',
        deleted_at = NULL,
        deletion_source = NULL,
        created_at = CASE WHEN storage_objects.status = 'deleted'
            THEN EXCLUDED.created_at
            ELSE LEAST(storage_objects.created_at, EXCLUDED.created_at) END,
        last_seen_at = GREATEST(storage_objects.last_seen_at, EXCLUDED.last_seen_at),
        last_metered_at = CASE WHEN storage_objects.status = 'deleted'
            THEN EXCLUDED.last_metered_at
            ELSE storage_objects.last_metered_at END;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION storage_object_track_audio_update() RETURNS trigger AS $$
BEGIN
    INSERT INTO storage_objects
        (id, object_id, tenant_id, app_id, user_ref, session_id, recording_id,
         destination, object_key, kind, size_bytes, created_at, last_seen_at, last_metered_at)
    VALUES
        (NEW.id, NEW.id, NEW.tenant_id, NEW.app_id, NEW.user_ref, NEW.session_id,
         (SELECT id FROM recordings WHERE session_id = NEW.session_id LIMIT 1),
         NEW.destination, NEW.object_key, 'audio', NEW.size_bytes,
         NEW.created_at, now(), now())
    ON CONFLICT (destination, object_key, kind) DO UPDATE SET
        size_bytes = EXCLUDED.size_bytes,
        user_ref = COALESCE(EXCLUDED.user_ref, storage_objects.user_ref),
        session_id = COALESCE(EXCLUDED.session_id, storage_objects.session_id),
        recording_id = COALESCE(EXCLUDED.recording_id, storage_objects.recording_id),
        last_seen_at = now();
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION storage_object_mark_audio_deleted() RETURNS trigger AS $$
BEGIN
    UPDATE storage_objects
    SET status = 'deleted',
        deleted_at = now(),
        deletion_source = 'internal'
    WHERE destination = OLD.destination
      AND object_key = OLD.object_key
      AND kind = 'audio'
      AND status = 'active';
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER audio_objects_storage_insert
    AFTER INSERT ON audio_objects
    FOR EACH ROW EXECUTE FUNCTION storage_object_track_audio_insert();

CREATE TRIGGER audio_objects_storage_update
    AFTER UPDATE OF size_bytes ON audio_objects
    FOR EACH ROW EXECUTE FUNCTION storage_object_track_audio_update();

CREATE TRIGGER audio_objects_storage_delete
    AFTER DELETE ON audio_objects
    FOR EACH ROW EXECUTE FUNCTION storage_object_mark_audio_deleted();

CREATE FUNCTION storage_object_track_chunk_insert() RETURNS trigger AS $$
DECLARE
    chunk_destination text;
    chunk_recording_id uuid;
BEGIN
    SELECT destination INTO chunk_destination FROM sessions WHERE id = NEW.session_id;
    IF chunk_destination IS NULL THEN
        RETURN NEW;
    END IF;
    SELECT id INTO chunk_recording_id FROM recordings WHERE session_id = NEW.session_id LIMIT 1;
    INSERT INTO storage_objects
        (id, object_id, tenant_id, app_id, user_ref, session_id, recording_id,
         destination, object_key, kind, size_bytes, created_at, last_seen_at, last_metered_at)
    VALUES
        (gen_random_uuid(), NULL, NEW.tenant_id, NEW.app_id, NEW.user_ref, NEW.session_id,
         chunk_recording_id, chunk_destination, NEW.object_key, 'session_chunk',
         NEW.size_bytes, NEW.received_at, NEW.received_at, NEW.received_at)
    ON CONFLICT (destination, object_key, kind) DO UPDATE SET
        tenant_id = EXCLUDED.tenant_id,
        app_id = EXCLUDED.app_id,
        user_ref = COALESCE(EXCLUDED.user_ref, storage_objects.user_ref),
        session_id = EXCLUDED.session_id,
        recording_id = COALESCE(EXCLUDED.recording_id, storage_objects.recording_id),
        size_bytes = EXCLUDED.size_bytes,
        status = 'active',
        deleted_at = NULL,
        deletion_source = NULL,
        created_at = CASE WHEN storage_objects.status = 'deleted'
            THEN EXCLUDED.created_at
            ELSE LEAST(storage_objects.created_at, EXCLUDED.created_at) END,
        last_seen_at = GREATEST(storage_objects.last_seen_at, EXCLUDED.last_seen_at),
        last_metered_at = CASE WHEN storage_objects.status = 'deleted'
            THEN EXCLUDED.last_metered_at
            ELSE storage_objects.last_metered_at END;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION storage_object_mark_chunk_deleted() RETURNS trigger AS $$
BEGIN
    UPDATE storage_objects
    SET status = 'deleted',
        deleted_at = now(),
        deletion_source = 'internal'
    WHERE session_id = OLD.session_id
      AND object_key = OLD.object_key
      AND kind = 'session_chunk'
      AND status = 'active';
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER session_chunks_storage_insert
    AFTER INSERT ON session_chunks
    FOR EACH ROW EXECUTE FUNCTION storage_object_track_chunk_insert();

CREATE TRIGGER session_chunks_storage_delete
    AFTER DELETE ON session_chunks
    FOR EACH ROW EXECUTE FUNCTION storage_object_mark_chunk_deleted();

CREATE TABLE storage_multipart_uploads (
    id uuid PRIMARY KEY,
    tenant_id uuid NOT NULL,
    app_id uuid NOT NULL,
    user_ref text,
    session_id uuid,
    recording_id uuid,
    destination text NOT NULL,
    object_key text NOT NULL,
    upload_id text NOT NULL,
    size_bytes bigint NOT NULL DEFAULT 0 CHECK (size_bytes >= 0),
    status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'completed', 'aborted')),
    started_at timestamptz NOT NULL DEFAULT now(),
    last_activity_at timestamptz NOT NULL DEFAULT now(),
    completed_at timestamptz,
    aborted_at timestamptz,
    last_metered_at timestamptz NOT NULL DEFAULT now(),
    CHECK (
        (status = 'active' AND completed_at IS NULL AND aborted_at IS NULL)
        OR (status = 'completed' AND completed_at IS NOT NULL)
        OR (status = 'aborted' AND aborted_at IS NOT NULL)
    ),
    UNIQUE (destination, object_key, upload_id)
);

CREATE INDEX storage_multipart_active
    ON storage_multipart_uploads (last_activity_at)
    WHERE status = 'active';
CREATE INDEX storage_multipart_unsettled
    ON storage_multipart_uploads (last_metered_at)
    WHERE status = 'active' OR last_metered_at < COALESCE(aborted_at, completed_at);

CREATE TABLE shared_storage_metering (
    kind text PRIMARY KEY CHECK (kind IN ('model_cache', 'database')),
    bytes bigint NOT NULL CHECK (bytes >= 0),
    last_metered_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
