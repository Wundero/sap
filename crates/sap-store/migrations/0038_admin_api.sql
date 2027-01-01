-- Admin API credentials, reported actors, audit lookups, and stable quota policy ids.
ALTER TABLE admin_audit
    ADD COLUMN actor_key_id uuid REFERENCES api_keys (id) ON DELETE SET NULL,
    ADD COLUMN reported_actor text CHECK (
        reported_actor IS NULL OR char_length(reported_actor) BETWEEN 1 AND 512
    ),
    ADD COLUMN tenant_id uuid REFERENCES tenants (id) ON DELETE SET NULL;

CREATE INDEX admin_audit_tenant ON admin_audit (tenant_id, id DESC);
CREATE INDEX admin_audit_actor_key ON admin_audit (actor_key_id, id DESC);
CREATE INDEX admin_audit_action ON admin_audit (action, id DESC);

ALTER TABLE quota_policies
    ADD COLUMN id uuid NOT NULL DEFAULT gen_random_uuid();

CREATE UNIQUE INDEX quota_policies_id ON quota_policies (id);
