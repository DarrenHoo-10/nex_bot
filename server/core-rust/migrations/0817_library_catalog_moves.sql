-- Direct catalog replacement also invalidates both books on a move.
CREATE OR REPLACE FUNCTION app.library_forget_catalog_commands() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE w uuid:=app.current_wid(); docs text[]; books text[]; moved text[];
BEGIN
  IF TG_OP='DELETE' THEN
    SELECT array_agg(document_id),array_agg(DISTINCT book_id) INTO docs,books FROM prior_catalog WHERE wid=w;
  ELSE
    SELECT array_agg(o.document_id),array_agg(DISTINCT o.book_id) INTO docs,books
      FROM prior_catalog o LEFT JOIN new_catalog n USING(wid,document_id)
      WHERE o.wid=w AND o IS DISTINCT FROM n;
    SELECT array_agg(DISTINCT book) INTO moved
      FROM prior_catalog o JOIN new_catalog n USING(wid,document_id),
        LATERAL unnest(ARRAY[o.book_id,n.book_id]) book
      WHERE o.wid=w AND o.book_id IS DISTINCT FROM n.book_id;
  END IF;
  IF docs IS NOT NULL THEN
    DELETE FROM app.library_command_results r WHERE r.wid=w AND r.receipt IN (
      SELECT x.receipt FROM app.library_command_refs x
        WHERE x.wid=w AND x.document_id=ANY(docs)
      UNION ALL
      SELECT x.receipt FROM app.library_command_refs x
        WHERE x.wid=w AND x.document_id='' AND x.book_id=ANY(books)
      UNION ALL
      SELECT x.receipt FROM app.library_command_refs x
        WHERE x.wid=w AND x.book_id=ANY(moved)
    );
  END IF;
  RETURN NULL;
END $$;
