-- Compute from the stored plan, including SQLite imports and journal replay.
-- Do not persist copies of the text. Re-evaluate relationships on every read.
CREATE VIEW app.memory_blocked WITH (security_invoker=true) AS
WITH RECURSIVE pending AS MATERIALIZED (
 SELECT wid,plan_json::jsonb p FROM app.memory_forget_rules
 WHERE wid=app.current_wid() AND status<>'completed'
), ids(kind,id) AS MATERIALIZED (
 SELECT key,value FROM pending CROSS JOIN LATERAL unnest(ARRAY[
  'bots','tasks','messages','documents','workspaceMemories','memories','kbBooks','matchedKbBooks'
 ]) key CROSS JOIN LATERAL jsonb_array_elements_text(p->key) value WHERE value IS NOT NULL
), affected_messages(id) AS (
 SELECT id FROM ids WHERE kind='messages'
 UNION SELECT id FROM app.message WHERE task_id IN (SELECT id FROM ids WHERE kind='tasks')
), docs(id) AS (
 SELECT id FROM ids WHERE kind='documents'
 UNION SELECT d.id FROM app.memory_documents d WHERE d.book_id IN (SELECT id FROM ids WHERE kind IN ('kbBooks','matchedKbBooks'))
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
 UNION ALL SELECT 'workspaceMemories',id FROM notes
 UNION ALL SELECT 'memories',id FROM memories
 UNION ALL SELECT 'episodes',id FROM episodes
) hidden WHERE EXISTS(SELECT FROM pending);

CREATE TABLE app.memory_forget_retry(
 wid uuid NOT NULL,rule_id text NOT NULL,due bigint NOT NULL,
 PRIMARY KEY(wid,rule_id), FOREIGN KEY(wid,rule_id) REFERENCES app.memory_forget_rules(wid,id) ON DELETE CASCADE
);
SELECT control.protect('app.memory_forget_retry'),control.guard('app.memory_forget_retry');
CREATE TRIGGER memory_retry_state AFTER INSERT OR UPDATE OR DELETE ON app.memory_forget_retry
 FOR EACH ROW EXECUTE FUNCTION app.state_event();

ALTER TABLE app.memory_work ADD COLUMN organizer text;
ALTER TABLE app.memory_work ADD COLUMN uncertain boolean NOT NULL DEFAULT false;
