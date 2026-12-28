ALTER TABLE speaker_samples
    ADD COLUMN embedding_model text NOT NULL DEFAULT 'legacy';

CREATE INDEX speaker_samples_embedding_model
    ON speaker_samples (embedding_model);
