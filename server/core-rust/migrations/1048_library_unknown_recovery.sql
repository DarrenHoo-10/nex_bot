-- Immutable audit for bounded automatic recovery of local, side-effect-free
-- uncertain matters requests. Keeps only request and cursor identifiers,
-- never prompt, turn, document, or model reply content.
CREATE TABLE app.library_recoveries (
  wid uuid NOT NULL REFERENCES control.workspace,
  request_key text NOT NULL CHECK(length(request_key)=64),
  started_at bigint NOT NULL CHECK(started_at>0),
  cursor_digest text NOT NULL CHECK(length(cursor_digest)=64),
  kind text NOT NULL CHECK(kind IN ('matters')),
  model_status text NOT NULL CHECK(model_status IN ('sending','unknown')),
  recovered_at bigint NOT NULL,
  PRIMARY KEY(wid, request_key, started_at)
);
CREATE INDEX library_recoveries_cursor
  ON app.library_recoveries(wid, kind, cursor_digest);
SELECT control.protect('app.library_recoveries');
SELECT control.guard('app.library_recoveries');
CREATE TRIGGER library_recoveries_immutable BEFORE UPDATE OR DELETE ON app.library_recoveries
  FOR EACH ROW EXECUTE FUNCTION app.immutable();
