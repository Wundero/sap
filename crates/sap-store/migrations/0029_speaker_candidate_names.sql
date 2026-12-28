ALTER TABLE speakers
    ADD COLUMN candidate_names text[] NOT NULL DEFAULT '{}';
