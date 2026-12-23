CREATE TABLE transcripts (
    id uuid PRIMARY KEY,
    job_id uuid REFERENCES jobs (id),
    session_id uuid REFERENCES sessions (id),
    audio_id uuid REFERENCES audio_objects (id),
    status text NOT NULL CHECK (status IN ('provisional', 'final', 'superseded')),
    content jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (job_id IS NOT NULL OR session_id IS NOT NULL)
);

CREATE UNIQUE INDEX transcripts_one_final_job
    ON transcripts (job_id)
    WHERE job_id IS NOT NULL AND status = 'final';

CREATE INDEX transcripts_job
    ON transcripts (job_id, created_at DESC);

CREATE INDEX transcripts_session
    ON transcripts (session_id, created_at DESC);
