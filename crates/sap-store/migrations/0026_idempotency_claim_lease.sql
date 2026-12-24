ALTER TABLE idempotency_records
    ADD COLUMN claim_expires_at timestamptz;

UPDATE idempotency_records
SET claim_expires_at = COALESCE(completed_at, created_at) + interval '5 minutes';

ALTER TABLE idempotency_records
    ALTER COLUMN claim_expires_at SET NOT NULL;
