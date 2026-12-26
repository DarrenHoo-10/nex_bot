-- A pre-cutover missing-only cursor cannot certify a full comparison.
-- A NULL checked count identifies those cursors without touching scoped rows.
ALTER TABLE app.library_vector_scan
  ADD COLUMN checked bigint,
  ADD COLUMN written bigint NOT NULL DEFAULT 0,
  ADD COLUMN deleted bigint NOT NULL DEFAULT 0,
  ADD COLUMN missing bigint NOT NULL DEFAULT 0,
  ADD COLUMN changed bigint NOT NULL DEFAULT 0,
  ADD COLUMN extra bigint NOT NULL DEFAULT 0,
  ADD COLUMN queued bigint NOT NULL DEFAULT 0;

-- Match D27's byte-order cursor even in databases with a locale collation.
CREATE INDEX library_scan_catalog ON app.library_page_catalog(wid,document_id COLLATE "C");
CREATE INDEX library_scan_chunks ON app.document_chunks(wid,document_id COLLATE "C");
CREATE INDEX library_scan_pieces ON app.matter_vectors(wid,document_id COLLATE "C");

-- Completion of the comparison and durable queueing, not a model receipt.
CREATE TABLE app.library_index_audit (
  wid uuid PRIMARY KEY REFERENCES control.workspace,
  checked bigint NOT NULL,
  written bigint NOT NULL,
  deleted bigint NOT NULL,
  missing bigint NOT NULL,
  changed bigint NOT NULL,
  extra bigint NOT NULL,
  queued bigint NOT NULL
);
SELECT control.protect('app.library_index_audit');
SELECT control.guard('app.library_index_audit');
CREATE TRIGGER library_index_audit_immutable BEFORE UPDATE OR DELETE ON app.library_index_audit
  FOR EACH ROW EXECUTE FUNCTION app.immutable();
