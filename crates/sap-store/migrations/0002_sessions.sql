CREATE TABLE sessions (
    id uuid PRIMARY KEY,
    destination text NOT NULL,
    draft_mode text NOT NULL CHECK (draft_mode IN ('server', 'client')),
    policy jsonb NOT NULL DEFAULT '{}'::jsonb,
    status text NOT NULL CHECK (status IN ('open', 'closed')),
    created_at timestamptz NOT NULL DEFAULT now(),
    closed_at timestamptz
);

CREATE TABLE session_chunks (
    session_id uuid NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
    stream_id integer NOT NULL CHECK (stream_id >= 0),
    channel_index integer NOT NULL CHECK (channel_index >= 0),
    sequence_index bigint NOT NULL CHECK (sequence_index >= 0),
    object_key text NOT NULL,
    size_bytes bigint NOT NULL CHECK (size_bytes >= 0),
    received_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (session_id, stream_id, channel_index, sequence_index)
);

CREATE TABLE session_drafts (
    id uuid PRIMARY KEY,
    session_id uuid NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
    stream_id integer NOT NULL CHECK (stream_id >= 0),
    channel_index integer NOT NULL CHECK (channel_index >= 0),
    start_ms bigint NOT NULL CHECK (start_ms >= 0),
    end_ms bigint NOT NULL CHECK (end_ms >= start_ms),
    text text NOT NULL CHECK (char_length(text) <= 4096),
    received_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX session_drafts_session
    ON session_drafts (session_id, received_at);
