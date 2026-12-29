-- Re-project live metadata on replay. No argument, response, material,
-- bearer code or field value is ever stored in this table.
CREATE TABLE app.vault_cli_receipts(
    wid uuid REFERENCES control.workspace, receipt text, session_key text NOT NULL, generation uuid NOT NULL,
    operation text NOT NULL, target text, version bigint, wait_until bigint, PRIMARY KEY(wid,receipt)
);
CREATE INDEX vault_cli_wait ON app.vault_cli_receipts(wid,target,session_key) WHERE wait_until IS NOT NULL;
SELECT control.protect('app.vault_cli_receipts'),control.guard('app.vault_cli_receipts');
CREATE TRIGGER vault_cli_immutable BEFORE UPDATE OR DELETE ON app.vault_cli_receipts
    FOR EACH ROW EXECUTE FUNCTION app.immutable();
