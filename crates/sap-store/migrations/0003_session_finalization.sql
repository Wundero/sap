ALTER TABLE sessions
    ADD COLUMN media_type text NOT NULL DEFAULT 'audio/webm',
    ADD COLUMN final_job_id uuid;

ALTER TABLE jobs
    ALTER COLUMN audio_id DROP NOT NULL,
    ADD COLUMN session_id uuid REFERENCES sessions (id);

ALTER TABLE jobs
    ADD CONSTRAINT jobs_scope CHECK (audio_id IS NOT NULL OR session_id IS NOT NULL);
