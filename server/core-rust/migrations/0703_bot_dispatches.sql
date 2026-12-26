-- Schemas supplied by group-schema and dispatch-shots, outside bot-link-schema.
ALTER TABLE app.bot_cli_dispatches
    ADD COLUMN group_id text,
    ADD COLUMN group_root_id text,
    ADD COLUMN group_message_id text,
    ADD COLUMN shots_dir text,
    ADD COLUMN shots_off bigint NOT NULL DEFAULT 0 CHECK(shots_off IN (0,1)),
    ADD COLUMN shots_tasks_json text NOT NULL DEFAULT '[]',
    ADD COLUMN shots_json text;
CREATE INDEX group_dispatch_history ON app.bot_cli_dispatches(wid,group_id,updated_at)
    WHERE group_id IS NOT NULL;
CREATE INDEX team_board ON app.cli_team_runs(wid,updated_at DESC,legacy_seq DESC);
CREATE INDEX team_history ON app.cli_team_runs(wid,created_at DESC,legacy_seq DESC);
