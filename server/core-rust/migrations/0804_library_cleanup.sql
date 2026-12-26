-- Internal derived rows and scheduler bookkeeping never invalidate client state.
-- The book and page changes already cover link recomputation.
DO $$
DECLARE t regclass;
BEGIN
  FOREACH t IN ARRAY ARRAY[
    'app.kb_links','app.library_drafts','app.library_inputs','app.document_chunks',
    'app.document_chunk_vectors','app.matter_state','app.matter_vectors',
    'app.matter_lookups','app.matter_sorting','app.library_work'
  ]::regclass[] LOOP
    EXECUTE format('DROP TRIGGER library_state ON %s',t);
  END LOOP;
END $$;

-- D27 retains its original documents/history on an ordinary soft deletion.
-- Remove all derived D26 state before the catalog or chunks disappear.
CREATE INDEX library_command_doc ON app.library_command_refs(wid,document_id,receipt);
CREATE FUNCTION app.library_forget_document(w uuid, k text, book text) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
  IF w IS DISTINCT FROM app.current_wid() THEN RAISE EXCEPTION 'workspace' USING ERRCODE='42501'; END IF;
  DELETE FROM app.library_reading WHERE wid=w AND chapter_id IN (
    SELECT c->>'id' FROM app.library_page_catalog p,
      LATERAL jsonb_array_elements(p.meta->'chapters') c
      WHERE p.wid=w AND p.document_id=k
    UNION ALL SELECT 'document:'||k
    UNION ALL SELECT left(encode(sha256(convert_to(
      '["wiki-page",'||to_json(book)::text||','||to_json(k)::text||']','UTF8')),'hex'),32)
      WHERE book IS NOT NULL
  );
  DELETE FROM app.matter_pages WHERE wid=w AND document_id=k;
  DELETE FROM app.kb_links WHERE wid=w AND (from_document_id=k OR to_document_id=k);
END $$;

-- This runs in the source transaction. Pending work contains only IDs.
CREATE OR REPLACE FUNCTION app.library_invalidate() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
  w uuid:=coalesce(NEW.wid,OLD.wid);
  before_row jsonb;
  after_row jsonb;
  source_ref text;
  k text;
  field text;
  changed boolean:=TG_OP<>'UPDATE';
  keep_draft boolean:=false;
  active boolean;
  book text;
BEGIN
  IF app.importing(w) THEN RETURN NULL; END IF;
  before_row:=to_jsonb(OLD);
  after_row:=to_jsonb(NEW);
  k:=coalesce(before_row,after_row)->>TG_ARGV[1];
  active:=TG_OP<>'DELETE' AND coalesce(after_row->>'status'='active',false);
  book:=coalesce(before_row->>'book_id',after_row->>'book_id');
  IF TG_TABLE_NAME='memory_content' AND TG_OP<>'DELETE' THEN
    SELECT d.status='active',to_jsonb(d)->>'book_id' INTO active,book
    FROM app.memory_documents d WHERE d.wid=w AND d.id=k;
    active:=coalesce(active,false);
  END IF;
  IF TG_OP='UPDATE' THEN
    FOREACH field IN ARRAY string_to_array(TG_ARGV[2],',') LOOP
      IF before_row->field IS DISTINCT FROM after_row->field THEN
        changed:=true;
        EXIT;
      END IF;
    END LOOP;
    IF NOT changed THEN RETURN NULL; END IF;
    IF TG_TABLE_NAME='memory_content' THEN
      keep_draft:=active AND length(before_row->>'content')>0 AND starts_with(after_row->>'content',before_row->>'content');
    END IF;
  END IF;
  IF TG_OP='UPDATE' AND before_row->>TG_ARGV[1] IS DISTINCT FROM after_row->>TG_ARGV[1] THEN
    DELETE FROM app.library_drafts d USING app.library_inputs i WHERE d.wid=w AND i.wid=w
      AND i.source=TG_ARGV[0]||':'||(after_row->>TG_ARGV[1]) AND i.chapter_id=d.chapter_id;
  END IF;
  source_ref:=TG_ARGV[0]||':'||k;
  IF NOT keep_draft THEN
    DELETE FROM app.library_drafts d USING app.library_inputs i
      WHERE d.wid=w AND i.wid=w AND i.source=source_ref AND i.chapter_id=d.chapter_id;
  END IF;
  IF TG_TABLE_NAME IN ('memory_documents','memory_content','workspace_memories') THEN
    DELETE FROM app.matter_vectors WHERE wid=w AND document_id=k;
    IF TG_TABLE_NAME<>'workspace_memories' THEN
      DELETE FROM app.library_work WHERE wid=w AND kind='backfill' AND ref=k;
      IF NOT active THEN
        PERFORM app.library_forget_document(w,k,book);
      END IF;
      -- ACL changes and zero-chunk documents may have no catalog trigger.
      DELETE FROM app.library_command_results r USING app.library_command_refs x
        WHERE r.wid=w AND x.wid=w AND r.receipt=x.receipt
          AND (x.document_id=k OR (x.document_id='' AND x.book_id=book));
      DELETE FROM app.library_page_catalog WHERE wid=w AND document_id=k;
      DELETE FROM app.document_chunks WHERE wid=w AND document_id=k;
      -- An old abstract is not a source. Never carry it across a retraction.
      -- Direct content retractions can arrive without a metadata update.
      -- A freshly written abstract in the same transaction belongs to the
      -- new edition. A preexisting one must immediately become unreachable.
      IF TG_TABLE_NAME='memory_content' AND TG_OP<>'INSERT' AND NOT keep_draft THEN
        UPDATE app.memory_documents SET summary='' WHERE wid=w AND id=k AND summary<>''
          AND (TG_OP='DELETE' OR xmin<>pg_current_xact_id()::xid);
      END IF;
      IF TG_TABLE_NAME='memory_documents' AND TG_OP='UPDATE' AND
         (after_row->>'status'<>'active' OR before_row->'access_level' IS DISTINCT FROM after_row->'access_level'
          OR before_row->'scope' IS DISTINCT FROM after_row->'scope'
          OR before_row->'bot_id' IS DISTINCT FROM after_row->'bot_id'
          OR (before_row->'content_hash' IS DISTINCT FROM after_row->'content_hash'
              AND before_row->'summary' IS NOT DISTINCT FROM after_row->'summary')) THEN
        UPDATE app.memory_documents SET summary='' WHERE wid=w AND id=k AND summary<>'';
      END IF;
    END IF;
    IF NOT active THEN
      DELETE FROM app.library_work WHERE wid=w AND kind=TG_ARGV[0] AND ref=k;
    ELSE
      INSERT INTO app.library_work(wid,kind,ref) VALUES(w,TG_ARGV[0],k)
      ON CONFLICT(wid,kind,ref) DO UPDATE SET ticket=excluded.ticket,due_at=0,failures=0;
    END IF;
  END IF;
  RETURN NULL;
END $$;

CREATE TABLE app.library_vector_scan(
  wid uuid PRIMARY KEY REFERENCES control.workspace,
  after_id text NOT NULL, finished boolean NOT NULL
);
SELECT control.protect('app.library_vector_scan');
SELECT control.guard('app.library_vector_scan');
CREATE INDEX library_chunk_first ON app.document_chunks(wid,document_id) WHERE chunk_index=0;
