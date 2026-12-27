CREATE TABLE app.cli_turn_wait (
 wid uuid NOT NULL REFERENCES control.workspace,
 session_key text NOT NULL,
 socket uuid NOT NULL,
 turn bigint,
 PRIMARY KEY(wid,session_key)
);
SELECT control.protect('app.cli_turn_wait'),control.guard('app.cli_turn_wait');
CREATE TRIGGER cli_state AFTER INSERT OR UPDATE OR DELETE ON app.cli_turn_wait
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE INDEX cli_pending_card ON app.cli_agent_requests(wid,session_key,expires_at)
 WHERE status='pending';
