-- Compute from the stored plan, including SQLite imports and journal replay.
-- Do not persist copies of the text. Re-evaluate relationships on every read.
CREATE OR REPLACE VIEW app.memory_blocked WITH (security_invoker=true) AS
WITH RECURSIVE pending AS MATERIALIZED (
 SELECT wid,plan_json::jsonb p FROM app.memory_forget_rules
 WHERE wid=app.current_wid() AND status<>'completed'
), ids(kind,id) AS MATERIALIZED (
 SELECT key,value FROM pending CROSS JOIN LATERAL unnest(ARRAY[
  'bots','tasks','messages','documents','workspaceMemories','memories','kbBooks','matchedKbBooks'
 ]) key CROSS JOIN LATERAL jsonb_array_elements_text(
    CASE WHEN key='matchedKbBooks' AND NOT (p ? key) THEN p->'kbBooks' ELSE p->key END
 ) value WHERE value IS NOT NULL
), affected_messages(id) AS (
 SELECT id FROM ids WHERE kind='messages'
 UNION SELECT id FROM app.message WHERE task_id IN (SELECT id FROM ids WHERE kind='tasks')
), docs(id) AS (
 SELECT id FROM ids WHERE kind='documents'

 UNION SELECT r.memory_document_id FROM app.memory_write_receipts r JOIN app.tool_calls c ON c.id=r.tool_call_id
   WHERE c.task_id IN (SELECT id FROM ids WHERE kind='tasks')
 UNION SELECT d.id FROM app.memory_documents d WHERE d.source_json::jsonb->>'callId' IN
   (SELECT id FROM app.tool_calls WHERE task_id IN (SELECT id FROM ids WHERE kind='tasks'))
), notes(id,next_id) AS (
 SELECT n.id,n.superseded_by FROM app.workspace_memories n
 WHERE n.id IN (SELECT id FROM ids WHERE kind='workspaceMemories')
 OR EXISTS(SELECT FROM docs d WHERE n.source_ref='doc:'||d.id OR starts_with(n.source_ref,'doc:'||d.id||':'))
 UNION SELECT n.id,n.superseded_by FROM notes a JOIN app.workspace_memories n ON n.id=a.next_id OR n.superseded_by=a.id
), episodes(id) AS (
 SELECT id FROM app.conversation_episodes WHERE bot_id IN (SELECT id FROM ids WHERE kind='bots')
), erased(id) AS (
 SELECT id FROM affected_messages UNION SELECT 'episode:'||id FROM episodes
), direct(id) AS (
 SELECT id FROM ids WHERE kind='memories'
 UNION SELECT m.id FROM (SELECT id,refs_json FROM app.assistant_memories UNION ALL
   SELECT id,refs_json FROM app.assistant_memory_versions) m
 WHERE EXISTS (SELECT FROM erased) AND EXISTS(
   SELECT FROM jsonb_array_elements(m.refs_json::jsonb) r WHERE r->>'id' IN (SELECT id FROM erased))
 UNION SELECT topic_id FROM app.assistant_topics WHERE role='container' AND owner='bot'
   AND bot_id IN (SELECT id FROM ids WHERE kind='bots')
), links(a,b) AS (
 SELECT memory_id,topic_id FROM app.assistant_topic_evidence
 UNION ALL SELECT topic_id,parent_id FROM app.assistant_topics WHERE parent_id IS NOT NULL
), memories(id) AS (
 SELECT id FROM direct UNION SELECT l.b FROM memories m JOIN links l ON l.a=m.id
)
SELECT kind,id FROM (
 SELECT kind,id FROM ids WHERE kind IN ('bots','tasks','kbBooks','matchedKbBooks')
 UNION ALL SELECT 'messages',id FROM affected_messages
 UNION ALL SELECT 'documents',id FROM docs
 -- Hide a decision mirror until prune_decisions removes the affected
 -- lines. Do not expand docs, which would also erase unrelated notes.
 UNION ALL SELECT 'documents',split_part(n.source_ref,':',2)
   FROM notes a JOIN app.workspace_memories n ON n.wid=app.current_wid() AND n.id=a.id
   WHERE n.source_ref ~ '^doc:nexagent-[0-9A-Fa-f]+(:|$)'
 UNION ALL SELECT 'workspaceMemories',id FROM notes
 UNION ALL SELECT 'memories',id FROM memories
 UNION ALL SELECT 'episodes',id FROM episodes
) hidden WHERE EXISTS(SELECT FROM pending);

CREATE OR REPLACE FUNCTION app.memory_invalidate() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE k text; w uuid:=OLD.wid;
BEGIN
 IF app.importing(w) THEN RETURN NULL; END IF;
 k:=to_jsonb(OLD)->>TG_ARGV[1];
 DELETE FROM app.memory_vectors WHERE wid=w AND kind=TG_ARGV[0] AND ref_id=k;
 DELETE FROM app.task_recall WHERE wid=w AND (refs_json::jsonb ? ('memory:'||k)
   OR refs_json::jsonb ? ('episode:'||k) OR refs_json::jsonb ? ('personal:'||k)
   OR refs_json::jsonb ? ('note:'||k) OR topic_ids::jsonb ? k
   OR EXISTS(SELECT FROM jsonb_array_elements(CASE WHEN jsonb_typeof(hints_json::jsonb)='array' THEN hints_json::jsonb ELSE '[]'::jsonb END) h
      WHERE h->>'topic' IN (k,'memory:'||k,'personal:'||k,'note:'||k)));
 RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.memory_invalidate FROM PUBLIC;

-- An intent is visible to read predicates but not executable until the
-- matching encrypted journal generation has been durably published.
CREATE TABLE app.memory_journal_intents(
 wid uuid NOT NULL, rule_id text NOT NULL,
 PRIMARY KEY(wid,rule_id),
 FOREIGN KEY(wid,rule_id) REFERENCES app.memory_forget_rules(wid,id) ON DELETE CASCADE
);
SELECT control.protect('app.memory_journal_intents'),control.guard('app.memory_journal_intents');
CREATE TRIGGER journal_intent_state AFTER INSERT OR DELETE ON app.memory_journal_intents FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE INDEX memory_history_editor ON app.conversation_note_item_history(wid,edited_by_task_id,conversation_id,item_id);
CREATE INDEX memory_note_bot ON app.conversation_note_items(wid,bot_id);
CREATE INDEX memory_history_bot ON app.conversation_note_item_history(wid,bot_id);
CREATE INDEX memory_handover_bot ON app.conversation_handovers(wid,bot_id);
