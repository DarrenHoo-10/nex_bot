-- A device and its dispatch worker observe the same attempt on separate
-- channels. Only a committed device result takes precedence over the worker.
-- Existing receipts have no proof of origin, so retain strict digest checks.
ALTER TABLE app.runtime_receipt ADD COLUMN device_receipt boolean NOT NULL DEFAULT false
  CHECK (NOT device_receipt OR kind='tool');
