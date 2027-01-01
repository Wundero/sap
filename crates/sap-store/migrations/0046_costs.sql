-- Exact-decimal cost records, price/markup history, audited recalculation,
-- and the AWS price cache.

CREATE TABLE cost_recalculations (
    id bigserial PRIMARY KEY,
    actor_principal_id uuid REFERENCES principals (id) ON DELETE SET NULL,
    reason text NOT NULL CHECK (char_length(reason) BETWEEN 1 AND 1000),
    from_at timestamptz,
    to_at timestamptz,
    tenant_id uuid,
    status text NOT NULL DEFAULT 'running' CHECK (status IN ('running', 'completed', 'failed')),
    records_processed bigint NOT NULL DEFAULT 0 CHECK (records_processed >= 0),
    adjustments_written bigint NOT NULL DEFAULT 0 CHECK (adjustments_written >= 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    completed_at timestamptz
);

CREATE INDEX cost_recalculations_created ON cost_recalculations (created_at DESC);

-- Operator price changes apply from effective_from and are audited in admin_audit.
CREATE TABLE cost_price_overrides (
    id bigserial PRIMARY KEY,
    scope_kind text NOT NULL CHECK (scope_kind IN (
        'machine', 'group', 'storage', 'request', 'network', 'email',
        'external_service', 'operation'
    )),
    scope_key text NOT NULL CHECK (char_length(scope_key) BETWEEN 1 AND 256),
    unit text NOT NULL CHECK (char_length(unit) BETWEEN 1 AND 128),
    price_usd numeric NOT NULL CHECK (price_usd >= 0),
    effective_from timestamptz NOT NULL DEFAULT now(),
    reason text NOT NULL CHECK (char_length(reason) BETWEEN 1 AND 1000),
    actor_principal_id uuid REFERENCES principals (id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX cost_price_overrides_effective
    ON cost_price_overrides (scope_kind, scope_key, unit, effective_from DESC, id DESC);

-- Per-tenant markup history; latest effective row at an occurrence time wins.
CREATE TABLE cost_markups (
    id bigserial PRIMARY KEY,
    tenant_id uuid NOT NULL,
    markup_percent numeric NOT NULL CHECK (markup_percent >= 0),
    effective_from timestamptz NOT NULL DEFAULT now(),
    reason text NOT NULL CHECK (char_length(reason) BETWEEN 1 AND 1000),
    actor_principal_id uuid REFERENCES principals (id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX cost_markups_tenant_effective
    ON cost_markups (tenant_id, effective_from DESC, id DESC);

-- Append-only exact-decimal cost facts. Adjustments append signed deltas that
-- correct a prior cost row; later price/markup changes never rewrite history.
CREATE TABLE cost_records (
    id bigserial PRIMARY KEY,
    idempotency_key text NOT NULL UNIQUE CHECK (char_length(idempotency_key) BETWEEN 1 AND 1024),
    entry_kind text NOT NULL DEFAULT 'cost' CHECK (entry_kind IN ('cost', 'adjustment')),
    corrects_id bigint REFERENCES cost_records (id),
    adjustment_reason text,
    usage_record_id bigint REFERENCES usage_records (id) ON DELETE SET NULL,
    occurred_at timestamptz NOT NULL,
    hour_bucket timestamptz NOT NULL,
    day_bucket timestamptz NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT now(),
    tenant_id uuid NOT NULL,
    app_id uuid,
    app_user_id uuid,
    recording_id uuid,
    resource_kind text,
    resource_id uuid,
    machine text,
    stage text,
    model text,
    destination text,
    network_class text,
    request_type text,
    direction text,
    operation text NOT NULL CHECK (char_length(operation) BETWEEN 1 AND 128),
    dimension text NOT NULL CHECK (char_length(dimension) BETWEEN 1 AND 64),
    category text NOT NULL CHECK (category IN (
        'gpu', 'cpu', 'ram', 'disk', 'object_storage', 'network',
        'external_service', 'email'
    )),
    billing_class text NOT NULL CHECK (billing_class IN ('attributed', 'idle', 'overhead')),
    overhead_cause text CHECK (
        overhead_cause IS NULL OR overhead_cause IN (
            'failed_attempt', 'shadow_model', 'reembedding', 'evaluation', 'email',
            'shared_service'
        )
    ),
    admin_only boolean NOT NULL,
    quantity numeric NOT NULL,
    unit text NOT NULL CHECK (char_length(unit) BETWEEN 1 AND 64),
    unit_price_usd numeric NOT NULL,
    raw_cost_usd numeric NOT NULL,
    markup_percent numeric NOT NULL CHECK (markup_percent >= 0),
    markup_usd numeric NOT NULL,
    tenant_price_usd numeric NOT NULL,
    price_source text NOT NULL CHECK (price_source IN (
        'operator_override', 'aws_on_demand', 'aws_spot', 'aws_documented', 'unpriced'
    )),
    priced boolean NOT NULL,
    unpriced_reason text,
    price_snapshot jsonb NOT NULL DEFAULT '{}'::jsonb,
    finality text NOT NULL DEFAULT 'final' CHECK (finality IN ('provisional', 'final', 'adjusted')),
    recalculation_id bigint REFERENCES cost_recalculations (id) ON DELETE SET NULL,
    cost_reservation_id uuid,
    CHECK (
        (billing_class = 'overhead' AND overhead_cause IS NOT NULL)
        OR (billing_class <> 'overhead' AND overhead_cause IS NULL)
    ),
    CHECK (
        (entry_kind = 'cost' AND adjustment_reason IS NULL)
        OR (entry_kind = 'adjustment' AND adjustment_reason IS NOT NULL)
    ),
    CHECK (
        (NOT priced AND price_source = 'unpriced' AND unpriced_reason IS NOT NULL)
        OR (priced AND price_source <> 'unpriced')
    )
);

CREATE INDEX cost_records_occurred ON cost_records (occurred_at DESC);
CREATE INDEX cost_records_hour_bucket ON cost_records (hour_bucket DESC);
CREATE INDEX cost_records_day_bucket ON cost_records (day_bucket DESC);
CREATE INDEX cost_records_tenant_time ON cost_records (tenant_id, occurred_at DESC);
CREATE INDEX cost_records_app_time ON cost_records (app_id, occurred_at DESC);
CREATE INDEX cost_records_usage ON cost_records (usage_record_id) WHERE usage_record_id IS NOT NULL;
CREATE INDEX cost_records_machine_hour ON cost_records (machine, hour_bucket);
CREATE INDEX cost_records_category ON cost_records (category, occurred_at DESC);
CREATE INDEX cost_records_operation ON cost_records (operation, occurred_at DESC);
CREATE INDEX cost_records_unpriced ON cost_records (occurred_at DESC) WHERE NOT priced;
CREATE INDEX cost_records_reservation ON cost_records (cost_reservation_id)
    WHERE cost_reservation_id IS NOT NULL;
CREATE INDEX cost_records_overhead ON cost_records (overhead_cause, occurred_at DESC)
    WHERE overhead_cause IS NOT NULL;

-- Durable cache of AWS on-demand/spot price lookups so outages fall back safely.
CREATE TABLE aws_price_cache (
    instance_type text NOT NULL,
    region text NOT NULL,
    vcpus integer NOT NULL CHECK (vcpus >= 0),
    ram_gb numeric NOT NULL CHECK (ram_gb >= 0),
    gpu_count integer NOT NULL CHECK (gpu_count >= 0),
    on_demand_hourly numeric NOT NULL CHECK (on_demand_hourly >= 0),
    spot_hourly numeric CHECK (spot_hourly IS NULL OR spot_hourly >= 0),
    compute_comparable text,
    fetched_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    raw jsonb NOT NULL DEFAULT '{}'::jsonb,
    PRIMARY KEY (instance_type, region)
);
