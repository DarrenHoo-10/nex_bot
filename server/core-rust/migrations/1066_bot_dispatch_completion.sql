-- A finished Bot dispatch no longer occupies a session while its Bot reads the
-- result. Keep the legacy values readable during upgrades and historical imports.
-- Existing rows are settled by the workspace writer under its normal lease.
DO $$
BEGIN
    IF to_regclass('app.bot_cli_dispatches') IS NULL THEN RETURN; END IF;

    ALTER TABLE app.bot_cli_dispatches
        DROP CONSTRAINT bot_cli_dispatches_status_check,
        DROP CONSTRAINT bot_cli_dispatches_rework_count_check,
        ADD CONSTRAINT bot_cli_dispatches_status_check CHECK
            (status IN ('running','completed','failed','needs_user','cancelled','accepted','reviewing')),
        ADD CONSTRAINT bot_cli_dispatches_rework_count_check CHECK (rework_count >= 0);

    DROP INDEX app.bot_cli_dispatches_active;
    CREATE UNIQUE INDEX bot_cli_dispatches_active ON app.bot_cli_dispatches(wid,session_key)
        WHERE status='running';
    CREATE INDEX bot_dispatch_legacy_review ON app.bot_cli_dispatches(wid,legacy_seq)
        WHERE status='reviewing';

    DROP INDEX IF EXISTS app.team_dispatch_history;
    DROP INDEX IF EXISTS app.team_dispatch_history_bot;
    DROP INDEX IF EXISTS app.team_dispatch_history_group;
    CREATE INDEX team_dispatch_history ON app.bot_cli_dispatches(wid,updated_at DESC,legacy_seq DESC)
        WHERE status IN ('completed','failed','cancelled','accepted','reviewing');
    CREATE INDEX team_dispatch_history_bot ON app.bot_cli_dispatches(wid,bot_id,updated_at DESC,legacy_seq DESC)
        WHERE status IN ('completed','failed','cancelled','accepted','reviewing');
    CREATE INDEX team_dispatch_history_group ON app.bot_cli_dispatches(wid,group_id,updated_at DESC,legacy_seq DESC)
        WHERE status IN ('completed','failed','cancelled','accepted','reviewing');
END $$;
