-- An operator can end the business operation while the external outcome
-- remains unknown. Keep the original attempt for a possible late receipt.
ALTER TABLE app.cli_team_effects ADD COLUMN bot_dispatch_id text, ADD COLUMN lookup_only boolean NOT NULL DEFAULT false,
 ADD COLUMN caller_key text, ADD COLUMN command text, ADD COLUMN request_id text;
CREATE INDEX team_effect_dispatch ON app.cli_team_effects(wid,bot_dispatch_id)
 WHERE bot_dispatch_id IS NOT NULL;
CREATE INDEX team_effect_run ON app.cli_team_effects(wid,run_id,worker_id)
 WHERE run_id IS NOT NULL;
CREATE TABLE app.cli_team_closures(
 wid uuid NOT NULL, kind text NOT NULL, object_id text NOT NULL, actor text NOT NULL,
 prior_state text NOT NULL, reason text NOT NULL, closed_at bigint NOT NULL,
 PRIMARY KEY(wid,kind,object_id)
);
SELECT control.protect('app.cli_team_closures'),control.guard('app.cli_team_closures');
CREATE TRIGGER team_closure_immutable BEFORE UPDATE OR DELETE ON app.cli_team_closures
 FOR EACH ROW EXECUTE FUNCTION app.immutable();
CREATE TRIGGER team_closure_state AFTER INSERT ON app.cli_team_closures
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
ALTER TABLE app.bot_cli_dispatches ADD COLUMN send_uncertain boolean NOT NULL DEFAULT false;
CREATE INDEX team_effect_caller ON app.cli_team_effects(wid,caller_key,command,request_id)
 WHERE NOT lookup_only AND caller_key IS NOT NULL;
