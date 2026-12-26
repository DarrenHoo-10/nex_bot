-- D24 owns the request digest. Store only the safe result of this
-- command, never the title, note text, query, model response or credentials.
CREATE TABLE app.memory_device_results (
    wid uuid NOT NULL REFERENCES control.workspace,
    receipt text NOT NULL,
    device_id text NOT NULL,
    session_digest text NOT NULL,
    command text NOT NULL,
    result jsonb NOT NULL,
    PRIMARY KEY (wid,receipt)
);
SELECT control.protect('app.memory_device_results'),control.guard('app.memory_device_results');
CREATE TRIGGER memory_result_state AFTER INSERT ON app.memory_device_results FOR EACH ROW EXECUTE FUNCTION app.state_event();
