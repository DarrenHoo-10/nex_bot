-- Rotate the due window independently of the bot settings. A blocked
-- retry record or a bot denied during preflight must not pin the first page.
CREATE TABLE app.memory_schedule_cursor (
    wid uuid PRIMARY KEY REFERENCES control.workspace,
    after_bot text NOT NULL
);
SELECT control.protect('app.memory_schedule_cursor'),control.guard('app.memory_schedule_cursor');
CREATE TRIGGER memory_schedule_state AFTER INSERT OR UPDATE OR DELETE ON app.memory_schedule_cursor
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
