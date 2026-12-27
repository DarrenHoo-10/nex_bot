-- Keep a fingerprint of the original frame even for inconclusive replies.
-- The encrypted receipt may contain additional Core-derived fields.
ALTER TABLE app.cli_agent_ops ADD COLUMN registered_reply text,
    ADD COLUMN registered_valid boolean,
    ADD COLUMN registered_change uuid,
    ADD COLUMN registered_queue text,
    ADD CONSTRAINT cli_reply_shape CHECK ((registered_reply IS NULL) = (registered_valid IS NULL));
