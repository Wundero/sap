-- Non-grant app credentials can mint resource-bound single-use live tickets.
ALTER TABLE live_tickets ALTER COLUMN grant_id DROP NOT NULL;

ALTER TABLE live_tickets
    ADD COLUMN principal_id uuid REFERENCES principals (id),
    ADD COLUMN user_ref text,
    ADD COLUMN role text,
    ADD COLUMN scopes text[] NOT NULL DEFAULT '{}';

CREATE INDEX live_tickets_principal
    ON live_tickets (principal_id)
    WHERE principal_id IS NOT NULL;
