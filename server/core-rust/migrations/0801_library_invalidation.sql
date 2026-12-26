-- This runs in the source transaction. Pending work contains only IDs.
CREATE FUNCTION app.library_invalidate() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
  w uuid:=coalesce(NEW.wid,OLD.wid);
  before_row jsonb;
  after_row jsonb;
  source_ref text;
  k text;
  field text;
  changed boolean:=TG_OP<>'UPDATE';
  keep_draft boolean:=false;
BEGIN
  IF app.importing(w) THEN RETURN NULL; END IF;
  before_row:=to_jsonb(OLD);
  after_row:=to_jsonb(NEW);
  k:=coalesce(before_row,after_row)->>TG_ARGV[1];
  IF TG_OP='UPDATE' THEN
    FOREACH field IN ARRAY string_to_array(TG_ARGV[2],',') LOOP
      IF before_row->field IS DISTINCT FROM after_row->field THEN
        changed:=true;
        EXIT;
      END IF;
    END LOOP;
    IF NOT changed THEN RETURN NULL; END IF;
    IF TG_TABLE_NAME='memory_content' THEN
      keep_draft:=starts_with(after_row->>'content',before_row->>'content');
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
      DELETE FROM app.document_chunks WHERE wid=w AND document_id=k;
      IF TG_OP='DELETE' OR after_row->>'status'<>'active' THEN
        DELETE FROM app.kb_links WHERE wid=w AND (from_document_id=k OR to_document_id=k);
        IF TG_OP='DELETE' THEN DELETE FROM app.matter_pages WHERE wid=w AND document_id=k; END IF;
      END IF;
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
    IF TG_OP='DELETE' OR after_row->>'status'<>'active' THEN
      DELETE FROM app.library_work WHERE wid=w AND kind=TG_ARGV[0] AND ref=k;
    ELSE
      INSERT INTO app.library_work(wid,kind,ref) VALUES(w,TG_ARGV[0],k)
      ON CONFLICT(wid,kind,ref) DO UPDATE SET ticket=excluded.ticket,due_at=0,failures=0;
    END IF;
  END IF;
  RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.library_invalidate FROM PUBLIC;

-- Call again from the migration owner after installing D27. The function is
-- idempotent and only binds known tables, never a user-provided identifier.
CREATE FUNCTION control.attach_library_sources() RETURNS void LANGUAGE plpgsql AS $$
DECLARE r record;
BEGIN
  FOR r IN SELECT * FROM (VALUES
    ('assistant_memories','memory','id','content,title,refs_json,status,sensitivity,asserted_by,bot_id',false),
    ('assistant_topics','memory','topic_id','owner,sensitivity,maintainer,role',false),
    ('assistant_topic_evidence','memory','topic_id','topic_id,memory_id',true),
    ('user_topic_access','memory','topic_id','role,principal,topic_id',true),
    ('memory_documents','document','id','status,scope,bot_id,title,source_json,access_level,version,content_hash,book_id',true),
    ('memory_content','document','document_id','content',true),
    ('workspace_memories','note','id','version,status,sensitivity,content_hash,scope,bot_id',true),
    ('message','message','id','deleted_ms,content,role,conversation_id,bot_id',false),
    ('conversation_episodes','episode','id','title,summary,open_items,detail_json,brief,conversation_id,bot_id',false),
    ('conversations','conversation','id','status',false),
    ('bots','bot','id','status',false)
  ) AS s(tbl,kind,key_col,fields,on_insert) LOOP
    IF to_regclass('app.'||r.tbl) IS NOT NULL THEN
      EXECUTE format('CREATE OR REPLACE TRIGGER library_source AFTER UPDATE OR DELETE %s ON app.%I
        FOR EACH ROW EXECUTE FUNCTION app.library_invalidate(%L,%L,%L)',
        CASE WHEN r.on_insert THEN 'OR INSERT' ELSE '' END,r.tbl,r.kind,r.key_col,r.fields);
    END IF;
  END LOOP;
END $$;
REVOKE EXECUTE ON FUNCTION control.attach_library_sources FROM PUBLIC;
SELECT control.attach_library_sources();
