-- Admin operations reads: model evaluation gate records and shadow summaries.

CREATE TABLE model_evaluations (
    id uuid PRIMARY KEY,
    model_id text NOT NULL CHECK (model_id <> ''),
    model_version text NOT NULL CHECK (model_version <> ''),
    checksum text NOT NULL CHECK (char_length(checksum) = 64),
    golden_version text NOT NULL CHECK (golden_version <> ''),
    golden_commit text NOT NULL CHECK (golden_commit <> ''),
    split text NOT NULL CHECK (split <> ''),
    candidate_system text NOT NULL CHECK (candidate_system <> ''),
    current_system text NOT NULL CHECK (current_system <> ''),
    passed boolean NOT NULL,
    missing_items integer NOT NULL DEFAULT 0 CHECK (missing_items >= 0),
    failed_metrics integer NOT NULL DEFAULT 0 CHECK (failed_metrics >= 0),
    metrics jsonb NOT NULL DEFAULT '[]'::jsonb,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX model_evaluations_model
    ON model_evaluations (model_id, model_version, created_at DESC, id DESC);

CREATE TABLE model_shadow_results (
    id uuid PRIMARY KEY,
    model_id text NOT NULL CHECK (model_id <> ''),
    model_version text NOT NULL CHECK (model_version <> ''),
    checksum text NOT NULL CHECK (char_length(checksum) = 64),
    session_id uuid,
    job_id uuid,
    outcome text NOT NULL CHECK (outcome IN ('succeeded', 'failed')),
    error_code text,
    latency_ms bigint NOT NULL DEFAULT 0 CHECK (latency_ms >= 0),
    utterances integer CHECK (utterances >= 0),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX model_shadow_results_model
    ON model_shadow_results (model_id, model_version, created_at DESC, id DESC);
CREATE INDEX model_shadow_results_job
    ON model_shadow_results (job_id, created_at DESC)
    WHERE job_id IS NOT NULL;
CREATE INDEX model_shadow_results_session
    ON model_shadow_results (session_id, created_at DESC)
    WHERE session_id IS NOT NULL;
