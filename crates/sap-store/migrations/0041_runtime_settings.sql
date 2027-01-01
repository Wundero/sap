-- Runtime settings versions, node application status, tenant overrides, and gate evidence.
CREATE TABLE settings_versions (
    version bigint PRIMARY KEY CHECK (version > 0),
    after_settings jsonb NOT NULL,
    before_settings jsonb NOT NULL DEFAULT '{}'::jsonb,
    author text NOT NULL CHECK (char_length(author) BETWEEN 1 AND 512),
    reason text NOT NULL CHECK (char_length(btrim(reason)) BETWEEN 1 AND 2000),
    validation jsonb NOT NULL DEFAULT '{}'::jsonb,
    restored_from bigint REFERENCES settings_versions (version),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX settings_versions_created ON settings_versions (created_at DESC, version DESC);

CREATE FUNCTION settings_versions_append_only()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'runtime settings versions are append-only';
END;
$$;

CREATE TRIGGER settings_versions_no_update_delete
    BEFORE UPDATE OR DELETE ON settings_versions
    FOR EACH ROW EXECUTE FUNCTION settings_versions_append_only();

CREATE TABLE settings_node_status (
    node_id text PRIMARY KEY CHECK (char_length(node_id) BETWEEN 1 AND 512),
    role text NOT NULL CHECK (role IN ('api', 'worker', 'api+worker')),
    applied_version bigint NOT NULL DEFAULT 0 CHECK (applied_version >= 0),
    last_good_version bigint NOT NULL DEFAULT 0 CHECK (last_good_version >= 0),
    last_error text,
    reported_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE settings_node_alerts (
    id bigserial PRIMARY KEY,
    node_id text NOT NULL CHECK (char_length(node_id) BETWEEN 1 AND 512),
    attempted_version bigint NOT NULL CHECK (attempted_version >= 0),
    last_good_version bigint NOT NULL CHECK (last_good_version >= 0),
    error text NOT NULL CHECK (char_length(error) BETWEEN 1 AND 4000),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX settings_node_alerts_created ON settings_node_alerts (created_at DESC, id DESC);

CREATE TABLE tenant_setting_overrides (
    tenant_id uuid PRIMARY KEY REFERENCES tenants (id) ON DELETE CASCADE,
    limits jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(limits) = 'object'),
    spend_reset_period text CHECK (
        spend_reset_period IS NULL
        OR spend_reset_period IN ('daily', 'weekly', 'monthly', 'yearly')
    ),
    markup_bps integer CHECK (markup_bps IS NULL OR markup_bps BETWEEN 0 AND 100000),
    compliance_level text CHECK (
        compliance_level IS NULL
        OR compliance_level IN ('local', 'private', 'baa', 'open')
    ),
    allowed_models jsonb NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(allowed_models) = 'array'),
    reason text CHECK (reason IS NULL OR char_length(reason) <= 2000),
    updated_by text CHECK (updated_by IS NULL OR char_length(updated_by) <= 512),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE model_evaluation_gates (
    id bigserial PRIMARY KEY,
    model_id text NOT NULL CHECK (model_id <> ''),
    version text NOT NULL CHECK (version <> ''),
    checksum text NOT NULL CHECK (char_length(checksum) = 64),
    golden_commit text NOT NULL CHECK (golden_commit <> ''),
    passed boolean NOT NULL,
    summary jsonb NOT NULL DEFAULT '{}'::jsonb,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX model_evaluation_gates_lookup
    ON model_evaluation_gates (model_id, version, checksum, created_at DESC);
