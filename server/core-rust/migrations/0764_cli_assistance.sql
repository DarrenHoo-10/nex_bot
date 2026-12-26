-- A locator's lifetime is independent of a published image, which can be
-- used by another item, a direct upload or a message in another session.
DROP TRIGGER IF EXISTS cli_history_image_removed ON app.cli_history_images;
DROP FUNCTION IF EXISTS app.cli_history_image_removed();
DROP TRIGGER IF EXISTS cli_state ON app.cli_native_suggestions;
DROP TRIGGER IF EXISTS cli_state ON app.cli_mobile_pending;
ALTER TABLE app.cli_next_step_usage ADD COLUMN session_hash text;
ALTER TABLE app.cli_agent_sessions ADD COLUMN derived boolean NOT NULL DEFAULT false;
CREATE INDEX cli_turn_actor ON app.cli_agent_ops(wid,session_key,created_at DESC,legacy_seq DESC)
 WHERE op IN ('send','steer','start','continue');
ALTER TABLE app.cli_mobile_pending ADD COLUMN asked boolean NOT NULL DEFAULT false, ADD COLUMN preview text;
