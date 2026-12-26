CREATE TABLE app.cli_team_scripts (
 wid uuid NOT NULL, lead_key text NOT NULL, boot uuid NOT NULL,
 script_hash text NOT NULL, seen_at bigint NOT NULL, PRIMARY KEY(wid,lead_key)
);
SELECT control.protect('app.cli_team_scripts'),control.guard('app.cli_team_scripts');
CREATE INDEX team_script_recent ON app.cli_team_scripts(wid,seen_at DESC,lead_key DESC);
CREATE TRIGGER team_script_state AFTER INSERT OR UPDATE OR DELETE ON app.cli_team_scripts
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
