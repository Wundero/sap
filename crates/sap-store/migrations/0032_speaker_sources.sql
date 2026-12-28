CREATE TABLE app_speaker_sources (
    app_id uuid NOT NULL REFERENCES apps (id) ON DELETE CASCADE,
    source_name text NOT NULL CHECK (char_length(source_name) BETWEEN 1 AND 128),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (app_id, source_name)
);
