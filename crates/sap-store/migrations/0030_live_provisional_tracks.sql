ALTER TABLE transcripts
    ADD COLUMN processed_samples bigint CHECK (processed_samples IS NULL OR processed_samples >= 0);

CREATE INDEX transcripts_session_live_track
    ON transcripts (session_id, stream_id, channel_index, created_at DESC)
    WHERE status = 'provisional' AND job_id IS NULL;
