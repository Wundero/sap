-- Indexes for tenant usage/cost reporting by occurrence/recording time and by
-- the recorded-at watermark used by billing imports for late adjustments.
CREATE INDEX cost_records_tenant_recorded
    ON cost_records (tenant_id, recorded_at, id);
CREATE INDEX usage_records_tenant_recorded
    ON usage_records (tenant_id, recorded_at, id);
CREATE INDEX cost_records_tenant_recording
    ON cost_records (tenant_id, recording_id, recorded_at, id)
    WHERE recording_id IS NOT NULL;
CREATE INDEX usage_records_tenant_recording
    ON usage_records (tenant_id, recording_id, recorded_at, id)
    WHERE recording_id IS NOT NULL;
