CREATE TABLE session_jobs (
    session_id uuid NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
    stream_id integer NOT NULL CHECK (stream_id >= 0),
    channel_index integer NOT NULL CHECK (channel_index >= 0),
    job_id uuid NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    PRIMARY KEY (session_id, stream_id, channel_index)
);

ALTER TABLE transcripts
    ADD COLUMN stream_id integer,
    ADD COLUMN channel_index integer;
