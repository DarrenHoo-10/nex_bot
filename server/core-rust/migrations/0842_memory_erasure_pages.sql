-- The original plan is the immutable journal receipt. Freeze the derived
-- identifiers separately before any page can sever evidence/source edges.
CREATE TABLE app.memory_erasure_progress (
 wid uuid NOT NULL, rule_id text NOT NULL, targets jsonb NOT NULL,
 rescan_hooks boolean NOT NULL DEFAULT false, phase text NOT NULL, cursor_key text NOT NULL DEFAULT '', processed bigint NOT NULL DEFAULT 0,
 pages bigint NOT NULL DEFAULT 0, updated_at bigint NOT NULL,
 PRIMARY KEY(wid,rule_id),
 FOREIGN KEY(wid,rule_id) REFERENCES app.memory_forget_rules(wid,id) ON DELETE CASCADE
);
SELECT control.protect('app.memory_erasure_progress'),control.guard('app.memory_erasure_progress');
CREATE TRIGGER memory_progress_state AFTER INSERT OR UPDATE OR DELETE ON app.memory_erasure_progress
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
ALTER TABLE app.memory_privacy_maintenance ADD COLUMN cleaning_xid xid8;
ALTER TABLE app.memory_forget_retry ADD COLUMN last_failure bigint;
-- Invalidate cached projections as soon as the barrier commits.
CREATE TRIGGER memory_rule_private AFTER INSERT ON app.memory_forget_rules
 FOR EACH ROW EXECUTE FUNCTION app.privacy_event();
CREATE INDEX memory_erased_messages ON app.message(wid,task_id,id) WHERE task_id IS NOT NULL;

-- Dynamic expansion is per rule, including any previously discovered ids.
-- Never merge the targets of independent (possibly unpublished) generations.
CREATE VIEW app.memory_erasure_scope WITH (security_invoker=true) AS
SELECT f.wid,f.id AS rule_id,g.targets FROM app.memory_forget_rules f
 LEFT JOIN app.memory_erasure_progress p ON p.wid=f.wid AND p.rule_id=f.id
 CROSS JOIN LATERAL (
  WITH RECURSIVE root AS MATERIALIZED (
    SELECT f.plan_json::jsonb AS j,true AS journal UNION ALL SELECT p.targets,false WHERE p.targets IS NOT NULL
  ), ids(kind,id) AS MATERIALIZED (
    SELECT k,v FROM root CROSS JOIN unnest(ARRAY['bots','tasks','messages','documents',
      'workspaceMemories','memories','kbBooks','matchedKbBooks','episodes','mirrors','conversations','editors']) k
      CROSS JOIN LATERAL jsonb_array_elements_text(
        CASE WHEN journal AND k='matchedKbBooks' AND NOT (j ? k) THEN j->'kbBooks' ELSE j->k END
      ) v WHERE v IS NOT NULL
  ), affected_messages(id) AS MATERIALIZED (
    SELECT id FROM ids WHERE kind='messages'
    UNION SELECT id FROM app.message WHERE wid=f.wid AND task_id IN (SELECT id FROM ids WHERE kind='tasks')
  ), docs(id) AS MATERIALIZED (
    SELECT id FROM ids WHERE kind='documents'
    UNION SELECT r.memory_document_id FROM app.memory_write_receipts r JOIN app.tool_calls c
       ON c.wid=r.wid AND c.id=r.tool_call_id WHERE r.wid=f.wid AND c.task_id IN (SELECT id FROM ids WHERE kind='tasks')
    UNION SELECT d.id FROM app.memory_documents d WHERE d.wid=f.wid AND d.source_json::jsonb->>'callId' IN
      (SELECT id FROM app.tool_calls WHERE wid=f.wid AND task_id IN (SELECT id FROM ids WHERE kind='tasks'))
  ), notes(id,next_id) AS (
    SELECT n.id,n.superseded_by FROM app.workspace_memories n WHERE n.wid=f.wid AND
       (n.id IN (SELECT id FROM ids WHERE kind='workspaceMemories')
        OR (n.source_ref LIKE 'doc:%' AND split_part(n.source_ref,':',2) IN (SELECT id FROM docs)))
    UNION SELECT n.id,n.superseded_by FROM notes a JOIN app.workspace_memories n
       ON n.wid=f.wid AND (n.id=a.next_id OR n.superseded_by=a.id)
  ), episodes(id) AS (
    SELECT id FROM ids WHERE kind='episodes'
    UNION SELECT id FROM app.conversation_episodes WHERE wid=f.wid AND bot_id IN (SELECT id FROM ids WHERE kind='bots')
  ), erased(id) AS (
    SELECT id FROM affected_messages UNION SELECT 'episode:'||id FROM episodes
  ), direct(id) AS (
    SELECT id FROM ids WHERE kind='memories'
    UNION SELECT m.id FROM (SELECT id,refs_json FROM app.assistant_memories WHERE wid=f.wid
      UNION ALL SELECT id,refs_json FROM app.assistant_memory_versions WHERE wid=f.wid) m
      WHERE EXISTS(SELECT FROM erased) AND EXISTS(SELECT FROM jsonb_array_elements(m.refs_json::jsonb) r
        WHERE r->>'id' IN (SELECT id FROM erased))
    UNION SELECT topic_id FROM app.assistant_topics WHERE wid=f.wid AND role='container' AND owner='bot'
      AND bot_id IN (SELECT id FROM ids WHERE kind='bots')
  ), links(a,b) AS (
    SELECT memory_id,topic_id FROM app.assistant_topic_evidence WHERE wid=f.wid
    UNION ALL SELECT topic_id,parent_id FROM app.assistant_topics WHERE wid=f.wid AND parent_id IS NOT NULL
  ), memories(id) AS (
    SELECT id FROM direct UNION SELECT l.b FROM memories m JOIN links l ON l.a=m.id
  ), expanded(kind,id) AS (
    SELECT * FROM ids
    UNION ALL SELECT 'messages',id FROM affected_messages
    UNION ALL SELECT 'documents',id FROM docs
    UNION ALL SELECT 'workspaceMemories',id FROM notes
    UNION ALL SELECT 'mirrors',split_part(n.source_ref,':',2) FROM notes a
       JOIN app.workspace_memories n ON n.wid=f.wid AND n.id=a.id
       WHERE n.source_ref ~ '^doc:nexagent-[0-9A-Fa-f]+(:|$)'
    UNION ALL SELECT 'memories',id FROM memories
    UNION ALL SELECT 'episodes',id FROM episodes
    UNION ALL SELECT 'conversations',conversation_id FROM app.tasks
       WHERE wid=f.wid AND id IN (SELECT id FROM ids WHERE kind='tasks')
    UNION ALL SELECT 'editors',jsonb_build_array(conversation_id,item_id)::text FROM app.conversation_note_item_history
       WHERE wid=f.wid AND (task_id IN (SELECT id FROM ids WHERE kind='tasks') OR edited_by_task_id IN (SELECT id FROM ids WHERE kind='tasks'))
    UNION ALL SELECT 'editors',jsonb_build_array(conversation_id,id)::text FROM app.conversation_note_items
       WHERE wid=f.wid AND (task_id IN (SELECT id FROM ids WHERE kind='tasks') OR deleted_by_task_id IN (SELECT id FROM ids WHERE kind='tasks'))
  )
  , all_keys(kind,id) AS (
     SELECT kind,id FROM expanded
     UNION ALL SELECT 'identifiers',id FROM expanded WHERE kind IN ('documents','workspaceMemories','memories')
     UNION ALL SELECT 'refs',prefix||id FROM expanded CROSS JOIN unnest(ARRAY['memory:','personal:','note:']) prefix WHERE kind IN ('documents','workspaceMemories','memories')
     UNION ALL SELECT 'refs','episode:'||id FROM episodes
  )
  SELECT coalesce(jsonb_object_agg(kind,items),'{}') targets FROM (
    SELECT kind,jsonb_agg(DISTINCT id COLLATE "C" ORDER BY id COLLATE "C") items
    FROM all_keys WHERE id IS NOT NULL GROUP BY kind
  ) grouped
 ) g
 WHERE f.wid=app.current_wid() AND f.status<>'completed';

CREATE OR REPLACE VIEW app.memory_blocked WITH (security_invoker=true) AS
 SELECT CASE WHEN k='mirrors' THEN 'documents' ELSE k END kind,v AS id
 FROM app.memory_erasure_scope s CROSS JOIN LATERAL jsonb_each(s.targets) pairs(k,a)
 CROSS JOIN LATERAL jsonb_array_elements_text(a) v
 WHERE k NOT IN ('conversations','editors','refs','identifiers');

-- Direct message export/forward locks the raw rows in a write transaction.
-- Filter at the table as well as in chat_visible and the D27 queries. Only
-- this transaction's erasure pass can see the raw data for physical cleanup.
-- Session summaries without provenance need the conversation IDs even
-- before the first cleanup page. Capture only IDs while staging the rule.
ALTER TABLE app.memory_forget_rules ADD COLUMN covered_chats text[] NOT NULL DEFAULT '{}';
CREATE FUNCTION app.memory_rule_chats() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 NEW.covered_chats:=ARRAY(SELECT DISTINCT t.conversation_id FROM app.tasks t
    WHERE t.wid=NEW.wid AND t.id IN (SELECT jsonb_array_elements_text(NEW.plan_json::jsonb->'tasks')));
 RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION app.memory_rule_chats() FROM PUBLIC;
CREATE TRIGGER memory_rule_chats BEFORE INSERT ON app.memory_forget_rules
 FOR EACH ROW EXECUTE FUNCTION app.memory_rule_chats();

CREATE VIEW app.memory_pending_keys WITH (security_invoker=true) AS
 SELECT k AS kind,v AS id FROM app.memory_forget_rules f
 LEFT JOIN app.memory_erasure_progress p ON p.wid=f.wid AND p.rule_id=f.id
 CROSS JOIN unnest(ARRAY['messages','tasks','bots']) k
 CROSS JOIN LATERAL jsonb_array_elements_text(coalesce(p.targets->k,f.plan_json::jsonb->k)) v
 WHERE f.wid=app.current_wid() AND f.status<>'completed' AND v IS NOT NULL
 UNION ALL SELECT 'conversations',unnest(f.covered_chats) FROM app.memory_forget_rules f
 WHERE f.wid=app.current_wid() AND f.status<>'completed';

-- D07 entry search reads session events separately from message history.
CREATE POLICY memory_pending ON app.session_event AS RESTRICTIVE FOR SELECT USING (
    (SELECT NOT EXISTS(SELECT FROM app.memory_forget_rules WHERE status<>'completed')
       OR EXISTS(SELECT FROM app.memory_privacy_maintenance WHERE id=1 AND active=1 AND cleaning_xid=pg_current_xact_id_if_assigned())
       OR control.allowed(app.current_wid(),ARRAY['import']))
    OR kind IN ('session_start','branch','redaction')
    OR ((source_ref IS NULL OR source_ref NOT IN (
         SELECT id FROM app.memory_pending_keys WHERE kind='messages'
         UNION ALL SELECT 'message:'||id FROM app.memory_pending_keys WHERE kind='messages'))
      AND NOT EXISTS(SELECT FROM app.chat_provenance p WHERE p.wid=session_event.wid
          AND p.conversation_id=session_event.conversation_id AND p.event_id=session_event.event_id
          AND p.task_id IN (SELECT id FROM app.memory_pending_keys WHERE kind='tasks'))
      AND (conversation_id NOT IN (SELECT id FROM app.memory_pending_keys WHERE kind='conversations')
           OR (kind NOT IN ('summary','handover') AND EXISTS(SELECT FROM app.chat_provenance p WHERE p.wid=session_event.wid
                AND p.conversation_id=session_event.conversation_id AND p.event_id=session_event.event_id)))
    )
);
DO $$
DECLARE item record; pred text;
BEGIN
 FOR item IN SELECT * FROM (VALUES
   ('message','id','task_id',NULL),
   ('agent_topic_inputs','message_id','task_id',NULL),
   ('tasks',NULL,'id',NULL),
   ('chat_dispatch',NULL,'task_id',NULL),
   ('agent_journal',NULL,'task_id',NULL),
   ('transcript',NULL,'task_id',NULL),
   ('conversation_inputs',NULL,'task_id',NULL),
   ('task_recall',NULL,'task_id','bot_id'),
   ('assistant_working_notes',NULL,'task_id','bot_id'),
   ('conversation_handovers',NULL,NULL,'bot_id'),
   ('conversation_note_items',NULL,'task_id','bot_id'),
   ('conversation_note_item_history',NULL,'task_id','bot_id'),
   ('context_checkpoints',NULL,NULL,'bot_id')
 ) r(t,msg,task,bot) LOOP
    pred:='true';
    IF item.msg IS NOT NULL THEN
      pred:=pred||format(' AND (%1$I IS NULL OR %1$I NOT IN (SELECT id FROM app.memory_pending_keys WHERE kind=''messages''))',item.msg);
    END IF;
    IF item.task IS NOT NULL THEN
      pred:=pred||format(' AND (%1$I IS NULL OR %1$I NOT IN (SELECT id FROM app.memory_pending_keys WHERE kind=''tasks''))',item.task);
    END IF;
    IF item.bot IS NOT NULL THEN
      pred:=pred||format(' AND (%1$I IS NULL OR %1$I NOT IN (SELECT id FROM app.memory_pending_keys WHERE kind=''bots''))',item.bot);
    END IF;
    EXECUTE format('CREATE POLICY memory_pending ON app.%I AS RESTRICTIVE FOR SELECT USING (
       (SELECT NOT EXISTS(SELECT FROM app.memory_forget_rules WHERE status<>''completed'')
           OR EXISTS(SELECT FROM app.memory_privacy_maintenance WHERE id=1 AND active=1 AND cleaning_xid=pg_current_xact_id_if_assigned())
           OR control.allowed(app.current_wid(),ARRAY[''import''])) OR (%s))',item.t,pred);
 END LOOP;
END $$;

-- A writer that begins before verification holds a compatible key-share
-- lock until commit. Only the final sweep upgrades to an exclusive row lock.
-- Crossing a generation boundary asks the writer to retry its own transaction.
CREATE FUNCTION app.memory_erasure_writer() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE k text;
BEGIN
 IF NOT EXISTS(SELECT FROM app.memory_forget_rules WHERE status<>'completed')
    OR app.importing(app.current_wid()) OR EXISTS(
    SELECT FROM app.memory_privacy_maintenance WHERE active=1 AND cleaning_xid=pg_current_xact_id_if_assigned())
 THEN RETURN NULL; END IF;
 FOR k IN SELECT id FROM app.memory_forget_rules WHERE status<>'completed' ORDER BY id LOOP
    PERFORM 1 FROM app.memory_forget_rules WHERE id=k AND status<>'completed' FOR KEY SHARE;
    IF NOT FOUND THEN RAISE EXCEPTION 'erasure boundary' USING ERRCODE='40001'; END IF;
 END LOOP;
 RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION app.memory_erasure_writer() FROM PUBLIC;
DO $$
DECLARE t text;
BEGIN
 FOREACH t IN ARRAY ARRAY['message','tasks','assistant_memories','assistant_memory_versions',
   'assistant_topics','assistant_topic_evidence','memory_documents','memory_document_versions',
   'memory_content','memory_write_receipts','workspace_memories','workspace_memory_versions',
   'memory_vectors','task_recall','conversation_episodes','tool_calls','session_event','chat_provenance',
   'transcript','conversation_note_items','conversation_note_item_history','conversation_inputs',
   'routine_tool_receipts','job_tool_receipts','routine_origins','agent_routines',
   'routine_occurrences','routine_occurrence_attempts','agent_jobs','agent_job_reports','job_splits',
   'assistant_core_memory','memory_project_merges','assistant_topic_members','assistant_topic_member_scan',
   'assistant_topic_moves','user_topic_indexed','resident_shortened','topic_pairs_judged','topic_delegations',
   'user_topic_access','assistant_topic_organize','assistant_working_notes','assistant_memory_imports',
   'assistant_memory_steps','memory_work','context_checkpoints','assistant_memory_settings','kb_links',
   'kb_books','conversation_handovers','session_checkpoint','chat_dispatch','runtime_input_deliveries',
   'agent_journal','a2a_messages','conversations','agent_topic_inputs','pending_tool'] LOOP
   EXECUTE format('CREATE TRIGGER memory_erasure_writer BEFORE INSERT OR UPDATE ON app.%I
        FOR EACH STATEMENT EXECUTE FUNCTION app.memory_erasure_writer()',t);
 END LOOP;
END $$;

-- After the last page of a decision history, the next phase destroys
-- the note text used to match individual lines. Seal that history until
-- completion. Ordinary documents and unrelated mirrors remain writable.
CREATE FUNCTION app.memory_mirror_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT EXISTS(SELECT FROM app.memory_erasure_progress WHERE targets ? 'mirrors')
    OR app.importing(app.current_wid()) OR EXISTS(
       SELECT FROM app.memory_privacy_maintenance WHERE active=1 AND cleaning_xid=pg_current_xact_id_if_assigned())
 THEN RETURN NULL; END IF;
 IF EXISTS(SELECT FROM mirror_writes w JOIN app.memory_erasure_progress p
       ON w.wid=p.wid AND (p.targets->'mirrors') ? w.document_id)
 THEN RAISE EXCEPTION 'decision history is being redacted' USING ERRCODE='40001'; END IF;
 RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION app.memory_mirror_guard() FROM PUBLIC;
DO $$
DECLARE t text; op text;
BEGIN
 FOREACH t IN ARRAY ARRAY['memory_content','memory_document_versions'] LOOP
  FOREACH op IN ARRAY ARRAY['INSERT','UPDATE'] LOOP
   EXECUTE format('CREATE TRIGGER memory_mirror_%s AFTER %s ON app.%I
      REFERENCING NEW TABLE AS mirror_writes FOR EACH STATEMENT EXECUTE FUNCTION app.memory_mirror_guard()',op,op,t);
  END LOOP;
 END LOOP;
END $$;
