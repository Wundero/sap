-- Durable minute performance summaries and queue/job trace propagation.
ALTER TABLE jobs ADD COLUMN trace_parent text;

CREATE TABLE performance_minute_summaries (
    minute timestamptz NOT NULL,
    replica_id text NOT NULL CHECK (char_length(replica_id) > 0),
    service_name text NOT NULL,
    service_role text NOT NULL DEFAULT '',
    metric text NOT NULL,
    unit text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('counter', 'updown_counter', 'gauge', 'histogram')),
    labels jsonb NOT NULL DEFAULT '{}'::jsonb,
    labels_key text NOT NULL,
    count bigint NOT NULL CHECK (count >= 0),
    sum double precision NOT NULL,
    min double precision,
    max double precision,
    bucket_bounds double precision[] NOT NULL DEFAULT '{}',
    bucket_counts bigint[] NOT NULL DEFAULT '{}',
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (replica_id, minute, metric, labels_key)
);

CREATE INDEX performance_minute_summaries_metric_minute
    ON performance_minute_summaries (metric, minute);
CREATE INDEX performance_minute_summaries_minute
    ON performance_minute_summaries (minute);
