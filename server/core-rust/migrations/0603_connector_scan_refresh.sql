-- Track one refresh per credential revision across all concurrent monitors.
-- The value is a digest of ciphertext, never the access or refresh token.
ALTER TABLE app.personal_connectors
    ADD COLUMN scan_stamp text,
    ADD COLUMN scan_refreshed boolean NOT NULL DEFAULT false,
    ADD COLUMN scan_retry_at bigint;
