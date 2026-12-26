-- Retain only the fingerprint and the information needed to replay a lost
-- COMMIT acknowledgement. Device answers can contain login material.
ALTER TABLE app.cli_environment_ops
    ADD COLUMN result_hash text,
    ADD COLUMN result_id uuid,
    ADD COLUMN result_projected boolean NOT NULL DEFAULT false,
    ADD COLUMN result_flow_until bigint;
