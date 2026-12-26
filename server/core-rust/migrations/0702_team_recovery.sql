ALTER TABLE app.cli_team_runs ADD COLUMN next_check bigint NOT NULL DEFAULT 0;
CREATE INDEX team_runs_due ON app.cli_team_runs(wid,next_check,legacy_seq)
 WHERE status IN ('active','paused');
CREATE INDEX team_mail_reply ON app.cli_team_mail(wid,run_id,reply_to) WHERE type='answer';
