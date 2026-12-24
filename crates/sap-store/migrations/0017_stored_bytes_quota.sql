CREATE FUNCTION enforce_stored_bytes_quota() RETURNS trigger AS $$
DECLARE
    policy record;
    used_now bigint;
    reserved_now bigint;
BEGIN
    FOR policy IN
        SELECT scope_kind, scope_id, limit_value
        FROM quota_policies
        WHERE tenant_id = NEW.tenant_id
          AND dimension = 'stored_bytes'
          AND limit_value >= 0
          AND ((scope_kind = 'tenant' AND scope_id = NEW.tenant_id::text)
            OR (scope_kind = 'app' AND scope_id = NEW.app_id::text))
        ORDER BY scope_kind
    LOOP
        INSERT INTO quota_usage
            (tenant_id, scope_kind, scope_id, dimension, window_start)
        VALUES
            (NEW.tenant_id, policy.scope_kind, policy.scope_id, 'stored_bytes', to_timestamp(0))
        ON CONFLICT DO NOTHING;
        SELECT used, reserved INTO used_now, reserved_now
        FROM quota_usage
        WHERE tenant_id = NEW.tenant_id
          AND scope_kind = policy.scope_kind
          AND scope_id = policy.scope_id
          AND dimension = 'stored_bytes'
          AND window_start = to_timestamp(0)
        FOR UPDATE;
        IF used_now + reserved_now + NEW.size_bytes > policy.limit_value THEN
            RAISE EXCEPTION 'quota_exceeded:stored_bytes' USING ERRCODE = 'P0001';
        END IF;
        UPDATE quota_usage
        SET used = used + NEW.size_bytes
        WHERE tenant_id = NEW.tenant_id
          AND scope_kind = policy.scope_kind
          AND scope_id = policy.scope_id
          AND dimension = 'stored_bytes'
          AND window_start = to_timestamp(0);
    END LOOP;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION release_stored_bytes_quota(tenant uuid, app uuid, amount bigint) RETURNS void AS $$
BEGIN
    UPDATE quota_usage
    SET used = GREATEST(used - amount, 0)
    WHERE tenant_id = tenant
      AND dimension = 'stored_bytes'
      AND window_start = to_timestamp(0)
      AND ((scope_kind = 'tenant' AND scope_id = tenant::text)
        OR (scope_kind = 'app' AND scope_id = app::text));
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION audio_objects_insert_quota() RETURNS trigger AS $$
BEGIN
    PERFORM enforce_stored_bytes_quota();
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION audio_objects_delete_quota() RETURNS trigger AS $$
BEGIN
    PERFORM release_stored_bytes_quota(OLD.tenant_id, OLD.app_id, OLD.size_bytes);
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION audio_objects_update_quota() RETURNS trigger AS $$
BEGIN
    PERFORM release_stored_bytes_quota(OLD.tenant_id, OLD.app_id, OLD.size_bytes);
    PERFORM enforce_stored_bytes_quota();
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER audio_objects_quota_insert
    AFTER INSERT ON audio_objects
    FOR EACH ROW EXECUTE FUNCTION audio_objects_insert_quota();

CREATE TRIGGER audio_objects_quota_delete
    AFTER DELETE ON audio_objects
    FOR EACH ROW EXECUTE FUNCTION audio_objects_delete_quota();

CREATE TRIGGER audio_objects_quota_update
    AFTER UPDATE OF size_bytes ON audio_objects
    FOR EACH ROW EXECUTE FUNCTION audio_objects_update_quota();
