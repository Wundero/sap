-- At most one current final transcript per session part.
CREATE UNIQUE INDEX transcripts_one_final_session_part
    ON transcripts (
        session_id,
        (COALESCE(stream_id, 0)),
        (COALESCE(channel_index, 0))
    )
    WHERE job_id IS NOT NULL AND status = 'final' AND session_id IS NOT NULL;

-- Links directly uploaded audio to its recording session before a job exists.
ALTER TABLE audio_objects
    ADD COLUMN session_id uuid REFERENCES sessions (id) ON DELETE SET NULL;

CREATE INDEX audio_objects_session
    ON audio_objects (session_id)
    WHERE session_id IS NOT NULL;
