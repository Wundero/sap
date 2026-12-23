CREATE TABLE tts_requests (
    id uuid PRIMARY KEY,
    cancelled boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX tts_requests_created ON tts_requests (created_at DESC);
