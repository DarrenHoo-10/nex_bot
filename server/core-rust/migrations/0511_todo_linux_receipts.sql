CREATE TABLE app.todo_linux_receipts(
    wid uuid REFERENCES control.workspace, receipt text, session_key text NOT NULL,
    generation uuid NOT NULL, expires_at bigint NOT NULL, PRIMARY KEY(wid,receipt)
);
SELECT control.protect('app.todo_linux_receipts'),control.guard('app.todo_linux_receipts');
CREATE TRIGGER todo_linux_immutable BEFORE UPDATE OR DELETE ON app.todo_linux_receipts
    FOR EACH ROW EXECUTE FUNCTION app.immutable();
