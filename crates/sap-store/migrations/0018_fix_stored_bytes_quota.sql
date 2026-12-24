DROP FUNCTION enforce_stored_bytes_quota();

CREATE FUNCTION enforce_stored_bytes_quota(target_tenant uuid, target_app uuid, amount bigint)
RETURNS void AS $$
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
            OR (scope_kind = 'app' AND scope_id = target_app::text))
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

CREATE OR REPLACE FUNCTION audio_objects_insert_quota() RETURNS trigger AS $$
BEGIN
    PERFORM enforce_stored_bytes_quota(NEW.tenant_id, NEW.app_id, NEW.size_bytes);
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION audio_objects_update_quota() RETURNS trigger AS $$
BEGIN
    PERFORM release_stored_bytes_quota(OLD.tenant_id, OLD.app_id, OLD.size_bytes);
    PERFORM enforce_stored_bytes_quota(NEW.tenant_id, NEW.app_id, NEW.size_bytes);
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;
