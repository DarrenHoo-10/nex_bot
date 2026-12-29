-- Keep the idempotency key after withdrawing the payload. A late retry must
-- never create a replacement for a page the owner removed.
CREATE TABLE app.library_command_receipts (
  wid uuid NOT NULL REFERENCES control.workspace,
  receipt text NOT NULL CHECK(length(receipt)=64),
  request_hash text NOT NULL CHECK(length(request_hash)=64),
  created_at bigint NOT NULL,
  PRIMARY KEY(wid,receipt)
);
CREATE TABLE app.library_command_results (
  wid uuid NOT NULL,
  receipt text NOT NULL,
  ciphertext text NOT NULL,
  PRIMARY KEY(wid,receipt),
  FOREIGN KEY(wid,receipt) REFERENCES app.library_command_receipts
);
CREATE TABLE app.library_command_refs (
  wid uuid NOT NULL,
  receipt text NOT NULL,
  book_id text NOT NULL,
  document_id text NOT NULL,
  PRIMARY KEY(wid,receipt,book_id,document_id),
  FOREIGN KEY(wid,receipt) REFERENCES app.library_command_results ON DELETE CASCADE
);
CREATE INDEX library_command_page ON app.library_command_refs(wid,book_id,document_id,receipt);
DO $$
DECLARE t regclass;
BEGIN
  FOREACH t IN ARRAY ARRAY['app.library_command_receipts','app.library_command_results','app.library_command_refs']::regclass[] LOOP
    PERFORM control.protect(t);
    PERFORM control.guard(t);
  END LOOP;
END $$;
CREATE TRIGGER library_receipt_immutable BEFORE UPDATE OR DELETE ON app.library_command_receipts
  FOR EACH ROW EXECUTE FUNCTION app.immutable();

-- The empty document ID names a book-wide result (list, TOC or link report).
-- No additional client-visible state change is produced by a receipt.
CREATE FUNCTION app.library_forget_command() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE book text; doc text;
BEGIN
  IF TG_TABLE_NAME='library_page_catalog' THEN
    book:=OLD.book_id;
    doc:=OLD.document_id;
  ELSE
    IF TG_OP='UPDATE' AND (OLD.status,OLD.scope,OLD.bot_id) IS NOT DISTINCT FROM (NEW.status,NEW.scope,NEW.bot_id) THEN
      RETURN NULL;
    END IF;
    book:=OLD.id;
  END IF;
  DELETE FROM app.library_command_results r USING app.library_command_refs d
    WHERE r.wid=OLD.wid AND d.wid=OLD.wid AND d.book_id=book
      AND (doc IS NULL OR d.document_id IN ('',doc)) AND r.receipt=d.receipt;
  RETURN NULL;
END $$;
CREATE TRIGGER library_command_drop AFTER DELETE ON app.library_page_catalog
  FOR EACH ROW EXECUTE FUNCTION app.library_forget_command();
CREATE TRIGGER library_command_replace AFTER UPDATE ON app.library_page_catalog
  FOR EACH ROW WHEN (OLD IS DISTINCT FROM NEW) EXECUTE FUNCTION app.library_forget_command();
CREATE TRIGGER library_command_book AFTER DELETE OR UPDATE OF status,scope,bot_id ON app.kb_books
  FOR EACH ROW EXECUTE FUNCTION app.library_forget_command();
