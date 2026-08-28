BEGIN;

-- Jobs table
CREATE TABLE IF NOT EXISTS jobs (
  job_id UUID PRIMARY KEY DEFAULT uuid_generate_v4(),
  status VARCHAR(32) NOT NULL DEFAULT 'pending',
  request_json JSONB NOT NULL,
  webhook_url TEXT,
  created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  completed_at TIMESTAMPTZ,
  error_message TEXT,
  result_json JSONB
);

-- Job stages (per-stage status tracking)
CREATE TABLE IF NOT EXISTS job_stages (
  job_id UUID REFERENCES jobs(job_id) ON DELETE CASCADE,
  stage_name VARCHAR(64) NOT NULL,
  status VARCHAR(32) NOT NULL DEFAULT 'pending',
  started_at TIMESTAMPTZ,
  completed_at TIMESTAMPTZ,
  attempt_count INT DEFAULT 0,
  error_message TEXT,
  PRIMARY KEY (job_id, stage_name)
);

-- Speaker enrollment
CREATE TABLE IF NOT EXISTS speaker_enrollments (
  speaker_id UUID PRIMARY KEY DEFAULT uuid_generate_v4(),
  user_id VARCHAR(256) NOT NULL,
  display_name VARCHAR(256),
  created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Speaker samples (embeddings stored via pgvector)
-- Embedding width (192) matches the 3D-Speaker ERes2Net base model output.
CREATE TABLE IF NOT EXISTS speaker_samples (
  sample_id UUID PRIMARY KEY DEFAULT uuid_generate_v4(),
  speaker_id UUID REFERENCES speaker_enrollments(speaker_id) ON DELETE CASCADE,
  embedding vector(192),
  audio_path TEXT NOT NULL,
  confidence FLOAT,
  created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Service configuration
CREATE TABLE IF NOT EXISTS service_config (
  key VARCHAR(128) PRIMARY KEY,
  value JSONB NOT NULL,
  updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Indexes
CREATE INDEX IF NOT EXISTS idx_jobs_status ON jobs(status);
CREATE INDEX IF NOT EXISTS idx_jobs_created_at ON jobs(created_at);
CREATE INDEX IF NOT EXISTS idx_job_stages_stage_name ON job_stages(stage_name);
CREATE UNIQUE INDEX IF NOT EXISTS idx_speaker_enrollments_user_id ON speaker_enrollments(user_id);
CREATE INDEX IF NOT EXISTS idx_speaker_samples_speaker_id ON speaker_samples(speaker_id);
CREATE INDEX IF NOT EXISTS idx_speaker_samples_embedding ON speaker_samples USING ivfflat (embedding vector_cosine_ops) WITH (lists = 100);

COMMIT;
