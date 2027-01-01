-- Tenant-management API: app concurrency versions and tenant-scoped idempotency
-- records for creates made by tenant credentials.
ALTER TABLE apps
    ADD COLUMN updated_at timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN version bigint NOT NULL DEFAULT 1;

CREATE TABLE tenant_idempotency_records (
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    operation text NOT NULL CHECK (operation <> ''),
    key text NOT NULL CHECK (char_length(key) BETWEEN 1 AND 255),
    request_hash bytea NOT NULL,
    response_status smallint,
    response_body bytea,
    created_at timestamptz NOT NULL DEFAULT now(),
    completed_at timestamptz,
    expires_at timestamptz,
    PRIMARY KEY (tenant_id, operation, key),
    CHECK (
        (response_status IS NULL AND response_body IS NULL AND completed_at IS NULL AND expires_at IS NULL)
        OR
        (response_status BETWEEN 100 AND 599 AND response_body IS NOT NULL AND completed_at IS NOT NULL AND expires_at IS NOT NULL)
    )
);

CREATE INDEX tenant_idempotency_records_expiry
    ON tenant_idempotency_records (expires_at)
    WHERE expires_at IS NOT NULL;
