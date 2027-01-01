-- Durable append-only usage ledger, rebuildable rollups, and user attribution.
-- The ledger supersedes usage_events; quota reservations remain separate.

DROP TABLE IF EXISTS usage_events;

CREATE TABLE usage_records (
    id bigserial PRIMARY KEY,
    idempotency_key text NOT NULL CHECK (char_length(idempotency_key) BETWEEN 1 AND 512),
    entry_kind text NOT NULL DEFAULT 'usage' CHECK (entry_kind IN ('usage', 'correction')),
    corrects_id bigint,
    correction_reason text,
    occurred_at timestamptz NOT NULL DEFAULT now(),
    recorded_at timestamptz NOT NULL DEFAULT now(),
    tenant_id uuid NOT NULL,
    app_id uuid,
    app_user_id uuid,
    oauth_client_id uuid,
    resource_kind text NOT NULL CHECK (
        resource_kind IN ('recording', 'session', 'conversation', 'speech_request',
                          'speaker', 'job', 'system')
    ),
    resource_id uuid,
    recording_id uuid,
    session_id uuid,
    conversation_id uuid,
    job_id uuid,
    stage text,
    attempt integer NOT NULL DEFAULT 0 CHECK (attempt >= 0),
    operation text NOT NULL CHECK (char_length(operation) BETWEEN 1 AND 128),
    dimension text NOT NULL CHECK (char_length(dimension) BETWEEN 1 AND 64),
    amount double precision NOT NULL CHECK (amount = amount),
    quality text NOT NULL CHECK (quality IN ('measured', 'estimated')),
    billable boolean NOT NULL,
    overhead_cause text CHECK (
        overhead_cause IS NULL OR overhead_cause IN (
            'failed_attempt', 'shadow_model', 'reembedding', 'evaluation', 'email',
            'shared_service'
        )
    ),
    machine text,
    model text,
    model_version text,
    trace_id text,
    error_type text,
    CHECK (
        (entry_kind = 'usage' AND amount >= 0)
        OR (entry_kind = 'correction')
    ),
    CHECK (
        (billable AND overhead_cause IS NULL)
        OR ((NOT billable) AND overhead_cause IS NOT NULL)
    ),
    UNIQUE (tenant_id, idempotency_key, dimension)
);

CREATE INDEX usage_records_tenant_time
    ON usage_records (tenant_id, occurred_at DESC);
CREATE INDEX usage_records_app_time
    ON usage_records (app_id, occurred_at DESC);
CREATE INDEX usage_records_user_time
    ON usage_records (app_user_id, occurred_at DESC);
CREATE INDEX usage_records_recording_time
    ON usage_records (recording_id, occurred_at DESC);
CREATE INDEX usage_records_occurred
    ON usage_records (occurred_at);

CREATE TABLE usage_rollups (
    granularity text NOT NULL CHECK (granularity IN ('hour', 'day')),
    bucket_start timestamptz NOT NULL,
    tenant_id uuid NOT NULL,
    app_id uuid,
    app_user_id uuid,
    recording_id uuid,
    operation text NOT NULL,
    dimension text NOT NULL,
    quality text NOT NULL,
    billable boolean NOT NULL,
    overhead_cause text,
    amount double precision NOT NULL,
    record_count bigint NOT NULL CHECK (record_count >= 0),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (
        (billable AND overhead_cause IS NULL)
        OR ((NOT billable) AND overhead_cause IS NOT NULL)
    ),
    UNIQUE NULLS NOT DISTINCT (
        granularity, bucket_start, tenant_id, app_id, app_user_id, recording_id,
        operation, dimension, quality, billable, overhead_cause
    )
);

CREATE INDEX usage_rollups_bucket
    ON usage_rollups (granularity, bucket_start);
CREATE INDEX usage_rollups_tenant
    ON usage_rollups (tenant_id, granularity, bucket_start);
