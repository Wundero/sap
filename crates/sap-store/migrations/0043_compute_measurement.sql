-- Machine heartbeats, hardware identity and hourly uptime reconciliation.

CREATE TABLE machine_heartbeats (
    id bigserial PRIMARY KEY,
    machine_id text NOT NULL CHECK (char_length(machine_id) BETWEEN 1 AND 256),
    observed_at timestamptz NOT NULL DEFAULT now(),
    service_name text NOT NULL DEFAULT '',
    service_role text NOT NULL DEFAULT '',
    hostname text NOT NULL DEFAULT '',
    instance_type text NOT NULL DEFAULT 'unknown',
    hardware jsonb NOT NULL DEFAULT '{}'::jsonb,
    uptime_seconds double precision NOT NULL CHECK (uptime_seconds >= 0),
    gpu_device_share double precision NOT NULL DEFAULT 1.0
        CHECK (gpu_device_share > 0 AND gpu_device_share <= 1)
);

CREATE INDEX machine_heartbeats_machine_time
    ON machine_heartbeats (machine_id, observed_at DESC);
CREATE INDEX machine_heartbeats_observed
    ON machine_heartbeats (observed_at);

CREATE TABLE machine_hour_reconciliations (
    machine_id text NOT NULL,
    hour_start timestamptz NOT NULL,
    uptime_seconds double precision NOT NULL CHECK (uptime_seconds >= 0),
    attributed_seconds double precision NOT NULL CHECK (attributed_seconds >= 0),
    idle_seconds double precision NOT NULL CHECK (idle_seconds >= 0),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (machine_id, hour_start),
    CHECK (abs((attributed_seconds + idle_seconds) - uptime_seconds) < 1e-6)
);

CREATE INDEX machine_hour_reconciliations_hour
    ON machine_hour_reconciliations (hour_start DESC);
