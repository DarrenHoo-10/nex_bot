-- Each due run advances over failed workers independently. Offline rows at
-- the front of the page must not starve later live sessions.
ALTER TABLE app.cli_team_runs ADD COLUMN revive_cursor bigint NOT NULL DEFAULT 0;
CREATE INDEX cli_team_failed_page ON app.cli_team_workers(wid,run_id,legacy_seq)
 WHERE status='failed' AND review_replaced_by IS NULL AND session_key IS NOT NULL;
