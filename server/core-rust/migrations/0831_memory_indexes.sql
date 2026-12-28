-- Expression GIN on the content itself cannot be used below the forced
-- RLS barrier. Store the lookup key directly instead. Live rows remain the
-- sole authority for both authorization and exact phrase scoring.
CREATE TABLE app.memory_posting(
 wid uuid NOT NULL REFERENCES control.workspace,kind text NOT NULL,
 gram text NOT NULL,ref text NOT NULL,tf integer NOT NULL CHECK(tf>0),
 PRIMARY KEY(wid,kind,gram,ref)
);
SELECT control.protect('app.memory_posting'),control.guard('app.memory_posting');
CREATE INDEX memory_ref ON app.memory_posting(wid,kind,ref);
CREATE TRIGGER posting_state AFTER INSERT ON app.memory_posting REFERENCING NEW TABLE AS changed
 FOR EACH STATEMENT EXECUTE FUNCTION app.state_event();
CREATE TRIGGER posting_remove AFTER DELETE ON app.memory_posting REFERENCING OLD TABLE AS changed
 FOR EACH STATEMENT EXECUTE FUNCTION app.state_event();
CREATE TRIGGER posting_change AFTER UPDATE ON app.memory_posting REFERENCING NEW TABLE AS changed
 FOR EACH STATEMENT EXECUTE FUNCTION app.state_event();
CREATE FUNCTION app.index_memory() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE w uuid:=coalesce(NEW.wid,OLD.wid);row_value jsonb;body text;k text;
BEGIN
 IF TG_OP<>'INSERT' THEN
   DELETE FROM app.memory_posting WHERE wid=w AND kind=TG_ARGV[0] AND ref=to_jsonb(OLD)->>TG_ARGV[1];
 END IF;
 IF TG_OP='DELETE' THEN RETURN NULL; END IF;
 row_value:=to_jsonb(NEW);
 IF row_value->>'status'<>'active' THEN RETURN NULL; END IF;
 k:=row_value->>TG_ARGV[1];
 body:=concat_ws(E'\n',row_value->>TG_ARGV[2],row_value->>TG_ARGV[3],row_value->>TG_ARGV[4]);
 INSERT INTO app.memory_posting(wid,kind,gram,ref,tf)
 SELECT w,TG_ARGV[0],gram,k,count(*)::integer FROM (
   SELECT c||d||z AS gram FROM (
    SELECT c,lead(c) OVER win d,lead(c,2) OVER win e
    FROM regexp_split_to_table(lower(body),'') WITH ORDINALITY s(c,i) WINDOW win AS (ORDER BY i)
   ) chars CROSS JOIN LATERAL (VALUES (''),(e)) AS extra(z)
   WHERE d IS NOT NULL AND z IS NOT NULL
 ) grams GROUP BY gram;
 RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.index_memory FROM PUBLIC;
CREATE TRIGGER index_auto AFTER INSERT OR UPDATE OF title,content,status OR DELETE ON app.assistant_memories
 FOR EACH ROW EXECUTE FUNCTION app.index_memory('memory','id','title','content');
CREATE TRIGGER index_episode AFTER INSERT OR UPDATE OF title,summary OR DELETE ON app.conversation_episodes
 FOR EACH ROW EXECUTE FUNCTION app.index_memory('episode','id','title','summary');
CREATE TRIGGER index_doc_row AFTER INSERT OR DELETE ON app.memory_documents
 FOR EACH ROW EXECUTE FUNCTION app.index_memory('document','id','title');

-- Rebuild changed titles once per statement. A plan cached on an empty
-- posting table must not perform one table scan per document after import.
-- The planner preference is confined to this trigger. The transition
-- relations supply the keys, memory_ref supplies the old tuple locations.
CREATE FUNCTION app.index_document_titles() RETURNS trigger LANGUAGE plpgsql
 SET enable_seqscan = off AS $$
BEGIN
 DELETE FROM app.memory_posting p
 WHERE p.wid=app.current_wid() AND p.kind='document' AND p.ctid=ANY(ARRAY(
   SELECT hit.pos FROM old_docs o LEFT JOIN new_docs n ON (n.wid,n.id)=(o.wid,o.id)
   CROSS JOIN LATERAL (
     SELECT x.ctid pos FROM app.memory_posting x
      WHERE x.wid=o.wid AND x.kind='document' AND x.ref=o.id OFFSET 0
   ) hit
   WHERE (o.status,o.title) IS DISTINCT FROM (n.status,n.title)
 ));
 INSERT INTO app.memory_posting(wid,kind,gram,ref,tf)
 SELECT n.wid,'document',g.gram,n.id,g.tf
 FROM new_docs n LEFT JOIN old_docs o ON (o.wid,o.id)=(n.wid,n.id)
 CROSS JOIN LATERAL (
    SELECT c||d||z AS gram,count(*)::integer tf FROM (
       SELECT c,lead(c) OVER win d,lead(c,2) OVER win e
       FROM regexp_split_to_table(lower(n.title),'') WITH ORDINALITY s(c,i) WINDOW win AS (ORDER BY i)
    ) chars CROSS JOIN LATERAL (VALUES (''),(e)) AS extra(z)
    WHERE d IS NOT NULL AND z IS NOT NULL GROUP BY 1
 ) g
 WHERE n.status='active' AND (o.status,o.title) IS DISTINCT FROM (n.status,n.title);
 RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.index_document_titles() FROM PUBLIC;
CREATE TRIGGER index_doc AFTER UPDATE ON app.memory_documents
 REFERENCING OLD TABLE AS old_docs NEW TABLE AS new_docs
 FOR EACH STATEMENT EXECUTE FUNCTION app.index_document_titles();
CREATE TRIGGER index_content AFTER INSERT OR UPDATE OF content OR DELETE ON app.memory_content
 FOR EACH ROW EXECUTE FUNCTION app.index_memory('body','document_id','content');
CREATE TRIGGER index_note AFTER INSERT OR UPDATE OF title,content,status,tags_json OR DELETE ON app.workspace_memories
 FOR EACH ROW EXECUTE FUNCTION app.index_memory('workspace_memory','id','title','content','tags_json');
CREATE INDEX memory_by_bot ON app.assistant_memories(wid,bot_id,status,updated_at DESC,legacy_seq DESC);
CREATE INDEX memory_evidence ON app.assistant_topic_evidence(wid,memory_id,topic_id);
CREATE INDEX memory_children ON app.assistant_topics(wid,parent_id);
CREATE INDEX memory_membership ON app.assistant_topic_members(wid,kind,ref_id);
CREATE INDEX memory_order ON app.memory_documents(wid,book_id,page_order,created_at,legacy_seq);
CREATE INDEX memory_level ON app.memory_documents(wid,owner_user_id,status,access_level);
CREATE INDEX memory_scope ON app.workspace_memories(wid,owner_user_id,status,updated_at DESC,id);
CREATE INDEX memory_project ON app.workspace_memories(wid,owner_user_id,project_key,updated_at DESC,id) WHERE status='active';
CREATE INDEX note_dedup ON app.workspace_memories(wid,owner_user_id,scope,content_hash) WHERE status='active';
CREATE INDEX note_chain ON app.workspace_memories(wid,superseded_by);
CREATE INDEX memory_model ON app.memory_vectors(wid,model,dims,kind,ref_id);
CREATE INDEX memory_parent ON app.memory_task_dependencies(wid,parent_task_id,task_id);
CREATE INDEX memory_readers ON app.assistant_memory_uses(wid,message_id,task_id);
CREATE INDEX memory_pending ON app.memory_forget_rules(wid,created_at,id) WHERE status<>'completed';
CREATE INDEX archive_cursor ON app.conversation_episodes(wid,bot_id,created_at,legacy_seq);
CREATE UNIQUE INDEX archive_last ON app.conversation_episodes(wid,conversation_id,last_entry);
CREATE INDEX memory_due ON app.assistant_memory_settings(wid,next_attempt,bot_id) WHERE enabled=1;
CREATE INDEX memory_import_order ON app.assistant_memory_imports(wid,bot_id,legacy_seq);

-- v127. The matter source may be installed by D26 before D27 is loaded.
CREATE FUNCTION app.memory_privacy_required(w uuid,k text) RETURNS boolean LANGUAGE plpgsql STABLE AS $$
DECLARE src jsonb; matter boolean:=false;
BEGIN
 SELECT d.source_json::jsonb INTO src FROM app.memory_documents d
 WHERE d.wid=w AND d.id=k AND d.scope='workspace' AND d.status='active'
 AND NOT EXISTS(SELECT FROM app.memory_document_versions v WHERE v.wid=w AND v.document_id=k AND v.version=d.version)
 AND EXISTS(SELECT FROM app.memory_privacy_maintenance p WHERE p.wid=w AND p.id=1 AND p.active=0);
 IF src IS NULL THEN RETURN true; END IF;
 IF k LIKE 'nexagent-%' AND src->>'generatedBy'='nexagent-decisions' THEN RETURN false; END IF;
 IF src->>'actor'='nexagent-matters' AND to_regclass('app.matter_pages') IS NOT NULL THEN
   SELECT EXISTS(SELECT FROM app.matter_pages WHERE wid=w AND document_id=k) INTO matter;
 END IF;
 RETURN NOT matter;
END $$;
CREATE TRIGGER privacy_memory_status AFTER UPDATE OF status ON app.memory_documents
 FOR EACH ROW WHEN(NEW.status IS DISTINCT FROM OLD.status) EXECUTE FUNCTION app.privacy_event();
CREATE TRIGGER privacy_memory_content_update AFTER UPDATE ON app.memory_content
 FOR EACH ROW WHEN(NEW.content IS DISTINCT FROM OLD.content AND app.memory_privacy_required(NEW.wid,NEW.document_id)) EXECUTE FUNCTION app.privacy_event();
CREATE TRIGGER privacy_memory_content_delete AFTER DELETE ON app.memory_content FOR EACH ROW EXECUTE FUNCTION app.privacy_event();

CREATE FUNCTION app.memory_invalidate() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE k text; w uuid:=OLD.wid;
BEGIN
 IF app.importing(w) THEN RETURN NULL; END IF;
 k:=to_jsonb(OLD)->>TG_ARGV[1];
 DELETE FROM app.memory_vectors WHERE wid=w AND kind=TG_ARGV[0] AND ref_id=k;
 DELETE FROM app.task_recall WHERE wid=w AND (refs_json::jsonb ? ('memory:'||k)
   OR refs_json::jsonb ? ('episode:'||k) OR topic_ids::jsonb ? k);
 RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.memory_invalidate FROM PUBLIC;
CREATE TRIGGER vector_drop AFTER UPDATE OF title,status,access_level,version OR DELETE ON app.memory_documents
 FOR EACH ROW EXECUTE FUNCTION app.memory_invalidate('document','id');
CREATE TRIGGER vector_drop AFTER UPDATE OF content OR DELETE ON app.memory_content
 FOR EACH ROW EXECUTE FUNCTION app.memory_invalidate('document','document_id');
CREATE TRIGGER vector_drop AFTER UPDATE OR DELETE ON app.workspace_memories
 FOR EACH ROW EXECUTE FUNCTION app.memory_invalidate('workspace_memory','id');
CREATE TRIGGER vector_drop AFTER UPDATE OR DELETE ON app.assistant_memories
 FOR EACH ROW EXECUTE FUNCTION app.memory_invalidate('memory','id');
CREATE TRIGGER vector_drop AFTER UPDATE OR DELETE ON app.conversation_episodes
 FOR EACH ROW EXECUTE FUNCTION app.memory_invalidate('episode','id');

DO $$ BEGIN
 IF to_regprocedure('control.attach_library_sources()') IS NOT NULL THEN
   PERFORM control.attach_library_sources();
 END IF;
END $$;
