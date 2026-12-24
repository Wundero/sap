ALTER TABLE jobs ADD COLUMN quota_reservation_id uuid;
ALTER TABLE sessions ADD COLUMN quota_reservation_id uuid;
