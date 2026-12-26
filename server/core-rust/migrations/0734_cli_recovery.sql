CREATE INDEX cli_recover_entry ON app.cli_agent_outbox(wid,created_at,id)
 WHERE status IN ('claimed','uncertain') AND op_id IS NOT NULL;
CREATE INDEX cli_recover_legacy ON app.cli_agent_ops(wid,created_at,id)
 WHERE status='failed' AND error_code='unknown';
CREATE INDEX cli_queue_request ON app.cli_agent_outbox(wid,session_key,request_id);
CREATE TABLE app.cli_turn_end (
 wid uuid NOT NULL REFERENCES control.workspace,
 session_key text NOT NULL, turn bigint NOT NULL, ended_at bigint NOT NULL,
 PRIMARY KEY(wid,session_key)
);
SELECT control.protect('app.cli_turn_end'),control.guard('app.cli_turn_end');
CREATE TRIGGER cli_state AFTER INSERT OR UPDATE OR DELETE ON app.cli_turn_end
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
