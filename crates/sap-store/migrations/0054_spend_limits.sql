-- Per-tenant spend limits, reset schedules, deployment defaults, and reserved
-- expected spend on quota reservations. Budget alerts are a later slice.

CREATE TABLE tenant_spend_defaults (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    admin_limit_usd numeric CHECK (admin_limit_usd IS NULL OR admin_limit_usd >= 0),
    tenant_limit_usd numeric CHECK (tenant_limit_usd IS NULL OR tenant_limit_usd >= 0),
    period_unit text NOT NULL DEFAULT 'month'
        CHECK (period_unit IN ('day', 'week', 'month')),
    period_length integer NOT NULL DEFAULT 1
        CHECK (period_length BETWEEN 1 AND 10000),
    period_start_date date NOT NULL DEFAULT DATE '2000-01-01',
    updated_at timestamptz NOT NULL DEFAULT now()
);

INSERT INTO tenant_spend_defaults (id) VALUES (true) ON CONFLICT (id) DO NOTHING;

CREATE TABLE tenant_spend_limits (
    tenant_id uuid PRIMARY KEY REFERENCES tenants (id) ON DELETE CASCADE,
    admin_limit_usd numeric CHECK (admin_limit_usd IS NULL OR admin_limit_usd >= 0),
    tenant_limit_usd numeric CHECK (tenant_limit_usd IS NULL OR tenant_limit_usd >= 0),
    period_unit text NOT NULL CHECK (period_unit IN ('day', 'week', 'month')),
    period_length integer NOT NULL CHECK (period_length BETWEEN 1 AND 10000),
    period_anchor_day smallint NOT NULL CHECK (period_anchor_day BETWEEN 1 AND 31),
    period_start timestamptz NOT NULL,
    next_reset_at timestamptz NOT NULL,
    pending_period_unit text CHECK (
        pending_period_unit IS NULL OR pending_period_unit IN ('day', 'week', 'month')
    ),
    pending_period_length integer CHECK (
        pending_period_length IS NULL OR pending_period_length BETWEEN 1 AND 10000
    ),
    pending_period_anchor_day smallint CHECK (
        pending_period_anchor_day IS NULL OR pending_period_anchor_day BETWEEN 1 AND 31
    ),
    pending_effective_at timestamptz,
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (next_reset_at > period_start),
    CHECK (
        (pending_period_unit IS NULL AND pending_period_length IS NULL
         AND pending_period_anchor_day IS NULL AND pending_effective_at IS NULL)
        OR
        (pending_period_unit IS NOT NULL AND pending_period_length IS NOT NULL
         AND pending_period_anchor_day IS NOT NULL AND pending_effective_at IS NOT NULL)
    )
);

CREATE INDEX tenant_spend_limits_next_reset ON tenant_spend_limits (next_reset_at);

-- Existing tenants inherit the seeded out-of-box defaults (no limit, monthly from day 1).
INSERT INTO tenant_spend_limits
    (tenant_id, admin_limit_usd, tenant_limit_usd, period_unit, period_length,
     period_anchor_day, period_start, next_reset_at)
SELECT t.id,
       d.admin_limit_usd,
       d.tenant_limit_usd,
       d.period_unit,
       d.period_length,
       EXTRACT(DAY FROM d.period_start_date)::smallint,
       date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC',
       (date_trunc('month', now() AT TIME ZONE 'UTC') + interval '1 month') AT TIME ZONE 'UTC'
FROM tenants t CROSS JOIN tenant_spend_defaults d
ON CONFLICT (tenant_id) DO NOTHING;

-- Expected tenant-price reserved before new work starts.
ALTER TABLE quota_reservations
    ADD COLUMN cost_reserved_usd numeric CHECK (cost_reserved_usd IS NULL OR cost_reserved_usd >= 0),
    ADD COLUMN cost_period_start timestamptz;

CREATE INDEX quota_reservations_spend
    ON quota_reservations (tenant_id, state)
    WHERE cost_reserved_usd IS NOT NULL;

-- Tenant-level webhook events (for example spend limit changes) have no app owner.
ALTER TABLE webhook_events ALTER COLUMN app_id DROP NOT NULL;
ALTER TABLE webhook_events DROP CONSTRAINT webhook_events_app_id_fkey;
ALTER TABLE webhook_events ADD CONSTRAINT webhook_events_app_id_fkey
    FOREIGN KEY (app_id) REFERENCES apps (id) ON DELETE SET NULL;
