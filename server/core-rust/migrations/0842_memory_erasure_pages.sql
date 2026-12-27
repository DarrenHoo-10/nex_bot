-- The original plan is the immutable journal receipt. Freeze the derived
-- identifiers separately before any page can sever evidence/source edges.
CREATE TABLE app.memory_erasure_progress (
 wid uuid NOT NULL, rule_id text NOT NULL,
 rescan_count integer NOT NULL DEFAULT 0, reduction integer NOT NULL DEFAULT 0, successes integer NOT NULL DEFAULT 0,
 phase text NOT NULL, cursor_key text NOT NULL DEFAULT '', processed bigint NOT NULL DEFAULT 0,
 pages bigint NOT NULL DEFAULT 0, updated_at bigint NOT NULL,
 PRIMARY KEY(wid,rule_id),
 FOREIGN KEY(wid,rule_id) REFERENCES app.memory_forget_rules(wid,id) ON DELETE CASCADE
);
SELECT control.protect('app.memory_erasure_progress'),control.guard('app.memory_erasure_progress');
ALTER TABLE app.memory_privacy_maintenance ADD COLUMN cleaning_xid xid8;
ALTER TABLE app.memory_forget_retry ADD COLUMN last_failure bigint,
 ADD COLUMN last_error text NOT NULL DEFAULT 'unknown';
-- Invalidate cached projections as soon as the barrier commits.
CREATE TRIGGER memory_rule_private AFTER INSERT ON app.memory_forget_rules
 FOR EACH ROW EXECUTE FUNCTION app.privacy_event();
CREATE INDEX memory_task_message_page ON app.message(wid,id COLLATE "C") WHERE content IS DISTINCT FROM '[已遗忘]';
CREATE INDEX memory_erased_messages ON app.message(wid,task_id,id) WHERE task_id IS NOT NULL;


-- No row-by-row FK checks on the barrier. The rule owns its keys, and the
-- completion / withdrawal trigger below removes only that generation.
CREATE TABLE app.memory_pending_targets (
 wid uuid NOT NULL, kind text NOT NULL, target_id text NOT NULL, rule_id text NOT NULL,
 PRIMARY KEY(wid,kind,target_id,rule_id)
);
SELECT control.protect('app.memory_pending_targets'),control.guard('app.memory_pending_targets');
CREATE INDEX memory_pending_rule ON app.memory_pending_targets(wid,rule_id,kind,target_id COLLATE "C");

-- Only publication, the first freeze and final verification traverse edges.
-- In particular, reads never sort journal arrays or expand synthetic refs.
CREATE VIEW app.memory_erasure_scope WITH (security_invoker=true) AS
SELECT f.wid,f.id AS rule_id,g.kind,g.id AS target_id FROM app.memory_forget_rules f
 CROSS JOIN LATERAL (
  WITH RECURSIVE ids(kind,id) AS MATERIALIZED (
    SELECT kind,target_id FROM app.memory_pending_targets WHERE wid=f.wid AND rule_id=f.id AND kind<>'messages'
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
  ), direct(id) AS (
    SELECT id FROM ids WHERE kind='memories'
    UNION SELECT m.id FROM (SELECT id,refs_json FROM app.assistant_memories WHERE wid=f.wid
      UNION ALL SELECT id,refs_json FROM app.assistant_memory_versions WHERE wid=f.wid) m
      WHERE EXISTS(SELECT FROM jsonb_array_elements(m.refs_json::jsonb) r
        WHERE EXISTS(SELECT FROM app.memory_pending_targets p WHERE p.wid=f.wid AND p.rule_id=f.id
              AND p.kind='messages' AND p.target_id=r->>'id')
           OR EXISTS(SELECT FROM app.message x JOIN app.memory_pending_targets p ON p.wid=x.wid
              AND p.target_id=x.task_id AND p.rule_id=f.id AND p.kind='tasks'
              WHERE x.wid=f.wid AND x.id=r->>'id')
           OR r->>'id' IN (SELECT 'episode:'||id FROM episodes))
    UNION SELECT topic_id FROM app.assistant_topics WHERE wid=f.wid AND role='container' AND owner='bot'
      AND bot_id IN (SELECT id FROM ids WHERE kind='bots')
  ), links(a,b) AS (
    SELECT memory_id,topic_id FROM app.assistant_topic_evidence WHERE wid=f.wid
    UNION ALL SELECT topic_id,parent_id FROM app.assistant_topics WHERE wid=f.wid AND parent_id IS NOT NULL
  ), memories(id) AS (
    SELECT id FROM direct UNION SELECT l.b FROM memories m JOIN links l ON l.a=m.id
  ), expanded(kind,id) AS (
    SELECT 'documents'::text AS kind,id FROM docs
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

  SELECT kind,id FROM expanded WHERE id IS NOT NULL
 ) g
 WHERE f.wid=app.current_wid() AND f.status<>'completed';

CREATE FUNCTION app.memory_seed_targets() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE plan jsonb:=NEW.plan_json::jsonb;
BEGIN
 IF NOT (plan ? 'matchedKbBooks') THEN
   plan:=plan||jsonb_build_object('matchedKbBooks',coalesce(plan->'kbBooks','[]'::jsonb));
 END IF;
 INSERT INTO app.memory_pending_targets(wid,rule_id,kind,target_id)
 SELECT NEW.wid,NEW.id,k,v FROM jsonb_each(plan) e(k,a)
 CROSS JOIN LATERAL jsonb_array_elements_text(CASE WHEN jsonb_typeof(a)='array' THEN a END) v
 WHERE k IN ('bots','tasks','documents','workspaceMemories','memories','kbBooks','matchedKbBooks')
   AND v IS NOT NULL ON CONFLICT DO NOTHING;
 -- A task target is already a guard on every message in it. Store only
 -- independent message keys here. Enumerate the rest in small writes after
 -- cancellation, without widening the original journal transaction.
 INSERT INTO app.memory_pending_targets(wid,rule_id,kind,target_id)
 SELECT NEW.wid,NEW.id,'messages',v FROM jsonb_array_elements_text(plan->'messages') v
 WHERE v IS NOT NULL AND NOT EXISTS(
   SELECT FROM app.message m JOIN app.memory_pending_targets p ON p.wid=m.wid AND p.target_id=m.task_id
    WHERE m.wid=NEW.wid AND m.id=v AND p.kind='tasks' AND p.rule_id=NEW.id)
 ON CONFLICT DO NOTHING;
 INSERT INTO app.memory_pending_targets(wid,rule_id,kind,target_id)
 SELECT s.wid,s.rule_id,s.kind,s.target_id FROM app.memory_erasure_scope s
 WHERE s.wid=NEW.wid AND s.rule_id=NEW.id AND NOT EXISTS(
    SELECT FROM app.memory_pending_targets p WHERE p.wid=s.wid AND p.rule_id=s.rule_id
     AND p.kind=s.kind AND p.target_id=s.target_id)
 ON CONFLICT DO NOTHING;
 RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION app.memory_seed_targets() FROM PUBLIC;
CREATE TRIGGER memory_seed_targets AFTER INSERT ON app.memory_forget_rules
 FOR EACH ROW WHEN (NEW.status<>'completed') EXECUTE FUNCTION app.memory_seed_targets();

CREATE FUNCTION app.memory_clear_targets() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 DELETE FROM app.memory_pending_targets WHERE wid=OLD.wid AND rule_id=OLD.id;
 RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION app.memory_clear_targets() FROM PUBLIC;
CREATE TRIGGER memory_clear_targets AFTER DELETE ON app.memory_forget_rules
 FOR EACH ROW EXECUTE FUNCTION app.memory_clear_targets();
CREATE TRIGGER memory_settled_targets AFTER UPDATE OF status ON app.memory_forget_rules
 FOR EACH ROW WHEN(NEW.status='completed') EXECUTE FUNCTION app.memory_clear_targets();

CREATE OR REPLACE VIEW app.memory_blocked WITH (security_invoker=true) AS
 SELECT kind,target_id AS id FROM app.memory_pending_targets
 WHERE wid=app.current_wid() AND kind NOT IN ('conversations','editors','mirrors')
 UNION ALL SELECT 'documents',target_id FROM app.memory_pending_targets
 WHERE wid=app.current_wid() AND kind='mirrors';

-- Read-side contract. A task can arrive after its rule during import. Bind
-- these edges at read time so neither import order nor a late message can
-- expose a task's content before the next independent freeze.
CREATE VIEW app.memory_pending_keys WITH (security_invoker=true) AS
 SELECT CASE kind WHEN 'bots' THEN 'bot' WHEN 'tasks' THEN 'task' WHEN 'messages' THEN 'message'
    WHEN 'editors' THEN 'editor' ELSE 'conversation' END AS kind,target_id AS id
 FROM app.memory_pending_targets WHERE wid=app.current_wid()
 AND kind IN ('bots','tasks','messages','conversations','editors')
 UNION ALL SELECT 'conversation',t.conversation_id FROM app.memory_pending_targets p
 JOIN app.tasks t ON t.wid=p.wid AND t.id=p.target_id
 WHERE p.wid=app.current_wid() AND p.kind='tasks'
 UNION ALL SELECT 'message',m.id FROM app.memory_pending_targets p
 JOIN app.message m ON m.wid=p.wid AND m.task_id=p.target_id
 WHERE p.wid=app.current_wid() AND p.kind='tasks';

-- After the last page of a decision history, the next phase destroys
-- the note text used to match individual lines. Seal that history until
-- completion. Ordinary documents and unrelated mirrors remain writable.
CREATE FUNCTION app.memory_mirror_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='mirrors')
    OR app.importing(app.current_wid()) OR EXISTS(
       SELECT FROM app.memory_privacy_maintenance WHERE active=1 AND cleaning_xid=pg_current_xact_id_if_assigned())
 THEN RETURN NULL; END IF;
 IF EXISTS(SELECT FROM mirror_writes w JOIN app.memory_pending_targets p
       ON w.wid=p.wid AND p.kind='mirrors' AND p.target_id=w.document_id)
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
