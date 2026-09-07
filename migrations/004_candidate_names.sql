-- Phase 18: candidate names per enrolled speaker (feeds §13.2 in-transcript name replacement)
CREATE TABLE speaker_candidate_names (
    speaker_id UUID NOT NULL REFERENCES speaker_enrollments(speaker_id) ON DELETE CASCADE,
    name VARCHAR(256) NOT NULL,
    position INT NOT NULL DEFAULT 0,
    PRIMARY KEY (speaker_id, name)
);
CREATE INDEX idx_speaker_candidate_names_speaker_id ON speaker_candidate_names(speaker_id);
