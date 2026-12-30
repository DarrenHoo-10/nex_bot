-- Preserve the 0842 erasure rules, invoker privileges and result layout.
-- Derive source IDs from this rule first, then look up dependent memories.
CREATE OR REPLACE VIEW app.memory_erasure_scope WITH (security_invoker=true) AS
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
  ), sources(ref_id) AS (
    SELECT p.target_id FROM app.memory_pending_targets p
      WHERE p.wid=f.wid AND p.rule_id=f.id AND p.kind='messages'
    UNION SELECT x.id FROM app.memory_pending_targets p
      JOIN app.message x ON x.wid=p.wid AND x.task_id=p.target_id
      WHERE p.wid=f.wid AND p.rule_id=f.id AND p.kind='tasks'
    UNION SELECT 'episode:'||id FROM episodes
  ), direct(id) AS (
    SELECT id FROM ids WHERE kind='memories'
    -- Cover every version. A later edit can remove a reference from the
    -- current memory without removing it from its protected history.
    UNION SELECT r.memory_id FROM sources s JOIN app.assistant_memory_refs r
      ON r.wid=f.wid AND r.ref_id=s.ref_id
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
    UNION ALL SELECT 'conversations',conversation_id FROM app.message
       WHERE wid=f.wid AND id IN (SELECT target_id FROM app.memory_pending_targets
         WHERE wid=f.wid AND rule_id=f.id AND kind='messages')
    UNION ALL SELECT 'editors',jsonb_build_array(conversation_id,item_id)::text FROM app.conversation_note_item_history
       WHERE wid=f.wid AND (task_id IN (SELECT id FROM ids WHERE kind='tasks') OR edited_by_task_id IN (SELECT id FROM ids WHERE kind='tasks'))
    UNION ALL SELECT 'editors',jsonb_build_array(conversation_id,id)::text FROM app.conversation_note_items
       WHERE wid=f.wid AND (task_id IN (SELECT id FROM ids WHERE kind='tasks') OR deleted_by_task_id IN (SELECT id FROM ids WHERE kind='tasks'))
  )

  SELECT kind,id FROM expanded WHERE id IS NOT NULL
 ) g
 WHERE f.wid=app.current_wid() AND f.status<>'completed';
