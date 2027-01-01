CREATE TABLE audit_hash_keys (
    id integer PRIMARY KEY CHECK (id = 1),
    key bytea NOT NULL CHECK (octet_length(key) = 32),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE audit_chain (
    id integer PRIMARY KEY CHECK (id = 1),
    next_seq bigint NOT NULL DEFAULT 1 CHECK (next_seq > 0),
    head_hash text NOT NULL CHECK (char_length(head_hash) = 64),
    anchor_seq bigint NOT NULL DEFAULT 1 CHECK (anchor_seq > 0),
    anchor_hash text CHECK (anchor_hash IS NULL OR char_length(anchor_hash) = 64),
    updated_at timestamptz NOT NULL DEFAULT now()
);

INSERT INTO audit_chain (id, next_seq, head_hash)
VALUES (1, 1, repeat('0', 64));

CREATE TABLE model_audit_records (
    seq bigint PRIMARY KEY,
    id uuid NOT NULL UNIQUE,
    event_id uuid NOT NULL,
    tenant_id uuid NOT NULL,
    app_id uuid NOT NULL,
    session_id uuid,
    job_id uuid,
    model_id text NOT NULL CHECK (model_id <> ''),
    model_version text NOT NULL CHECK (model_version <> ''),
    model_checksum text NOT NULL CHECK (char_length(model_checksum) = 64),
    purpose text NOT NULL CHECK (purpose <> ''),
    compliance_level text NOT NULL
        CHECK (compliance_level IN ('local', 'private', 'baa', 'open')),
    zero_retention boolean NOT NULL,
    allow_foreign_residency boolean NOT NULL,
    compliance_overridden boolean NOT NULL DEFAULT false,
    override_reason_hash text,
    subject_hash text,
    parameters jsonb NOT NULL DEFAULT '{}'::jsonb,
    prev_hash text NOT NULL CHECK (char_length(prev_hash) = 64),
    record_hash text NOT NULL CHECK (char_length(record_hash) = 64),
    created_at timestamptz NOT NULL
);

CREATE INDEX model_audit_records_session
    ON model_audit_records (tenant_id, app_id, session_id, seq DESC);
CREATE INDEX model_audit_records_lookup
    ON model_audit_records (tenant_id, app_id, model_id, model_checksum, seq DESC);
CREATE INDEX model_audit_records_created
    ON model_audit_records (created_at);
CREATE INDEX model_audit_records_event
    ON model_audit_records (event_id, seq);

CREATE FUNCTION model_audit_records_append_only()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        RAISE EXCEPTION 'model audit records are append-only';
    END IF;
    IF current_setting('sap.audit_prune', true) IS DISTINCT FROM 'on' THEN
        RAISE EXCEPTION 'model audit records are append-only';
    END IF;
    RETURN OLD;
END;
$$;

CREATE TRIGGER model_audit_records_append_only
    BEFORE UPDATE OR DELETE ON model_audit_records
    FOR EACH ROW EXECUTE FUNCTION model_audit_records_append_only();

CREATE TABLE audit_outbox (
    id bigserial PRIMARY KEY,
    event_id uuid NOT NULL,
    audit_seq bigint NOT NULL,
    sink text NOT NULL CHECK (sink <> ''),
    payload jsonb NOT NULL,
    status text NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'sent', 'failed')),
    attempts integer NOT NULL DEFAULT 0,
    next_attempt_at timestamptz NOT NULL DEFAULT now(),
    last_error text,
    created_at timestamptz NOT NULL DEFAULT now(),
    delivered_at timestamptz
);

CREATE INDEX audit_outbox_due
    ON audit_outbox (next_attempt_at, id)
    WHERE status = 'pending';
CREATE INDEX audit_outbox_created
    ON audit_outbox (created_at);
