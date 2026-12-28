CREATE TABLE rolling_correction_state (
    session_id uuid PRIMARY KEY REFERENCES sessions (id) ON DELETE CASCADE,
    accumulated_ms bigint NOT NULL DEFAULT 0 CHECK (accumulated_ms >= 0),
    accumulated_turns integer NOT NULL DEFAULT 0 CHECK (accumulated_turns >= 0),
    pending_utterances jsonb NOT NULL DEFAULT '[]'::jsonb,
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE rolling_correction_turns (
    session_id uuid NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
    utterance_id uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (session_id, utterance_id)
);

CREATE TABLE correction_windows (
    id uuid PRIMARY KEY,
    session_id uuid NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
    tenant_id uuid NOT NULL REFERENCES tenants (id),
    app_id uuid NOT NULL REFERENCES apps (id),
    start_ms bigint NOT NULL CHECK (start_ms >= 0),
    end_ms bigint NOT NULL CHECK (end_ms >= start_ms),
    utterance_ids uuid[] NOT NULL,
    fast_utterances jsonb NOT NULL,
    status text NOT NULL CHECK (status IN ('pending', 'leased', 'completed', 'skipped', 'failed')),
    attempts integer NOT NULL DEFAULT 0,
    max_attempts integer NOT NULL DEFAULT 3,
    lease_owner text,
    lease_expires_at timestamptz,
    spans jsonb,
    last_error text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX correction_windows_claimable
    ON correction_windows (created_at, id)
    WHERE status IN ('pending', 'leased');

CREATE INDEX correction_windows_session
    ON correction_windows (session_id, created_at);
