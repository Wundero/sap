-- Phase 23: one row per completed run (job / live session / conversation / tts stream)
-- for billing + per-external_id analytics. Operational observability uses OTel; this
-- table is the raw per-run billing source.
BEGIN;

CREATE TABLE IF NOT EXISTS usage_events (
    id BIGSERIAL PRIMARY KEY,
    external_id VARCHAR(256),
    run_id UUID NOT NULL,
    event_type VARCHAR(32) NOT NULL,
    metadata JSONB,
    model_name VARCHAR(128),
    model_version VARCHAR(64),
    input_tokens BIGINT NOT NULL DEFAULT 0,
    input_cached_tokens BIGINT NOT NULL DEFAULT 0,
    output_tokens BIGINT NOT NULL DEFAULT 0,
    audio_seconds DOUBLE PRECISION NOT NULL DEFAULT 0,
    audio_bytes BIGINT NOT NULL DEFAULT 0,
    total_duration_ms BIGINT NOT NULL DEFAULT 0,
    stage_durations JSONB,
    queue_wait_ms BIGINT NOT NULL DEFAULT 0,
    escalation_count BIGINT NOT NULL DEFAULT 0,
    turn_count BIGINT NOT NULL DEFAULT 0,
    status VARCHAR(32) NOT NULL DEFAULT 'completed',
    error_message TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_usage_events_external_id ON usage_events(external_id);
CREATE INDEX IF NOT EXISTS idx_usage_events_run_id ON usage_events(run_id);
CREATE INDEX IF NOT EXISTS idx_usage_events_created_at ON usage_events(created_at);
CREATE INDEX IF NOT EXISTS idx_usage_events_event_type ON usage_events(event_type);
CREATE INDEX IF NOT EXISTS idx_usage_events_external_created ON usage_events(external_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_usage_events_metadata ON usage_events USING GIN (metadata);

COMMIT;
