ALTER TABLE session_chunks
    ADD COLUMN checksum_sha256 text;

ALTER TABLE session_drafts
    ADD COLUMN draft_id uuid,
    ADD COLUMN revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0);

CREATE UNIQUE INDEX session_drafts_one_current
    ON session_drafts (session_id, draft_id)
    WHERE draft_id IS NOT NULL;

CREATE TABLE recordings (
    id uuid PRIMARY KEY,
    session_id uuid NOT NULL UNIQUE REFERENCES sessions (id) ON DELETE CASCADE,
    source text NOT NULL CHECK (source IN ('live', 'upload')),
    title text,
    expected_size_bytes bigint CHECK (expected_size_bytes >= 0),
    checksum_sha256 text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX recordings_list
    ON recordings (created_at DESC, id DESC);

CREATE TABLE recording_events (
    id bigserial PRIMARY KEY,
    recording_id uuid NOT NULL REFERENCES recordings (id) ON DELETE CASCADE,
    event_type text NOT NULL,
    payload jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX recording_events_recording
    ON recording_events (recording_id, id);
