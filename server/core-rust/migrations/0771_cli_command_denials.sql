-- Only explicit refusals survive the card. Never reserve a mutation while
-- approval is pending. Neither command arguments nor card content is stored.
CREATE TABLE app.cli_command_denials (
 wid uuid NOT NULL REFERENCES control.workspace,
 event_key text NOT NULL,
 request_hash bytea NOT NULL CHECK(octet_length(request_hash)=32),
 denied_at bigint NOT NULL,
 PRIMARY KEY(wid,event_key)
);
SELECT control.protect('app.cli_command_denials'),control.guard('app.cli_command_denials');
CREATE TRIGGER cli_denial_state AFTER INSERT OR UPDATE OR DELETE ON app.cli_command_denials
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
