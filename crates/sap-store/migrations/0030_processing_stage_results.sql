-- Durable intermediate results for resumable transcription stages.
CREATE TABLE processing_stage_results (
    job_id uuid NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    stage text NOT NULL CHECK (char_length(stage) BETWEEN 1 AND 64),
    stage_index bigint NOT NULL DEFAULT 0 CHECK (stage_index >= 0),
    audio_id uuid NOT NULL REFERENCES audio_objects (id) ON DELETE CASCADE,
    audio jsonb NOT NULL,
    policy jsonb NOT NULL,
    models jsonb NOT NULL,
    result jsonb NOT NULL,
    fencing_token bigint NOT NULL,
    tenant_id uuid NOT NULL REFERENCES tenants (id),
    app_id uuid NOT NULL REFERENCES apps (id),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (job_id, stage, stage_index)
);

CREATE INDEX processing_stage_results_job
    ON processing_stage_results (job_id);
