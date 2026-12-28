-- Rebuildable from authorized document versions. Header reads never join bodies.
CREATE TABLE app.library_page_catalog (
  wid uuid NOT NULL REFERENCES control.workspace,
  document_id text NOT NULL,
  book_id text NOT NULL,
  scope text NOT NULL,
  version bigint NOT NULL,
  meta jsonb NOT NULL,
  PRIMARY KEY(wid,document_id)
);
SELECT control.protect('app.library_page_catalog');
SELECT control.guard('app.library_page_catalog');

-- The source invalidation trigger also runs when the document is forgotten or
-- an ACL is revoked. Drop derived previews and unresolved link labels with it.
CREATE FUNCTION app.library_drop_catalog() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  DELETE FROM app.library_page_catalog WHERE wid=OLD.wid AND document_id=OLD.document_id;
  RETURN NULL;
END $$;
CREATE TRIGGER library_forget_catalog AFTER DELETE ON app.document_chunks
 FOR EACH ROW WHEN (OLD.chunk_index=0) EXECUTE FUNCTION app.library_drop_catalog();

CREATE FUNCTION app.library_reset_catalog() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  DELETE FROM app.library_page_catalog WHERE wid=NEW.wid AND document_id=NEW.ref;
  RETURN NULL;
END $$;
CREATE TRIGGER library_reset_catalog AFTER INSERT OR UPDATE OF ticket ON app.library_work
 FOR EACH ROW WHEN (NEW.kind='document') EXECUTE FUNCTION app.library_reset_catalog();

-- D27's memory_content privacy trigger calls this alongside its existing
-- decisions exception. Never suppress a delete, maintenance or later edit.
-- No write authority or client-controlled session flag grants an exemption.
CREATE FUNCTION app.library_automatic_content(w uuid, doc text)
RETURNS boolean LANGUAGE plpgsql STABLE AS $$
BEGIN
  IF w IS DISTINCT FROM app.current_wid() THEN RETURN false; END IF;
  RETURN EXISTS(
    SELECT FROM app.memory_documents d
    JOIN app.matter_pages m ON (m.wid,m.document_id)=(d.wid,d.id)
    WHERE d.wid=w AND d.id=doc AND d.status='active' AND d.scope='workspace'
      AND (d.source_json::jsonb->>'actor')='nexagent-matters'
      AND d.version>m.auto_version
      AND NOT EXISTS(SELECT FROM app.memory_document_versions v
        WHERE (v.wid,v.document_id,v.version)=(d.wid,d.id,d.version))
  );
END $$;
