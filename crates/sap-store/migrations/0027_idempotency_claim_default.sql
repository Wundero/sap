ALTER TABLE idempotency_records
    ALTER COLUMN claim_expires_at SET DEFAULT now();
