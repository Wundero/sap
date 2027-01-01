-- Durable email outbox, encrypted recipient addresses, provider message IDs,
-- bounce/complaint suppressions, and admin-only delivery statistics source.

CREATE TABLE email_outbox (
    id uuid PRIMARY KEY,
    idempotency_key text NOT NULL UNIQUE
        CHECK (char_length(idempotency_key) BETWEEN 1 AND 512),
    tenant_id uuid,
    message_type text NOT NULL CHECK (char_length(message_type) BETWEEN 1 AND 128),
    priority smallint NOT NULL DEFAULT 2 CHECK (priority BETWEEN 0 AND 3),
    recipient_ciphertext text NOT NULL CHECK (char_length(recipient_ciphertext) > 0),
    recipient_hash text NOT NULL CHECK (char_length(recipient_hash) = 64),
    subject text NOT NULL CHECK (char_length(subject) BETWEEN 1 AND 998),
    text_body text NOT NULL,
    html_body text,
    attachment_bytes bigint NOT NULL DEFAULT 0 CHECK (attachment_bytes >= 0),
    status text NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'sent', 'failed', 'blocked')),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at timestamptz NOT NULL DEFAULT now(),
    last_attempt_at timestamptz,
    provider_message_id text,
    provider_event text CHECK (
        provider_event IS NULL OR provider_event IN ('bounce', 'complaint')
    ),
    provider_event_at timestamptz,
    last_error text,
    created_at timestamptz NOT NULL DEFAULT now(),
    sent_at timestamptz,
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX email_outbox_due
    ON email_outbox (priority, next_attempt_at, created_at, id)
    WHERE status = 'pending';
CREATE INDEX email_outbox_stats
    ON email_outbox (message_type, tenant_id, created_at DESC);
CREATE INDEX email_outbox_provider_message
    ON email_outbox (provider_message_id)
    WHERE provider_message_id IS NOT NULL;
CREATE INDEX email_outbox_created
    ON email_outbox (created_at);
CREATE INDEX email_outbox_last_attempt
    ON email_outbox (last_attempt_at)
    WHERE last_attempt_at IS NOT NULL;

CREATE TABLE email_suppressions (
    address_hash text PRIMARY KEY CHECK (char_length(address_hash) = 64),
    reason text NOT NULL CHECK (reason IN ('bounce', 'complaint')),
    provider_message_id text,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    cleared_at timestamptz
);

CREATE INDEX email_suppressions_active
    ON email_suppressions (updated_at DESC)
    WHERE cleared_at IS NULL;
