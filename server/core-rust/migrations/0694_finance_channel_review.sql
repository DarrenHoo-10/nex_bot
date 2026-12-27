-- A newer, unexpected Stock version permanently fences the original move.
-- Retain the attempt for its owner instead of scheduling another stale CAS.
ALTER TABLE app.finance_receipts ADD COLUMN review_version bigint
  CHECK (review_version IS NULL OR
    (review_version>0 AND operation LIKE 'channel:%' AND state='unknown'));
