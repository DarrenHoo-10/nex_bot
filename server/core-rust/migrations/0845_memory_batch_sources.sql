-- D26 moves and retires many pages in one operation. Keep D27's
-- secondary writes set-based as well, including when a trigger in D26
-- clears summaries without changing the underlying text.
CREATE FUNCTION app.memory_batch_posting() RETURNS trigger LANGUAGE plpgsql
 SET enable_seqscan=off AS $$
DECLARE w uuid:=app.current_wid(); family text:=TG_ARGV[0]; ids text[];
BEGIN
 IF TG_OP<>'INSERT' THEN
   IF family='matter' AND TG_OP='UPDATE' THEN
     SELECT array_agg(o.document_id) INTO ids FROM previous_rows o LEFT JOIN current_rows n
       ON n.wid=o.wid AND n.document_id=o.document_id
       WHERE o.wid=w AND o.aliases_json IS DISTINCT FROM n.aliases_json;
   ELSIF family IN ('body','matter') THEN
     SELECT array_agg(document_id) INTO ids FROM previous_rows WHERE wid=w;
   ELSIF TG_OP='DELETE' THEN
     SELECT array_agg(id) INTO ids FROM previous_rows WHERE wid=w;
   ELSIF family='summary' THEN
     SELECT array_agg(o.id) INTO ids FROM previous_rows o LEFT JOIN current_rows n
       ON n.wid=o.wid AND n.id=o.id
       WHERE o.wid=w AND (o.summary,o.status) IS DISTINCT FROM (n.summary,n.status);
   ELSE
     SELECT array_agg(o.id) INTO ids FROM previous_rows o LEFT JOIN current_rows n
       ON n.wid=o.wid AND n.id=o.id
       WHERE o.wid=w AND (o.title,o.content,o.tags_json,o.status)
         IS DISTINCT FROM (n.title,n.content,n.tags_json,n.status);
   END IF;
   IF ids IS NULL THEN RETURN NULL; END IF;
   DELETE FROM app.memory_posting p WHERE p.wid=w AND p.kind=family AND p.ref=ANY(ids);
   IF TG_OP='DELETE' THEN RETURN NULL; END IF;
 END IF;
 -- Same lower-case character bigrams/trigrams, field separators and
 -- term frequencies as index_memory. Content rows have no status field.
 -- Aggregate identical input fields before tokenizing. Shared boilerplate
 -- and bulk imports need just one character window per distinct body.
 WITH inputs AS MATERIALIZED (
   SELECT entry->>TG_ARGV[1] AS id,
     lower(concat_ws(E'\n',entry->>TG_ARGV[2],entry->>TG_ARGV[3],entry->>TG_ARGV[4])) AS body
   FROM (SELECT to_jsonb(n) AS entry FROM current_rows n WHERE n.wid=w) items
   WHERE (entry->>'status' IS NULL OR entry->>'status'='active') AND (ids IS NULL OR entry->>TG_ARGV[1]=ANY(ids))
 ), sources AS MATERIALIZED (
   SELECT body,array_agg(id) AS members FROM inputs GROUP BY body
 )
 INSERT INTO app.memory_posting(wid,kind,gram,ref,tf)
 SELECT w,family,g.gram,unnest(src.members),g.tf FROM sources src CROSS JOIN LATERAL (
     SELECT c||d||z AS gram,count(*)::integer tf FROM (
       SELECT c,lead(c) OVER win d,lead(c,2) OVER win e
       FROM unnest(string_to_array(src.body,NULL)) WITH ORDINALITY s(c,i) WINDOW win AS (ORDER BY i)
     ) chars CROSS JOIN LATERAL (VALUES (''),(e)) AS extra(z)
     WHERE d IS NOT NULL AND z IS NOT NULL GROUP BY 1
   ) g;
 RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.memory_batch_posting() FROM PUBLIC;

DROP TRIGGER index_note ON app.workspace_memories;
CREATE TRIGGER index_note AFTER INSERT ON app.workspace_memories
 REFERENCING NEW TABLE AS current_rows FOR EACH STATEMENT EXECUTE FUNCTION app.memory_batch_posting('workspace_memory','id','title','content','tags_json');
CREATE TRIGGER index_note_update AFTER UPDATE ON app.workspace_memories
 REFERENCING OLD TABLE AS previous_rows NEW TABLE AS current_rows
 FOR EACH STATEMENT EXECUTE FUNCTION app.memory_batch_posting('workspace_memory','id','title','content','tags_json');
CREATE TRIGGER index_note_delete AFTER DELETE ON app.workspace_memories
 REFERENCING OLD TABLE AS previous_rows FOR EACH STATEMENT EXECUTE FUNCTION app.memory_batch_posting('workspace_memory');
DROP TRIGGER index_content ON app.memory_content;
CREATE TRIGGER index_content AFTER INSERT ON app.memory_content
 REFERENCING NEW TABLE AS current_rows FOR EACH STATEMENT EXECUTE FUNCTION app.memory_batch_posting('body','document_id','content');
CREATE TRIGGER index_content_update AFTER UPDATE ON app.memory_content
 REFERENCING OLD TABLE AS previous_rows NEW TABLE AS current_rows
 FOR EACH STATEMENT EXECUTE FUNCTION app.memory_batch_posting('body','document_id','content');
CREATE TRIGGER index_content_delete AFTER DELETE ON app.memory_content
 REFERENCING OLD TABLE AS previous_rows FOR EACH STATEMENT EXECUTE FUNCTION app.memory_batch_posting('body');
DROP TRIGGER index_doc_row ON app.memory_documents;
CREATE TRIGGER index_doc_row AFTER INSERT ON app.memory_documents
 REFERENCING NEW TABLE AS current_rows FOR EACH STATEMENT EXECUTE FUNCTION app.memory_batch_posting('document','id','title');
CREATE TRIGGER index_doc_delete AFTER DELETE ON app.memory_documents
 REFERENCING OLD TABLE AS previous_rows FOR EACH STATEMENT EXECUTE FUNCTION app.memory_batch_posting('document');

DROP TRIGGER index_summary ON app.memory_documents;
CREATE TRIGGER index_summary AFTER INSERT ON app.memory_documents
 REFERENCING NEW TABLE AS current_rows FOR EACH STATEMENT EXECUTE FUNCTION app.memory_batch_posting('summary','id','summary');
CREATE TRIGGER index_summary_update AFTER UPDATE ON app.memory_documents
 REFERENCING OLD TABLE AS previous_rows NEW TABLE AS current_rows
 FOR EACH STATEMENT EXECUTE FUNCTION app.memory_batch_posting('summary','id','summary');
CREATE TRIGGER index_summary_delete AFTER DELETE ON app.memory_documents
 REFERENCING OLD TABLE AS previous_rows FOR EACH STATEMENT EXECUTE FUNCTION app.memory_batch_posting('summary');
DROP TRIGGER index_matter ON app.matter_pages;
CREATE TRIGGER index_matter AFTER UPDATE ON app.matter_pages
 REFERENCING OLD TABLE AS previous_rows NEW TABLE AS current_rows
 FOR EACH STATEMENT EXECUTE FUNCTION app.memory_batch_posting('matter','document_id','aliases_json');
CREATE TRIGGER index_matter_insert AFTER INSERT ON app.matter_pages
 REFERENCING NEW TABLE AS current_rows FOR EACH STATEMENT EXECUTE FUNCTION app.memory_batch_posting('matter','document_id','aliases_json');
CREATE TRIGGER index_matter_delete AFTER DELETE ON app.matter_pages
 REFERENCING OLD TABLE AS previous_rows FOR EACH STATEMENT EXECUTE FUNCTION app.memory_batch_posting('matter');

CREATE FUNCTION app.memory_batch_invalidate() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE w uuid:=app.current_wid(); ids text[]; refs text[];
BEGIN
 IF app.importing(w) THEN RETURN NULL; END IF;
 IF TG_TABLE_NAME='memory_content' THEN
   SELECT array_agg(document_id) INTO ids FROM previous_rows WHERE wid=w;
 ELSIF TG_TABLE_NAME='memory_documents' AND TG_OP='UPDATE' THEN
   SELECT array_agg(o.id) INTO ids FROM previous_rows o LEFT JOIN current_rows n ON (n.wid,n.id)=(o.wid,o.id)
    WHERE o.wid=w AND (o.title,o.status,o.access_level,o.version)
      IS DISTINCT FROM (n.title,n.status,n.access_level,n.version);
 ELSE
   SELECT array_agg(id) INTO ids FROM previous_rows WHERE wid=w;
 END IF;
 IF ids IS NULL THEN RETURN NULL; END IF;
 DELETE FROM app.memory_vectors WHERE wid=w AND kind=TG_ARGV[0] AND ref_id=ANY(ids);
 SELECT array_agg(prefix||id) INTO refs FROM unnest(ids) k(id)
   CROSS JOIN unnest(ARRAY['memory:','episode:']) p(prefix);
 DELETE FROM app.task_recall WHERE wid=w AND (refs_json::jsonb ?| refs OR topic_ids::jsonb ?| ids);
 RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.memory_batch_invalidate() FROM PUBLIC;
DO $$
DECLARE t text; family text; op text; side text;
BEGIN
 FOREACH t IN ARRAY ARRAY['memory_content','workspace_memories','memory_documents'] LOOP
   family:=CASE WHEN t='workspace_memories' THEN 'workspace_memory' ELSE 'document' END;
   EXECUTE format('DROP TRIGGER vector_drop ON app.%I',t);
   EXECUTE format('DROP TRIGGER memory_state ON app.%I',t);
   EXECUTE format('CREATE TRIGGER vector_drop_update AFTER UPDATE ON app.%I
      REFERENCING OLD TABLE AS previous_rows NEW TABLE AS current_rows
      FOR EACH STATEMENT EXECUTE FUNCTION app.memory_batch_invalidate(%L)',t,family);
   EXECUTE format('CREATE TRIGGER vector_drop_delete AFTER DELETE ON app.%I
      REFERENCING OLD TABLE AS previous_rows
      FOR EACH STATEMENT EXECUTE FUNCTION app.memory_batch_invalidate(%L)',t,family);
   FOREACH op IN ARRAY ARRAY['INSERT','UPDATE','DELETE'] LOOP
     side:=CASE WHEN op='DELETE' THEN 'OLD' ELSE 'NEW' END;
     EXECUTE format('CREATE TRIGGER memory_state_%s AFTER %s ON app.%I
       REFERENCING %s TABLE AS changed FOR EACH STATEMENT EXECUTE FUNCTION app.state_event()',op,op,t,side);
   END LOOP;
 END LOOP;
END $$;

CREATE OR REPLACE FUNCTION app.memory_document_gone() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE w uuid:=app.current_wid(); ids text[];
BEGIN
 IF app.importing(w) THEN RETURN NULL; END IF;
 SELECT array_agg(n.id) INTO ids FROM current_rows n JOIN previous_rows o ON (o.wid,o.id)=(n.wid,n.id)
   WHERE n.wid=w AND n.status='deleted' AND o.status IS DISTINCT FROM n.status;
 IF ids IS NULL THEN RETURN NULL; END IF;
 DELETE FROM app.memory_posting WHERE wid=w AND kind='body' AND ref=ANY(ids);
 DELETE FROM app.assistant_topic_members WHERE wid=w AND kind='document' AND ref_id=ANY(ids);
 DELETE FROM app.assistant_topic_member_scan WHERE wid=w AND kind='document' AND ref_id=ANY(ids);
 DELETE FROM app.document_chunks WHERE wid=w AND document_id=ANY(ids);
 RETURN NULL;
END $$;
DROP TRIGGER memory_gone ON app.memory_documents;
CREATE TRIGGER memory_gone AFTER UPDATE ON app.memory_documents
 REFERENCING OLD TABLE AS previous_rows NEW TABLE AS current_rows
 FOR EACH STATEMENT EXECUTE FUNCTION app.memory_document_gone();

-- Revocation clears the same workspace-wide caches once for any size
-- access change. A summary-only update may not invalidate permissions.
CREATE FUNCTION app.memory_document_permissions() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE w uuid:=app.current_wid();
BEGIN
 IF app.importing(w) OR NOT EXISTS(
    SELECT FROM previous_rows o JOIN current_rows n ON (o.wid,o.id)=(n.wid,n.id)
    WHERE o.wid=w AND o.access_level IS DISTINCT FROM n.access_level)
 THEN RETURN NULL; END IF;
 DELETE FROM app.task_recall WHERE wid=w;
 DELETE FROM app.user_topic_indexed WHERE wid=w;
 DELETE FROM app.memory_work WHERE wid=w AND kind='topic';
 RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.memory_document_permissions() FROM PUBLIC;
DROP TRIGGER memory_revoke ON app.memory_documents;
CREATE TRIGGER memory_revoke AFTER UPDATE ON app.memory_documents
 REFERENCING OLD TABLE AS previous_rows NEW TABLE AS current_rows
 FOR EACH STATEMENT EXECUTE FUNCTION app.memory_document_permissions();
