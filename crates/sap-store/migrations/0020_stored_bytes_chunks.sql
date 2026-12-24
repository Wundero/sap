-- Include staged session chunks in stored_bytes and enforce user-scoped policies.
ALTER TABLE session_chunks ADD COLUMN user_ref text;
ALTER TABLE audio_objects ADD COLUMN user_ref text;

UPDATE session_chunks c
SET user_ref = s.user_ref
FROM sessions s
WHERE c.session_id = s.id AND s.user_ref IS NOT NULL;

UPDATE audio_objects a
SET user_ref = s.user_ref
FROM sessions s
WHERE a.session_id = s.id AND s.user_ref IS NOT NULL;

CREATE FUNCTION session_chunks_fill_user_ref() RETURNS trigger AS $$
BEGIN
    IF NEW.user_ref IS NULL THEN
        NEW.user_ref := (SELECT s.user_ref FROM sessions s WHERE s.id = NEW.session_id);
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION audio_objects_fill_user_ref() RETURNS trigger AS $$
BEGIN
    IF NEW.user_ref IS NULL AND NEW.session_id IS NOT NULL THEN
        NEW.user_ref := (SELECT s.user_ref FROM sessions s WHERE s.id = NEW.session_id);
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER session_chunks_fill_user_ref_trigger
    BEFORE INSERT ON session_chunks
    FOR EACH ROW EXECUTE FUNCTION session_chunks_fill_user_ref();

CREATE TRIGGER audio_objects_fill_user_ref_trigger
    BEFORE INSERT ON audio_objects
    FOR EACH ROW EXECUTE FUNCTION audio_objects_fill_user_ref();

CREATE FUNCTION account_stored_bytes(
    target_tenant uuid,
    target_app uuid,
    target_user_ref text,
    amount bigint
) RETURNS void AS $$
DECLARE
    policy record;
    used_now bigint;
    reserved_now bigint;
BEGIN
    FOR policy IN
        SELECT scope_kind, scope_id, limit_value
        FROM quota_policies
        WHERE tenant_id = target_tenant
          AND dimension = 'stored_bytes'
          AND limit_value >= 0
          AND ((scope_kind = 'tenant' AND scope_id = target_tenant::text)
            OR (scope_kind = 'app' AND scope_id = target_app::text)
            OR (scope_kind = 'user' AND target_user_ref IS NOT NULL
                AND scope_id = target_app::text || ':' || target_user_ref))
        ORDER BY scope_kind
    LOOP
        INSERT INTO quota_usage
            (tenant_id, scope_kind, scope_id, dimension, window_start)
        VALUES
            (target_tenant, policy.scope_kind, policy.scope_id, 'stored_bytes', to_timestamp(0))
        ON CONFLICT DO NOTHING;
        SELECT used, reserved INTO used_now, reserved_now
        FROM quota_usage
        WHERE tenant_id = target_tenant
          AND scope_kind = policy.scope_kind
          AND scope_id = policy.scope_id
          AND dimension = 'stored_bytes'
          AND window_start = to_timestamp(0)
        FOR UPDATE;
        IF used_now + reserved_now + amount > policy.limit_value THEN
            RAISE EXCEPTION 'quota_exceeded:stored_bytes' USING ERRCODE = 'P0001';
        END IF;
        UPDATE quota_usage
        SET used = used + amount
        WHERE tenant_id = target_tenant
          AND scope_kind = policy.scope_kind
          AND scope_id = policy.scope_id
          AND dimension = 'stored_bytes'
          AND window_start = to_timestamp(0);
    END LOOP;
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION account_user_stored_bytes(
    target_tenant uuid,
    target_app uuid,
    target_user_ref text,
    amount bigint
) RETURNS void AS $$
DECLARE
    policy record;
    used_now bigint;
    reserved_now bigint;
BEGIN
    FOR policy IN
        SELECT scope_kind, scope_id, limit_value
        FROM quota_policies
        WHERE tenant_id = target_tenant
          AND scope_kind = 'user'
          AND scope_id = target_app::text || ':' || target_user_ref
          AND dimension = 'stored_bytes'
          AND limit_value >= 0
    LOOP
        INSERT INTO quota_usage
            (tenant_id, scope_kind, scope_id, dimension, window_start)
        VALUES
            (target_tenant, policy.scope_kind, policy.scope_id, 'stored_bytes', to_timestamp(0))
        ON CONFLICT DO NOTHING;
        SELECT used, reserved INTO used_now, reserved_now
        FROM quota_usage
        WHERE tenant_id = target_tenant
          AND scope_kind = policy.scope_kind
          AND scope_id = policy.scope_id
          AND dimension = 'stored_bytes'
          AND window_start = to_timestamp(0)
        FOR UPDATE;
        IF used_now + reserved_now + amount > policy.limit_value THEN
            RAISE EXCEPTION 'quota_exceeded:stored_bytes' USING ERRCODE = 'P0001';
        END IF;
        UPDATE quota_usage
        SET used = used + amount
        WHERE tenant_id = target_tenant
          AND scope_kind = policy.scope_kind
          AND scope_id = policy.scope_id
          AND dimension = 'stored_bytes'
          AND window_start = to_timestamp(0);
    END LOOP;
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION release_stored_bytes(
    target_tenant uuid,
    target_app uuid,
    target_user_ref text,
    amount bigint
) RETURNS void AS $$
BEGIN
    UPDATE quota_usage
    SET used = GREATEST(used - amount, 0)
    WHERE tenant_id = target_tenant
      AND dimension = 'stored_bytes'
      AND window_start = to_timestamp(0)
      AND ((scope_kind = 'tenant' AND scope_id = target_tenant::text)
        OR (scope_kind = 'app' AND scope_id = target_app::text)
        OR (scope_kind = 'user' AND target_user_ref IS NOT NULL
            AND scope_id = target_app::text || ':' || target_user_ref));
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION audio_objects_insert_quota() RETURNS trigger AS $$
BEGIN
    PERFORM account_stored_bytes(NEW.tenant_id, NEW.app_id, NEW.user_ref, NEW.size_bytes);
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION audio_objects_delete_quota() RETURNS trigger AS $$
BEGIN
    PERFORM release_stored_bytes(OLD.tenant_id, OLD.app_id, OLD.user_ref, OLD.size_bytes);
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION audio_objects_update_quota() RETURNS trigger AS $$
BEGIN
    PERFORM release_stored_bytes(OLD.tenant_id, OLD.app_id, OLD.user_ref, OLD.size_bytes);
    PERFORM account_stored_bytes(NEW.tenant_id, NEW.app_id, NEW.user_ref, NEW.size_bytes);
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION session_chunks_insert_quota() RETURNS trigger AS $$
BEGIN
    PERFORM account_stored_bytes(NEW.tenant_id, NEW.app_id, NEW.user_ref, NEW.size_bytes);
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION session_chunks_delete_quota() RETURNS trigger AS $$
BEGIN
    PERFORM release_stored_bytes(OLD.tenant_id, OLD.app_id, OLD.user_ref, OLD.size_bytes);
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION session_chunks_update_quota() RETURNS trigger AS $$
BEGIN
    PERFORM release_stored_bytes(OLD.tenant_id, OLD.app_id, OLD.user_ref, OLD.size_bytes);
    PERFORM account_stored_bytes(NEW.tenant_id, NEW.app_id, NEW.user_ref, NEW.size_bytes);
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER session_chunks_quota_insert
    AFTER INSERT ON session_chunks
    FOR EACH ROW EXECUTE FUNCTION session_chunks_insert_quota();

CREATE TRIGGER session_chunks_quota_delete
    AFTER DELETE ON session_chunks
    FOR EACH ROW EXECUTE FUNCTION session_chunks_delete_quota();

CREATE TRIGGER session_chunks_quota_update
    AFTER UPDATE OF size_bytes ON session_chunks
    FOR EACH ROW EXECUTE FUNCTION session_chunks_update_quota();

DROP FUNCTION enforce_stored_bytes_quota(uuid, uuid, bigint);
DROP FUNCTION release_stored_bytes_quota(uuid, uuid, bigint);
