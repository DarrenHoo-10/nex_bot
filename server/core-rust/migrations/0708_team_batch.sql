CREATE INDEX team_mail_outbox ON app.cli_team_mail(wid,outbox_id) WHERE outbox_id IS NOT NULL;
CREATE INDEX team_gate_probe ON app.cli_team_reviews(wid,run_id,updated_at)
 WHERE action IN ('baseline','review','recheck');
