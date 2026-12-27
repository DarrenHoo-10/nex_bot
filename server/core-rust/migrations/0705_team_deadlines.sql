ALTER TABLE app.bot_cli_dispatches ADD COLUMN next_check bigint NOT NULL DEFAULT 0;
CREATE INDEX bot_dispatch_due ON app.bot_cli_dispatches(wid,next_check,legacy_seq)
 WHERE status IN ('running','reviewing');
CREATE INDEX bot_dispatch_answer ON app.bot_cli_dispatches(wid,bot_id,answer_ref)
 WHERE answer_ref IS NOT NULL;
CREATE INDEX team_mail_hour ON app.cli_team_mail(wid,run_id,created_at);
