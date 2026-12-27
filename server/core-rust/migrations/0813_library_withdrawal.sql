-- Extract old chapter IDs once. The transition table has no statistics,
-- so do not let a nested loop expand the same JSON for every reading row.
CREATE OR REPLACE FUNCTION app.library_remember_sources() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE w uuid:=app.current_wid(); chapters text[]; docs text[];
BEGIN
  SELECT array_agg(c->>'id'),array_agg(o.document_id) INTO chapters,docs
    FROM old_pages o,LATERAL jsonb_array_elements(o.meta->'chapters') c
    WHERE o.wid=w;
  IF chapters IS NOT NULL THEN
    UPDATE app.library_reading r SET source_ref='document:'||k.doc
      FROM unnest(chapters,docs) k(ch,doc)
      WHERE r.wid=w AND r.chapter_id=k.ch AND r.source_ref IS NULL;
  END IF;
  RETURN NULL;
END $$;

-- A nested D27 cleanup may remove chunks for mixed states. Only active
-- pages can lose their catalog before the outer statement consumes it.
CREATE OR REPLACE FUNCTION app.library_drop_catalog_batch() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS(SELECT FROM lost WHERE chunk_index=0) THEN RETURN NULL; END IF;
  IF pg_trigger_depth()>1 AND to_regclass('app.memory_documents') IS NOT NULL THEN
    DELETE FROM app.library_page_catalog p USING lost l, app.memory_documents d
      WHERE (p.wid,p.document_id)=(l.wid,l.document_id) AND l.chunk_index=0
        AND (d.wid,d.id)=(l.wid,l.document_id) AND d.status='active';
  ELSE
    DELETE FROM app.library_page_catalog p USING lost l
      WHERE (p.wid,p.document_id)=(l.wid,l.document_id) AND l.chunk_index=0;
  END IF;
  RETURN NULL;
END $$;

-- A deleted matter still reserves its name for automatic writers. The
-- title and slug stay in D27. Never copy them into this marker. Removal of
-- the body or the source row destroys even the marker and never creates one.
CREATE FUNCTION app.library_retire_matters(w uuid, ids text[], reserve_names boolean)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE reserved text[];
BEGIN
  IF w IS DISTINCT FROM app.current_wid() THEN RAISE EXCEPTION 'workspace' USING ERRCODE='42501'; END IF;
  IF reserve_names AND to_regclass('app.memory_documents') IS NOT NULL THEN
    SELECT array_agg(d.id) INTO reserved FROM app.memory_documents d
      WHERE d.wid=w AND d.id=ANY(ids) AND d.status='deleted';
    IF reserved IS NOT NULL THEN
      UPDATE app.matter_pages p SET aliases_json='[]',open='',ongoing=false,
        concluded_at=0,turns_json='[]',absorbed_json='[]',auto_version=0,edits_json='{}',updated_at=0
        FROM unnest(reserved) k WHERE p.wid=w AND p.document_id=k
        AND (aliases_json,open,ongoing,concluded_at,turns_json,absorbed_json,auto_version,edits_json,updated_at)
          IS DISTINCT FROM ('[]','',false,0,'[]','[]',0,'{}',0);
      ids:=ARRAY(SELECT unnest(ids) EXCEPT SELECT unnest(reserved));
    END IF;
  END IF;
  IF cardinality(ids)>0 THEN
    DELETE FROM app.matter_pages p USING unnest(ids) k WHERE p.wid=w AND p.document_id=k;
  END IF;
END $$;

CREATE OR REPLACE FUNCTION app.library_invalidate_batch() RETURNS trigger LANGUAGE plpgsql AS $$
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
  moved_books text[];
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
    SELECT array_agg(d.id) FILTER (WHERE TG_OP<>'DELETE' AND d.status='active'
           AND EXISTS (SELECT FROM app.memory_content c WHERE c.wid=w
             AND c.document_id=d.id AND octet_length(c.content)>0)),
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
  IF family='memory' AND TG_TABLE_NAME IN ('assistant_memories','assistant_topics') THEN
    IF TG_OP='DELETE' THEN
      retired:=ids;
    ELSIF TG_TABLE_NAME='assistant_memories' AND TG_OP='UPDATE' THEN
      SELECT array_agg(id) INTO retired FROM lib_after
        WHERE wid=w AND id=ANY(ids) AND (status<>'active' OR octet_length(content)=0);
    END IF;
    IF cardinality(retired)>0 THEN
      DELETE FROM app.library_reading r USING unnest(retired) k
        WHERE r.wid=w AND r.source_ref='memory:'||k;
      -- Legacy rows predate source_ref. They can use the raw memory key
      -- or the chapter key derived from it.
      DELETE FROM app.library_reading r WHERE r.wid=w AND r.chapter_id IN (
        SELECT 'memory:'||k FROM unnest(retired) k
        UNION ALL SELECT left(encode(sha256(convert_to(
          '["chapter",'||to_json('memory:'||k)::text||']','UTF8')),'hex'),32) FROM unnest(retired) k
      );
    END IF;
  END IF;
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
        SELECT array_agg(DISTINCT book) INTO moved_books
          FROM unnest(previous_books,books) AS m(src,dst),
               LATERAL unnest(ARRAY[m.src,m.dst]) book
          WHERE src IS DISTINCT FROM dst AND book IS NOT NULL;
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
    ELSIF TG_OP='UPDATE' THEN
      -- D27 may publish the new digest and abstract immediately before
      -- replacing a body. A same-transaction title change proves nothing.
      SELECT array_agg(n.document_id) INTO erase_summary
        FROM lib_after n JOIN app.memory_documents d ON d.wid=n.wid AND d.id=n.document_id
        WHERE n.wid=w AND n.document_id=ANY(ids)
          AND NOT (n.document_id=ANY(coalesce(keep,'{}'))) AND d.summary<>''
          AND (coalesce(n.content,'')='' OR d.status IS DISTINCT FROM 'active'
            OR to_jsonb(d)->>'content_hash' IS DISTINCT FROM encode(sha256(convert_to(n.content,'UTF8')),'hex'));
    ELSIF TG_OP='DELETE' THEN
      erase_summary := ids;
    END IF;

    IF cardinality(retired)>0 THEN
      IF to_regclass('app.library_actions') IS NOT NULL THEN
        DELETE FROM app.library_actions WHERE wid=w AND documents && retired;
      END IF;
      DELETE FROM app.library_reading r USING unnest(retired) k
        WHERE r.wid=w AND r.source_ref='document:'||k;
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
      PERFORM app.library_retire_matters(w,retired,TG_TABLE_NAME='memory_documents' AND TG_OP='UPDATE');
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
      UNION ALL
      SELECT x.receipt FROM app.library_command_refs x
        WHERE x.wid=w AND x.book_id=ANY(moved_books)
    );
    DELETE FROM app.library_work j USING unnest(ids) k WHERE j.wid=w AND j.kind='backfill' AND j.ref=k;
    DELETE FROM app.library_page_catalog p USING unnest(ids) k WHERE p.wid=w AND p.document_id=k;
    DELETE FROM app.document_chunks c USING unnest(ids) k WHERE c.wid=w AND c.document_id=k;

    -- Summary-only writes do not enter the watched field set. Preserve a
    -- fresh abstract written alongside an edit, except on content deletion.
    IF cardinality(erase_summary)>0 THEN
      UPDATE app.memory_documents d SET summary='' FROM unnest(erase_summary) k
        WHERE d.wid=w AND d.id=k AND d.summary<>'';
    END IF;
  END IF;
  IF family='note' AND cardinality(retired)>0 THEN
    DELETE FROM app.library_reading r USING unnest(retired) k
      WHERE r.wid=w AND r.source_ref='note:'||k;
    DELETE FROM app.library_reading r WHERE r.wid=w AND r.chapter_id IN (
      SELECT 'note:'||k FROM unnest(retired) k
      UNION ALL SELECT left(encode(sha256(convert_to(
        '["chapter",'||to_json('note:'||k)::text||']','UTF8')),'hex'),32) FROM unnest(retired) k
    );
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
