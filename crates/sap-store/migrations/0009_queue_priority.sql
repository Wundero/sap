ALTER TABLE jobs
    ADD COLUMN queue text NOT NULL DEFAULT 'default',
    ADD COLUMN priority smallint NOT NULL DEFAULT 0 CHECK (priority BETWEEN 0 AND 2);

ALTER TABLE work_items
    ADD COLUMN queue text NOT NULL DEFAULT 'default',
    ADD COLUMN priority smallint NOT NULL DEFAULT 0 CHECK (priority BETWEEN 0 AND 2);

DROP INDEX work_items_claimable;

CREATE INDEX work_items_claimable
    ON work_items (queue, priority DESC, available_at, created_at)
    WHERE status IN ('pending', 'leased');
