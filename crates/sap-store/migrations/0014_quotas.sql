CREATE TABLE quota_policies (
    tenant_id uuid NOT NULL REFERENCES tenants (id),
    scope_kind text NOT NULL CHECK (scope_kind IN ('tenant', 'app', 'user')),
    scope_id text NOT NULL,
    dimension text NOT NULL,
    limit_value bigint NOT NULL CHECK (limit_value >= -1),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, scope_kind, scope_id, dimension)
);

CREATE TABLE quota_usage (
    tenant_id uuid NOT NULL REFERENCES tenants (id),
    scope_kind text NOT NULL CHECK (scope_kind IN ('tenant', 'app', 'user')),
    scope_id text NOT NULL,
    dimension text NOT NULL,
    window_start timestamptz NOT NULL,
    used bigint NOT NULL DEFAULT 0 CHECK (used >= 0),
    reserved bigint NOT NULL DEFAULT 0 CHECK (reserved >= 0),
    PRIMARY KEY (tenant_id, scope_kind, scope_id, dimension, window_start)
);

CREATE TABLE quota_reservations (
    id uuid PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id),
    app_id uuid NOT NULL REFERENCES apps (id),
    user_ref text,
    state text NOT NULL CHECK (state IN ('reserved', 'committed', 'released')),
    expires_at timestamptz NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE quota_reservation_items (
    reservation_id uuid NOT NULL REFERENCES quota_reservations (id) ON DELETE CASCADE,
    scope_kind text NOT NULL,
    scope_id text NOT NULL,
    dimension text NOT NULL,
    window_start timestamptz NOT NULL,
    amount bigint NOT NULL CHECK (amount >= 0),
    PRIMARY KEY (reservation_id, scope_kind, scope_id, dimension, window_start)
);

CREATE TABLE usage_events (
    id bigserial PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id),
    app_id uuid NOT NULL REFERENCES apps (id),
    user_ref text,
    dimension text NOT NULL,
    amount bigint NOT NULL CHECK (amount >= 0),
    reservation_id uuid,
    occurred_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX usage_events_tenant_time ON usage_events (tenant_id, occurred_at DESC);

CREATE TABLE rate_limit_counters (
    tenant_id uuid NOT NULL REFERENCES tenants (id),
    scope_kind text NOT NULL,
    scope_id text NOT NULL,
    dimension text NOT NULL,
    window_start timestamptz NOT NULL,
    used bigint NOT NULL DEFAULT 0 CHECK (used >= 0),
    PRIMARY KEY (tenant_id, scope_kind, scope_id, dimension, window_start)
);
