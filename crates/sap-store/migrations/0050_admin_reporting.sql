-- Admin reporting rollups and reporting indexes.

ALTER TABLE usage_rollups
    ADD COLUMN resource_kind text,
    ADD COLUMN model text,
    ADD COLUMN machine text;

ALTER TABLE usage_rollups DROP CONSTRAINT usage_rollups_unique_key;
ALTER TABLE usage_rollups
    ADD CONSTRAINT usage_rollups_unique_key UNIQUE NULLS NOT DISTINCT (
        granularity, bucket_start, tenant_id, app_id, app_user_id, recording_id,
        operation, dimension, quality, billable, overhead_cause,
        destination, network_class, request_type, direction,
        resource_kind, model, machine
    );

CREATE INDEX usage_rollups_machine
    ON usage_rollups (machine, granularity, bucket_start)
    WHERE machine IS NOT NULL;
CREATE INDEX usage_rollups_model
    ON usage_rollups (model, granularity, bucket_start)
    WHERE model IS NOT NULL;
CREATE INDEX usage_rollups_resource_kind
    ON usage_rollups (resource_kind, granularity, bucket_start)
    WHERE resource_kind IS NOT NULL;

-- Detail and rollups are both retained independently, but deployments are not
-- migrated in this stack, so rebuild existing rollup rows from detail so the
-- new dimensions and filters are populated consistently.
DELETE FROM usage_rollups;
INSERT INTO usage_rollups
    (granularity, bucket_start, tenant_id, app_id, app_user_id, recording_id,
     operation, dimension, quality, billable, overhead_cause, destination,
     network_class, request_type, direction, resource_kind, model, machine,
     amount, record_count)
SELECT g.granularity,
       CASE WHEN g.granularity = 'hour'
            THEN date_trunc('hour', occurred_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
            ELSE date_trunc('day', occurred_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
       END,
       tenant_id, app_id, app_user_id, recording_id, operation, dimension,
       quality, billable, overhead_cause, destination, network_class,
       request_type, direction, resource_kind, model, machine,
       SUM(amount), COUNT(*)
FROM usage_records
CROSS JOIN (VALUES ('hour'), ('day')) AS g(granularity)
GROUP BY 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18;

ALTER TABLE cost_records
    ADD COLUMN estimated boolean NOT NULL DEFAULT false;

CREATE TABLE cost_rollups (
    granularity text NOT NULL CHECK (granularity IN ('hour', 'day')),
    bucket_start timestamptz NOT NULL,
    tenant_id uuid NOT NULL,
    app_id uuid,
    app_user_id uuid,
    recording_id uuid,
    resource_kind text,
    model text,
    machine text,
    category text NOT NULL,
    billing_class text NOT NULL,
    overhead_cause text,
    operation text NOT NULL,
    dimension text NOT NULL,
    raw_cost_usd numeric NOT NULL,
    markup_usd numeric NOT NULL,
    tenant_price_usd numeric NOT NULL,
    record_count bigint NOT NULL,
    unpriced_count bigint NOT NULL,
    estimated_count bigint NOT NULL,
    provisional_count bigint NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE NULLS NOT DISTINCT (
        granularity, bucket_start, tenant_id, app_id, app_user_id, recording_id,
        resource_kind, model, machine, category, billing_class, overhead_cause,
        operation, dimension
    )
);

CREATE INDEX cost_rollups_bucket ON cost_rollups (granularity, bucket_start);
CREATE INDEX cost_rollups_tenant
    ON cost_rollups (tenant_id, granularity, bucket_start);
CREATE INDEX cost_rollups_machine
    ON cost_rollups (machine, granularity, bucket_start)
    WHERE machine IS NOT NULL;
CREATE INDEX cost_rollups_model
    ON cost_rollups (model, granularity, bucket_start)
    WHERE model IS NOT NULL;
CREATE INDEX cost_rollups_cause
    ON cost_rollups (billing_class, overhead_cause, granularity, bucket_start);

CREATE FUNCTION apply_cost_rollup(row_data cost_records, delta bigint) RETURNS void AS $$
DECLARE
    granularity_name text;
    bucket timestamptz;
BEGIN
    FOREACH granularity_name IN ARRAY ARRAY['hour', 'day'] LOOP
        bucket := CASE WHEN granularity_name = 'hour'
                       THEN row_data.hour_bucket ELSE row_data.day_bucket END;
        INSERT INTO cost_rollups
            (granularity, bucket_start, tenant_id, app_id, app_user_id,
             recording_id, resource_kind, model, machine, category, billing_class,
             overhead_cause, operation, dimension, raw_cost_usd, markup_usd,
             tenant_price_usd, record_count, unpriced_count, estimated_count,
             provisional_count)
        VALUES
            (granularity_name, bucket, row_data.tenant_id, row_data.app_id,
             row_data.app_user_id, row_data.recording_id, row_data.resource_kind,
             row_data.model, row_data.machine, row_data.category,
             row_data.billing_class, row_data.overhead_cause, row_data.operation,
             row_data.dimension, row_data.raw_cost_usd * delta,
             row_data.markup_usd * delta, row_data.tenant_price_usd * delta,
             delta,
             CASE WHEN NOT row_data.priced THEN delta ELSE 0 END,
             CASE WHEN row_data.estimated THEN delta ELSE 0 END,
             CASE WHEN row_data.finality = 'provisional' THEN delta ELSE 0 END)
        ON CONFLICT (granularity, bucket_start, tenant_id, app_id, app_user_id,
                     recording_id, resource_kind, model, machine, category,
                     billing_class, overhead_cause, operation, dimension)
        DO UPDATE SET
            raw_cost_usd = cost_rollups.raw_cost_usd + EXCLUDED.raw_cost_usd,
            markup_usd = cost_rollups.markup_usd + EXCLUDED.markup_usd,
            tenant_price_usd = cost_rollups.tenant_price_usd + EXCLUDED.tenant_price_usd,
            record_count = cost_rollups.record_count + EXCLUDED.record_count,
            unpriced_count = cost_rollups.unpriced_count + EXCLUDED.unpriced_count,
            estimated_count = cost_rollups.estimated_count + EXCLUDED.estimated_count,
            provisional_count = cost_rollups.provisional_count + EXCLUDED.provisional_count,
            updated_at = now();
    END LOOP;
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION cost_records_rollup_insert() RETURNS trigger AS $$
BEGIN
    PERFORM apply_cost_rollup(NEW, 1);
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION cost_records_rollup_update() RETURNS trigger AS $$
BEGIN
    PERFORM apply_cost_rollup(OLD, -1);
    PERFORM apply_cost_rollup(NEW, 1);
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION cost_records_rollup_delete() RETURNS trigger AS $$
BEGIN
    PERFORM apply_cost_rollup(OLD, -1);
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER cost_records_rollup_insert
    AFTER INSERT ON cost_records
    FOR EACH ROW EXECUTE FUNCTION cost_records_rollup_insert();
CREATE TRIGGER cost_records_rollup_update
    AFTER UPDATE ON cost_records
    FOR EACH ROW EXECUTE FUNCTION cost_records_rollup_update();
CREATE TRIGGER cost_records_rollup_delete
    AFTER DELETE ON cost_records
    FOR EACH ROW EXECUTE FUNCTION cost_records_rollup_delete();

DO $$
DECLARE
    rec cost_records;
BEGIN
    FOR rec IN SELECT * FROM cost_records LOOP
        PERFORM apply_cost_rollup(rec, 1);
    END LOOP;
END $$;
