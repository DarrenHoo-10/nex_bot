-- The last accepted native turn remains authoritative across late transcript
-- updates and Core restarts, including a native prediction of no next step.
CREATE TABLE app.cli_native_suggestions (
 wid uuid NOT NULL REFERENCES control.workspace,
 session_key text NOT NULL,
 turn_id text NOT NULL,
 body text NOT NULL,
 received_at bigint NOT NULL,
 PRIMARY KEY(wid,session_key),
 FOREIGN KEY(wid,session_key) REFERENCES app.cli_agent_sessions(wid,key) ON DELETE CASCADE
);
SELECT control.protect('app.cli_native_suggestions'),control.guard('app.cli_native_suggestions');
CREATE TRIGGER cli_state AFTER INSERT OR UPDATE OR DELETE ON app.cli_native_suggestions
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE INDEX cli_summary_due ON app.cli_agent_sessions(wid,summary_attempt_at,key);
CREATE INDEX cli_step_cooldown ON app.cli_tasks(wid,session_key,updated_at DESC) WHERE kind='next_step' AND state='done';
CREATE INDEX cli_action_recent ON app.cli_agent_supervision_actions(wid,session_key,created_at DESC,legacy_seq DESC);
