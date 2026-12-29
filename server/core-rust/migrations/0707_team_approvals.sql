CREATE TABLE app.cli_team_approvals(
 wid uuid NOT NULL, session_key text NOT NULL, request_id text NOT NULL,
 worker_id text NOT NULL, run_id text NOT NULL, due_at bigint, next_check bigint NOT NULL DEFAULT 0,
 state text NOT NULL CHECK (state IN ('held','visible','deciding','closed')), updated_at bigint NOT NULL,
 PRIMARY KEY(wid,session_key,request_id),
 FOREIGN KEY(wid,run_id) REFERENCES app.cli_team_runs(wid,id),
 FOREIGN KEY(wid,worker_id) REFERENCES app.cli_team_workers(wid,id)
);
SELECT control.protect('app.cli_team_approvals'),control.guard('app.cli_team_approvals');
CREATE INDEX team_approval_due ON app.cli_team_approvals(wid,least(next_check,due_at)) WHERE state IN ('held','deciding');
CREATE INDEX team_approval_release ON app.cli_team_approvals(wid,run_id,due_at) WHERE state IN ('held','deciding');
CREATE TRIGGER team_approval_state AFTER INSERT OR UPDATE OF state OR DELETE ON app.cli_team_approvals
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE TABLE app.cli_team_stop_grace (
    wid uuid NOT NULL,worker_id text NOT NULL,session_key text NOT NULL,first_seen bigint NOT NULL,
    PRIMARY KEY(wid,worker_id),FOREIGN KEY(wid,worker_id) REFERENCES app.cli_team_workers(wid,id)
);
SELECT control.protect('app.cli_team_stop_grace'),control.guard('app.cli_team_stop_grace');
CREATE TRIGGER team_grace_state AFTER INSERT OR DELETE OR UPDATE OF session_key ON app.cli_team_stop_grace
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
