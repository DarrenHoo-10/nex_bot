-- Persist the source key independent of the rebuildable page catalog.
-- A heading or ACL edit can remove that catalog long before a forget.
ALTER TABLE app.library_reading ADD COLUMN source_ref text;
CREATE INDEX library_reading_source ON app.library_reading(wid,source_ref)
  WHERE source_ref IS NOT NULL;

-- Bind pre-upgrade and imported rows before their last known catalog goes
-- away. No need to scan or rewrite every workspace during migration.
CREATE FUNCTION app.library_remember_sources() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  UPDATE app.library_reading r SET source_ref='document:'||o.document_id
    FROM old_pages o, LATERAL jsonb_array_elements(o.meta->'chapters') c
    WHERE o.wid=app.current_wid() AND r.wid=o.wid AND r.chapter_id=c->>'id'
      AND r.source_ref IS NULL;
  RETURN NULL;
END $$;
CREATE TRIGGER library_reading_origin_drop AFTER DELETE ON app.library_page_catalog
  REFERENCING OLD TABLE AS old_pages FOR EACH STATEMENT EXECUTE FUNCTION app.library_remember_sources();
CREATE TRIGGER library_reading_origin_replace AFTER UPDATE ON app.library_page_catalog
  REFERENCING OLD TABLE AS old_pages FOR EACH STATEMENT EXECUTE FUNCTION app.library_remember_sources();
REVOKE EXECUTE ON FUNCTION app.library_remember_sources() FROM PUBLIC;

-- Keep the statement-level source bindings installed by 0811, including
-- installations where D27 is attached later.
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
