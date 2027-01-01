-- Tenant budget alert amounts, deployment defaults, and per-period alert history.

CREATE TABLE tenant_spend_default_alerts (
    amount_usd numeric PRIMARY KEY CHECK (amount_usd > 0)
);

INSERT INTO tenant_spend_default_alerts (amount_usd)
VALUES (1), (100), (1000)
ON CONFLICT (amount_usd) DO NOTHING;

CREATE TABLE tenant_spend_alerts (
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    amount_usd numeric NOT NULL CHECK (amount_usd > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, amount_usd)
);

CREATE INDEX tenant_spend_alerts_tenant
    ON tenant_spend_alerts (tenant_id, amount_usd);

-- Existing tenants inherit the seeded out-of-box alerts.
INSERT INTO tenant_spend_alerts (tenant_id, amount_usd)
SELECT t.id, d.amount_usd
FROM tenants t CROSS JOIN tenant_spend_default_alerts d
ON CONFLICT (tenant_id, amount_usd) DO NOTHING;

CREATE TABLE tenant_budget_alert_events (
    id uuid PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    batch_id uuid NOT NULL,
    period_start timestamptz NOT NULL,
    alert_key text NOT NULL CHECK (char_length(alert_key) BETWEEN 1 AND 128),
    kind text NOT NULL CHECK (kind IN ('threshold', 'limit_reached')),
    threshold_usd numeric,
    current_spend_usd numeric NOT NULL,
    limit_usd numeric,
    triggered_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, period_start, alert_key),
    CHECK (
        (kind = 'threshold' AND threshold_usd IS NOT NULL AND threshold_usd > 0)
        OR (kind = 'limit_reached' AND threshold_usd IS NULL)
    )
);

CREATE INDEX tenant_budget_alert_events_tenant_history
    ON tenant_budget_alert_events (tenant_id, triggered_at DESC, id DESC);
