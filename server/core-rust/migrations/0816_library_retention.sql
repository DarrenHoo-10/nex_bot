-- The D27 body is the only evidence that deletion is reversible.
-- No copy of it or of its summary is stored in D26.
CREATE FUNCTION app.library_retained_documents(w uuid, ids text[])
RETURNS text[] LANGUAGE plpgsql STABLE SECURITY INVOKER SET search_path=pg_catalog AS $$
BEGIN
  IF w IS DISTINCT FROM app.current_wid() OR to_regclass('app.memory_documents') IS NULL
     OR to_regclass('app.memory_content') IS NULL THEN
    RETURN '{}'::text[];
  END IF;
  RETURN ARRAY(
    SELECT d.id FROM unnest(ids) k
      JOIN app.memory_documents d ON d.wid=w AND d.id=k
      JOIN app.memory_content c ON (c.wid,c.document_id)=(d.wid,d.id)
      WHERE d.status='deleted' AND octet_length(c.content)>0
  );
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
  restorable text[];
  purged text[];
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
             AND EXISTS(SELECT FROM app.memory_content c WHERE c.wid=d.wid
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

    -- A soft deletion hides all projections immediately, but the source
    -- still owns its summary and matter (including aliases). Re-evaluate
    -- on every later body change, including a purge of a deleted document.
    IF cardinality(retired)>0 THEN
      restorable:=app.library_retained_documents(w,retired);
      purged:=ARRAY(SELECT unnest(retired) EXCEPT SELECT unnest(restorable));
      erase_summary:=ARRAY(SELECT unnest(erase_summary) EXCEPT SELECT unnest(restorable));
    END IF;

    IF cardinality(purged)>0 THEN
      DELETE FROM app.library_reading r USING unnest(purged) k
        WHERE r.wid=w AND r.source_ref='document:'||k;
      -- Collect both legacy and wiki chapter keys before removing the catalog.
      DELETE FROM app.library_reading r WHERE r.wid=w AND r.chapter_id IN (
        SELECT c->>'id' FROM app.library_page_catalog p JOIN unnest(purged) k ON p.document_id=k,
          LATERAL jsonb_array_elements(p.meta->'chapters') c WHERE p.wid=w
        UNION ALL SELECT 'document:'||k FROM unnest(purged) k
        UNION ALL SELECT left(encode(sha256(convert_to(
          '["wiki-page",'||to_json(coalesce(old_book,new_book))::text||','||to_json(k)::text||']','UTF8')),'hex'),32)
          FROM unnest(book_ids,previous_books,books) x(k,old_book,new_book)
          WHERE coalesce(old_book,new_book) IS NOT NULL AND k=ANY(purged)
      );
      DELETE FROM app.matter_pages p USING unnest(purged) k WHERE p.wid=w AND p.document_id=k;
    END IF;
    IF cardinality(retired)>0 THEN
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

    -- A D27 restore may revive the last page of a book. Only restore
    -- the same parent on a real deleted -> active transition with a body.
    IF TG_TABLE_NAME='memory_documents' AND TG_OP='UPDATE' AND cardinality(live)>0
       AND to_regclass('app.memory_content') IS NOT NULL THEN
      WITH reopened AS (
        SELECT to_jsonb(n)->>'book_id' book,min(n.id) page
          FROM lib_before o JOIN lib_after n USING(wid,id)
          JOIN app.memory_content c ON (c.wid,c.document_id)=(n.wid,n.id)
          WHERE n.wid=w AND o.status='deleted' AND n.status='active'
            AND to_jsonb(n)->>'book_id'=to_jsonb(o)->>'book_id'
            AND octet_length(c.content)>0
          GROUP BY 1
      )
      UPDATE app.kb_books b SET status='active',version=version+1,
             index_document_id=coalesce(b.index_document_id,r.page)
        FROM reopened r WHERE b.wid=w AND b.id=r.book AND b.status='deleted';
    END IF;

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
