CREATE TABLE speakers (
    id uuid PRIMARY KEY,
    external_id text NOT NULL UNIQUE,
    display_name text,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE speaker_samples (
    id uuid PRIMARY KEY,
    speaker_id uuid NOT NULL REFERENCES speakers (id) ON DELETE CASCADE,
    audio_id uuid NOT NULL REFERENCES audio_objects (id),
    embedding double precision[] NOT NULL CHECK (
        array_length(embedding, 1) > 0
        AND array_length(embedding, 1) <= 4096
    ),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX speaker_samples_speaker
    ON speaker_samples (speaker_id, created_at);
