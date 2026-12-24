CREATE TABLE auth_failure_counters (
    key text NOT NULL,
    window_start timestamptz NOT NULL,
    attempts bigint NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    PRIMARY KEY (key, window_start)
);
