-- Confirmation consumes one transcript item once, even after reconnect.
CREATE TABLE app.cli_input_proofs(
 wid uuid NOT NULL REFERENCES control.workspace,
 entry_id text NOT NULL, session_key text NOT NULL,
 previous_ids text[] NOT NULL, item_id text,
 PRIMARY KEY(wid,entry_id), UNIQUE(wid,session_key,item_id),
 FOREIGN KEY(wid,entry_id) REFERENCES app.cli_agent_outbox(wid,id) ON DELETE CASCADE
);
SELECT control.protect('app.cli_input_proofs'),control.guard('app.cli_input_proofs');
CREATE TRIGGER cli_state AFTER INSERT OR UPDATE OR DELETE ON app.cli_input_proofs
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE INDEX cli_uncertain_input ON app.cli_agent_outbox(wid,session_key,seq,id)
 WHERE status IN ('uncertain','claimed','sent');
CREATE INDEX cli_tasks_recovery ON app.cli_tasks(wid,kind,updated_at)
 WHERE state='running';
CREATE INDEX cli_attempt ON app.cli_agent_sessions(wid,summary_attempt_at,key);
CREATE INDEX cli_supervision_attempt ON app.cli_agent_supervision_actions(wid,session_key,created_at,legacy_seq);
