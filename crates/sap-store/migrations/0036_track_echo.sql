ALTER TABLE sessions
    ADD COLUMN track_relationships jsonb NOT NULL DEFAULT '[]'::jsonb
    CHECK (jsonb_typeof(track_relationships) = 'array');
