CREATE TABLE session_audio_cache (
    session_id uuid NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
    stream_id integer NOT NULL CHECK (stream_id >= 0),
    channel_index integer NOT NULL CHECK (channel_index >= 0),
    start_sample bigint NOT NULL CHECK (start_sample >= 0),
    end_sample bigint NOT NULL CHECK (end_sample > start_sample),
    object_key text NOT NULL,
    size_bytes bigint NOT NULL CHECK (size_bytes >= 0),
    tenant_id uuid NOT NULL REFERENCES tenants (id),
    app_id uuid NOT NULL REFERENCES apps (id),
    user_ref text,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (session_id, stream_id, channel_index, start_sample)
);

CREATE INDEX session_audio_cache_session
    ON session_audio_cache (session_id, tenant_id, app_id);

CREATE INDEX session_audio_cache_track_end
    ON session_audio_cache (session_id, stream_id, channel_index, end_sample);

CREATE FUNCTION session_audio_cache_fill_user_ref() RETURNS trigger AS $$
BEGIN
    IF NEW.user_ref IS NULL THEN
        NEW.user_ref := (SELECT s.user_ref FROM sessions s WHERE s.id = NEW.session_id);
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER session_audio_cache_fill_user_ref_trigger
    BEFORE INSERT ON session_audio_cache
    FOR EACH ROW EXECUTE FUNCTION session_audio_cache_fill_user_ref();

CREATE FUNCTION session_audio_cache_insert_quota() RETURNS trigger AS $$
BEGIN
    PERFORM account_stored_bytes(NEW.tenant_id, NEW.app_id, NEW.user_ref, NEW.size_bytes);
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION session_audio_cache_delete_quota() RETURNS trigger AS $$
BEGIN
    PERFORM release_stored_bytes(OLD.tenant_id, OLD.app_id, OLD.user_ref, OLD.size_bytes);
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION session_audio_cache_update_quota() RETURNS trigger AS $$
BEGIN
    PERFORM release_stored_bytes(OLD.tenant_id, OLD.app_id, OLD.user_ref, OLD.size_bytes);
    PERFORM account_stored_bytes(NEW.tenant_id, NEW.app_id, NEW.user_ref, NEW.size_bytes);
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER session_audio_cache_quota_insert
    AFTER INSERT ON session_audio_cache
    FOR EACH ROW EXECUTE FUNCTION session_audio_cache_insert_quota();

CREATE TRIGGER session_audio_cache_quota_delete
    AFTER DELETE ON session_audio_cache
    FOR EACH ROW EXECUTE FUNCTION session_audio_cache_delete_quota();

CREATE TRIGGER session_audio_cache_quota_update
    AFTER UPDATE OF size_bytes ON session_audio_cache
    FOR EACH ROW EXECUTE FUNCTION session_audio_cache_update_quota();
