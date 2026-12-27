-- Bind each domain receipt to the exact observation made by the current
-- outbox attempt. Keep the digest only as long as the business row.
ALTER TABLE app.auto_approval_usage ADD COLUMN outcome_hash bytea CHECK(octet_length(outcome_hash)=32);
ALTER TABLE app.external_wakes ADD COLUMN outcome_hash bytea CHECK(octet_length(outcome_hash)=32);
ALTER TABLE app.connector_work
    ADD COLUMN outcome_hash bytea CHECK(octet_length(outcome_hash)=32),
    ADD COLUMN pending_scan text CHECK(pending_scan IS NULL OR (operation='scan' AND result IS NULL));
-- Poll results are encrypted until the normal monitor job admits deliveries.
CREATE INDEX connector_pending_scan ON app.connector_work(wid,created_at,id) WHERE pending_scan IS NOT NULL;
