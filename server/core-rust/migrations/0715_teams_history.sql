-- Keep ties in legacy sequence order even for large imported histories.
CREATE INDEX team_dispatch_history ON app.bot_cli_dispatches(wid,updated_at DESC,legacy_seq DESC)
 WHERE status IN ('accepted','cancelled');
CREATE INDEX team_dispatch_history_bot ON app.bot_cli_dispatches(wid,bot_id,updated_at DESC,legacy_seq DESC)
 WHERE status IN ('accepted','cancelled');
CREATE INDEX team_dispatch_history_group ON app.bot_cli_dispatches(wid,group_id,updated_at DESC,legacy_seq DESC)
 WHERE status IN ('accepted','cancelled');
CREATE INDEX team_dispatch_holds ON app.bot_cli_approvals(wid,dispatch_id)
 WHERE state IN ('held','deciding');
