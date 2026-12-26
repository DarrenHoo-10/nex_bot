-- D27 may be installed before or after D26. Replace the old row bindings
-- without changing the checksums of migrations already applied to a workspace.
-- Keep only identifiers in the queue. Retire sensitive derived data and
-- rotate the live ticket in the source transaction, before any late receipt.
CREATE FUNCTION app.library_invalidate_batch() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
  w uuid := app.current_wid();
  family text := TG_ARGV[0];
  key_col text := TG_ARGV[1];
  fields text := TG_ARGV[2];
  ids text[];
  live text[];
  retired text[];
  keep text[];
  erase_summary text[];
  books text[];
  book_ids text[];
  previous_books text[];
BEGIN
  IF app.importing(w) THEN RETURN NULL; END IF;

  -- The attachment function quotes the column list from a fixed allowlist.
  -- Compare multisets so changing a topic membership retires both keys,
  -- even when several rows have the same topic_id. Ignore unrelated edits.
  IF TG_TABLE_NAME='memory_content' AND TG_OP='UPDATE' THEN
    -- Body edits are keyed uniquely. Compare each pair once and carry
    -- forward only a genuine append to a nonempty prior edition.
    SELECT array_agg(document_id ORDER BY document_id),
           array_agg(document_id) FILTER (WHERE o.content<>'' AND starts_with(n.content,o.content))
      INTO ids,keep FROM lib_before o FULL JOIN lib_after n USING(wid,document_id)
      WHERE wid=w AND o.content IS DISTINCT FROM n.content;
  ELSIF TG_OP='UPDATE' THEN
    EXECUTE format('
      WITH prior AS (SELECT %1$I AS k %2$s FROM lib_before WHERE wid=$1),
           latest AS (SELECT %1$I AS k %2$s FROM lib_after WHERE wid=$1)
      SELECT array_agg(DISTINCT k ORDER BY k) FROM (
        (TABLE prior EXCEPT ALL TABLE latest)
        UNION ALL
        (TABLE latest EXCEPT ALL TABLE prior)
      ) changed',key_col,fields) INTO ids USING w;
  ELSIF TG_OP='INSERT' THEN
    EXECUTE format('SELECT array_agg(DISTINCT %1$I ORDER BY %1$I) FROM lib_after WHERE wid=$1',key_col)
      INTO ids USING w;
  ELSE
    EXECUTE format('SELECT array_agg(DISTINCT %1$I ORDER BY %1$I) FROM lib_before WHERE wid=$1',key_col)
      INTO ids USING w;
  END IF;
  IF ids IS NULL THEN RETURN NULL; END IF;

  IF TG_TABLE_NAME='memory_content' THEN
    SELECT array_agg(d.id) FILTER (WHERE TG_OP<>'DELETE' AND d.status='active'),
           array_agg(d.id ORDER BY d.id),array_agg(to_jsonb(d)->>'book_id' ORDER BY d.id)
      INTO live,book_ids,books
      FROM app.memory_documents d WHERE d.wid=w AND d.id=ANY(ids);
    IF keep IS NOT NULL THEN
      keep:=ARRAY(SELECT unnest(keep) INTERSECT SELECT unnest(live));
    END IF;
  ELSIF family IN ('document','note') AND TG_OP<>'DELETE' THEN
    SELECT array_agg(n.id) INTO live FROM lib_after n JOIN unnest(ids) k ON n.id=k
      WHERE n.wid=w AND n.status='active';
  END IF;

  DELETE FROM app.library_drafts d USING app.library_inputs i, unnest(ids) k
    WHERE d.wid=w AND i.wid=w AND i.source=family||':'||k AND d.chapter_id=i.chapter_id
      AND NOT (k=ANY(coalesce(keep,'{}')));
  IF family NOT IN ('document','note') THEN RETURN NULL; END IF;

  DELETE FROM app.matter_vectors v USING unnest(ids) k
    WHERE v.wid=w AND v.document_id=k;
  retired := ARRAY(SELECT unnest(ids) EXCEPT SELECT unnest(live));

  IF family='document' THEN
    IF TG_TABLE_NAME='memory_documents' THEN
      book_ids:=ids;
      IF TG_OP<>'INSERT' THEN
        SELECT array_agg(to_jsonb(o)->>'book_id' ORDER BY k) INTO previous_books
          FROM unnest(ids) k LEFT JOIN lib_before o ON o.wid=w AND o.id=k;
      END IF;
      IF TG_OP<>'DELETE' THEN
        SELECT array_agg(to_jsonb(n)->>'book_id' ORDER BY k) INTO books
          FROM unnest(ids) k LEFT JOIN lib_after n ON n.wid=w AND n.id=k;
      END IF;
      IF TG_OP='UPDATE' THEN
        WITH edits AS MATERIALIZED (
          SELECT n.id, to_jsonb(o) AS prev, to_jsonb(n) AS curr
          FROM lib_before o JOIN lib_after n USING(wid,id) JOIN unnest(ids) k ON k=n.id
          WHERE n.wid=w AND n.summary<>''
        )
        SELECT array_agg(id) INTO erase_summary FROM edits WHERE
          curr->>'status'<>'active' OR prev->'access_level' IS DISTINCT FROM curr->'access_level'
          OR prev->'scope' IS DISTINCT FROM curr->'scope'
          OR prev->'bot_id' IS DISTINCT FROM curr->'bot_id'
          OR (prev->'content_hash' IS DISTINCT FROM curr->'content_hash'
              AND prev->'summary' IS NOT DISTINCT FROM curr->'summary');
      END IF;
    ELSIF TG_OP<>'INSERT' THEN
      erase_summary := ARRAY(SELECT unnest(ids) EXCEPT SELECT unnest(keep));
    END IF;

    IF cardinality(retired)>0 THEN
      -- Collect both legacy and wiki chapter keys before removing the catalog.
      DELETE FROM app.library_reading r WHERE r.wid=w AND r.chapter_id IN (
        SELECT c->>'id' FROM app.library_page_catalog p JOIN unnest(retired) k ON p.document_id=k,
          LATERAL jsonb_array_elements(p.meta->'chapters') c WHERE p.wid=w
        UNION ALL SELECT 'document:'||k FROM unnest(retired) k
        UNION ALL SELECT left(encode(sha256(convert_to(
          '["wiki-page",'||to_json(coalesce(old_book,new_book))::text||','||to_json(k)::text||']','UTF8')),'hex'),32)
          FROM unnest(book_ids,previous_books,books) x(k,old_book,new_book)
          WHERE coalesce(old_book,new_book) IS NOT NULL AND k=ANY(retired)
      );
      DELETE FROM app.matter_pages p USING unnest(retired) k WHERE p.wid=w AND p.document_id=k;
      DELETE FROM app.kb_links WHERE wid=w
        AND (from_document_id=ANY(retired) OR to_document_id=ANY(retired));
    END IF;

    -- Include pages with no catalog and both books on a move. Never scan
    -- every receipt for the same book once per changed page.
    DELETE FROM app.library_command_results r WHERE r.wid=w AND r.receipt IN (
      SELECT x.receipt FROM app.library_command_refs x JOIN unnest(ids) k ON x.document_id=k WHERE x.wid=w
      UNION ALL
      SELECT x.receipt FROM app.library_command_refs x
        WHERE x.wid=w AND x.document_id='' AND x.book_id IN (
          SELECT unnest(previous_books) UNION SELECT unnest(books))
    );
    DELETE FROM app.library_work j USING unnest(ids) k WHERE j.wid=w AND j.kind='backfill' AND j.ref=k;
    DELETE FROM app.library_page_catalog p USING unnest(ids) k WHERE p.wid=w AND p.document_id=k;
    DELETE FROM app.document_chunks c USING unnest(ids) k WHERE c.wid=w AND c.document_id=k;

    -- Summary-only writes do not enter the watched field set. Preserve a
    -- fresh abstract written alongside an edit, except on content deletion.
    IF cardinality(erase_summary)>0 THEN
      UPDATE app.memory_documents d SET summary='' FROM unnest(erase_summary) k
        WHERE d.wid=w AND d.id=k AND d.summary<>''
          AND (TG_TABLE_NAME='memory_documents' OR TG_OP='DELETE' OR d.xmin<>pg_current_xact_id()::xid);
    END IF;
  END IF;
  IF cardinality(retired)>0 THEN
    DELETE FROM app.library_work j USING unnest(retired) k WHERE j.wid=w AND j.kind=family AND j.ref=k;
  END IF;
  IF cardinality(live)>0 THEN
    INSERT INTO app.library_work(wid,kind,ref) SELECT w,family,k FROM unnest(live) k ORDER BY k
      ON CONFLICT(wid,kind,ref) DO UPDATE SET ticket=excluded.ticket,due_at=0,failures=0;
  END IF;
  RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.library_invalidate_batch FROM PUBLIC;

CREATE OR REPLACE FUNCTION control.attach_library_sources() RETURNS void LANGUAGE plpgsql AS $$
DECLARE r record; cols text; t regclass; op text; aliases text;
BEGIN
  FOR r IN SELECT * FROM (VALUES
    ('assistant_memories','memory','id','content,title,refs_json,status,sensitivity,asserted_by,bot_id',false),
    ('assistant_topics','memory','topic_id','owner,sensitivity,maintainer,role',false),
    ('assistant_topic_evidence','memory','topic_id','memory_id',true),
    ('user_topic_access','memory','topic_id','role,principal',true),
    ('memory_documents','document','id','status,scope,bot_id,title,source_json,access_level,version,content_hash,book_id,page_slug,page_order,owner_user_id,workspace_id',true),
    ('memory_content','document','document_id','content',true),
    ('workspace_memories','note','id','title,content,tags_json,version,status,sensitivity,content_hash,scope,bot_id,project_key,source_ref,owner_user_id,workspace_id',true),
    ('message','message','id','deleted_ms,content,role,conversation_id,bot_id',false),
    ('conversation_episodes','episode','id','title,summary,open_items,detail_json,brief,conversation_id,bot_id',false),
    ('conversations','conversation','id','status',false),
    ('bots','bot','id','status',false)
  ) AS s(tbl,kind,key_col,fields,on_insert) LOOP
    t:=to_regclass('app.'||r.tbl);
    IF t IS NULL THEN CONTINUE; END IF;
    SELECT coalesce(string_agg(format(',%I',attname),'' ORDER BY attnum),'') INTO cols
      FROM pg_attribute WHERE attrelid=t AND NOT attisdropped AND attname=ANY(string_to_array(r.fields,','));
    EXECUTE format('DROP TRIGGER IF EXISTS library_source ON %s',t);
    FOREACH op IN ARRAY ARRAY['update','delete','insert'] LOOP
      IF op='insert' AND NOT r.on_insert THEN CONTINUE; END IF;
      aliases:=CASE op WHEN 'update' THEN 'OLD TABLE AS lib_before NEW TABLE AS lib_after'
                       WHEN 'delete' THEN 'OLD TABLE AS lib_before' ELSE 'NEW TABLE AS lib_after' END;
      EXECUTE format('CREATE OR REPLACE TRIGGER library_source_%s AFTER %s ON %s REFERENCING %s
         FOR EACH STATEMENT EXECUTE FUNCTION app.library_invalidate_batch(%L,%L,%L)',
         op,op,t,aliases,r.kind,r.key_col,cols);
    END LOOP;
  END LOOP;
END $$;
SELECT control.attach_library_sources();
DROP FUNCTION app.library_invalidate();

-- These secondary triggers run for callers outside source invalidation too.
-- Keep their original contracts without re-entering DML once per page.
DROP TRIGGER library_forget_catalog ON app.document_chunks;
DROP FUNCTION app.library_drop_catalog();
CREATE FUNCTION app.library_drop_catalog_batch() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS(SELECT FROM lost WHERE chunk_index=0) THEN RETURN NULL; END IF;
  -- D27 can remove chunks inside its document withdrawal row trigger.
  -- The pending source statement still needs these chapter IDs to remove
  -- reading history. It removes the catalog itself in the same statement.
  IF pg_trigger_depth()>1 AND to_regclass('app.memory_documents') IS NOT NULL THEN
    IF NOT EXISTS (
      SELECT FROM lost l LEFT JOIN app.memory_documents d ON d.wid=l.wid AND d.id=l.document_id
      WHERE l.chunk_index=0 AND d.status IS DISTINCT FROM 'deleted'
    ) THEN RETURN NULL; END IF;
  END IF;
  DELETE FROM app.library_page_catalog p USING lost l
    WHERE p.wid=l.wid AND p.document_id=l.document_id AND l.chunk_index=0;
  RETURN NULL;
END $$;
CREATE TRIGGER library_forget_catalog AFTER DELETE ON app.document_chunks
  REFERENCING OLD TABLE AS lost FOR EACH STATEMENT EXECUTE FUNCTION app.library_drop_catalog_batch();

DROP TRIGGER library_reset_catalog ON app.library_work;
DROP FUNCTION app.library_reset_catalog();
CREATE FUNCTION app.library_reset_catalog_batch() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS(SELECT FROM jobs WHERE kind='document') THEN RETURN NULL; END IF;
  IF TG_OP='INSERT' THEN
    DELETE FROM app.library_page_catalog p USING jobs j
      WHERE j.kind='document' AND p.wid=j.wid AND p.document_id=j.ref;
  ELSE
    DELETE FROM app.library_page_catalog p USING jobs j,prior_jobs o
      WHERE j.kind='document' AND p.wid=j.wid AND p.document_id=j.ref
        AND (j.wid,j.kind,j.ref)=(o.wid,o.kind,o.ref) AND j.ticket<>o.ticket;
  END IF;
  RETURN NULL;
END $$;
CREATE TRIGGER library_reset_catalog_insert AFTER INSERT ON app.library_work
  REFERENCING NEW TABLE AS jobs FOR EACH STATEMENT EXECUTE FUNCTION app.library_reset_catalog_batch();
CREATE TRIGGER library_reset_catalog_update AFTER UPDATE ON app.library_work
  REFERENCING OLD TABLE AS prior_jobs NEW TABLE AS jobs
  FOR EACH STATEMENT EXECUTE FUNCTION app.library_reset_catalog_batch();

DROP TRIGGER library_command_drop ON app.library_page_catalog;
DROP TRIGGER library_command_replace ON app.library_page_catalog;
CREATE FUNCTION app.library_forget_catalog_commands() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE w uuid:=app.current_wid(); docs text[]; books text[];
BEGIN
  IF TG_OP='DELETE' THEN
    SELECT array_agg(document_id),array_agg(DISTINCT book_id) INTO docs,books FROM prior_catalog WHERE wid=w;
  ELSE
    SELECT array_agg(o.document_id),array_agg(DISTINCT o.book_id) INTO docs,books
      FROM prior_catalog o LEFT JOIN new_catalog n USING(wid,document_id)
      WHERE o.wid=w AND o IS DISTINCT FROM n;
  END IF;
  IF docs IS NOT NULL THEN
    DELETE FROM app.library_command_results r WHERE r.wid=w AND r.receipt IN (
      SELECT x.receipt FROM app.library_command_refs x
        WHERE x.wid=w AND x.document_id=ANY(docs)
      UNION ALL
      SELECT x.receipt FROM app.library_command_refs x
        WHERE x.wid=w AND x.document_id='' AND x.book_id=ANY(books)
    );
  END IF;
  RETURN NULL;
END $$;
CREATE TRIGGER library_command_drop AFTER DELETE ON app.library_page_catalog
  REFERENCING OLD TABLE AS prior_catalog FOR EACH STATEMENT EXECUTE FUNCTION app.library_forget_catalog_commands();
CREATE TRIGGER library_command_replace AFTER UPDATE ON app.library_page_catalog
  REFERENCING OLD TABLE AS prior_catalog NEW TABLE AS new_catalog
  FOR EACH STATEMENT EXECUTE FUNCTION app.library_forget_catalog_commands();

-- A state event is coalesced per transaction by app.emit. Emit once for
-- a nonempty deletion, with the same import exclusion as app.state_event.
CREATE FUNCTION app.library_deleted_state() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE w uuid:=app.current_wid();
BEGIN
  IF EXISTS(SELECT FROM removed_rows) AND NOT app.importing(w) THEN
    PERFORM app.emit(w,'state',floor(extract(epoch FROM clock_timestamp())*1000)::bigint);
  END IF;
  RETURN NULL;
END $$;
DO $$
DECLARE t regclass;
BEGIN
  FOREACH t IN ARRAY ARRAY['app.library_reading','app.matter_pages']::regclass[] LOOP
    EXECUTE format('CREATE OR REPLACE TRIGGER library_state AFTER INSERT OR UPDATE ON %s
      FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
    EXECUTE format('CREATE TRIGGER library_deleted AFTER DELETE ON %s REFERENCING OLD TABLE AS removed_rows
      FOR EACH STATEMENT EXECUTE FUNCTION app.library_deleted_state()',t);
  END LOOP;
END $$;
