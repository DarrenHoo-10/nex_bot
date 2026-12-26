-- The shared deferred dispatcher coalesces state changes per transaction.
-- Moving a scheduler deadline alone must not invalidate clients' snapshots.
CREATE TRIGGER teams_state AFTER INSERT OR DELETE OR UPDATE OF
    lead_key,device_id,title,cwd,limits_json,status,limit_hit,summary,updated_at,finished_at
    ON app.cli_team_runs FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE TRIGGER teams_state AFTER INSERT OR DELETE OR UPDATE OF payload
    ON app.cli_team_effects FOR EACH ROW EXECUTE FUNCTION app.state_event();
DO $$
DECLARE t regclass;
BEGIN
    FOREACH t IN ARRAY ARRAY[
        'app.cli_team_workers'::regclass, 'app.cli_team_tasks'::regclass,
        'app.cli_team_dispatches'::regclass, 'app.cli_team_mail'::regclass,
        'app.cli_team_reviews'::regclass, 'app.cli_team_settings'::regclass,
        'app.cli_team_call_receipts'::regclass, 'app.cli_dispatch_defaults'::regclass,
        'app.bot_cli_sessions'::regclass, 'app.bot_cli_dispatches'::regclass
    ] LOOP
        EXECUTE format('CREATE TRIGGER teams_state AFTER INSERT OR UPDATE OR DELETE ON %s
            FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
    END LOOP;
END $$;
CREATE INDEX team_mail_sender ON app.cli_team_mail(wid,run_id,sender,seq DESC);
CREATE INDEX team_mail_unread ON app.cli_team_mail(wid,run_id,recipient,seq)
 WHERE read_at IS NULL AND status <> 'held';
CREATE INDEX team_mail_request ON app.cli_team_mail(wid,type,created_at DESC,id)
 WHERE payload_json IS NOT NULL;
